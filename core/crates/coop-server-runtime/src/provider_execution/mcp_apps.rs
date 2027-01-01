//! Requests share the active native transport. Closing the turn drops all pending replies.
use super::{EventSink, Job, ProviderExecution, RuntimeError, codex, error, exec_error::ExecResult};
use coop_provider_codex::{JsonRpcId, JsonRpcRouter};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, time::Duration};
use tokio::{
    io::AsyncWrite,
    sync::{mpsc, oneshot},
};

#[cfg(test)]
mod tests;

const LIST: &str = "mcpServerStatus/list";
const CALL: &str = "mcpServer/tool/call";
const READ: &str = "mcpServer/resource/read";
const FEEDBACK: &str = "feedback/upload";
const LIMIT: usize = 8;
pub(super) fn handles(method: &str) -> bool {
    matches!(method, LIST | CALL | READ | FEEDBACK)
}

type Reply = Result<Value, &'static str>;

pub(super) struct Request {
    method: &'static str,
    params: Value,
    reply: oneshot::Sender<Reply>,
}

#[derive(Clone)]
pub struct AppSession {
    native: String,
    read_only: bool,
    tx: mpsc::Sender<Request>,
}

pub(super) struct Pending {
    requests: mpsc::Receiver<Request>,
    replies: HashMap<String, oneshot::Sender<Reply>>,
}

impl Pending {
    pub(super) fn open(job: &Job, native: &str) -> ExecResult<Self> {
        let (tx, requests) = mpsc::channel(LIMIT);
        job.app_session
            .set(AppSession {
                native: native.to_owned(),
                read_only: job.access.read_only,
                tx,
            })
            .map_err(|_| "Codex transport is already attached")?;
        Ok(Self {
            requests,
            replies: HashMap::new(),
        })
    }

    pub(super) async fn next(&mut self) -> Option<Request> {
        self.requests.recv().await
    }

    pub(super) async fn forward(
        &mut self,
        rpc: &JsonRpcRouter,
        write: &mut (impl AsyncWrite + Unpin),
        request: Request,
    ) -> ExecResult {
        if request.reply.is_closed() {
            return Ok(());
        }
        if self.replies.len() >= LIMIT {
            let _ = request.reply.send(Err("request-failed"));
            return Ok(());
        }
        let (id, line) = rpc
            .encode_request(request.method, Some(request.params))
            .map_err(|_| "Codex app request encoding failed")?;
        codex::send(write, line).await?;
        self.replies.insert(id.key(), request.reply);
        Ok(())
    }

    pub(super) fn finish(&mut self, id: JsonRpcId, result: Option<Value>) {
        if let Some(reply) = self.replies.remove(&id.key()) {
            let _ = reply.send(result.ok_or("request-failed"));
        }
    }
}

impl ProviderExecution {
    pub fn mcp_app_session(
        &self,
        thread: &str,
        run: &str,
        provider: &str,
        native: &str,
    ) -> Option<AppSession> {
        self.jobs
            .lock()
            .values()
            .find(|j| {
                j.thread == thread
                    && j.run["id"] == run
                    && j.run["providerThreadId"] == provider
                    && j.driver == "codex"
                    && !*j.cancel.borrow()
            })
            .and_then(|j| j.app_session.get())
            .filter(|s| s.native == native && !s.tx.is_closed())
            .cloned()
    }

    pub async fn codex_feedback(&self, thread: &str, params: Value) -> Result<Value, RuntimeError> {
        let session = self
            .jobs
            .lock()
            .values()
            .filter(|j| {
                j.thread == thread && j.driver == "codex" && !*j.cancel.borrow()
            })
            .filter_map(|j| j.app_session.get())
            .find(|s| !s.tx.is_closed())
            .cloned()
            .ok_or_else(|| error("Codex session stopped"))?;
        if params["classification"] != "bug"
            || params["includeLogs"] != true
            || params.get("reason").is_some_and(|v| !v.is_string())
            || params.as_object().is_none_or(|v| {
                v.keys()
                    .any(|k| !matches!(k.as_str(), "classification" | "includeLogs" | "reason"))
            })
        {
            return Err(error("Invalid feedback request"));
        }
        session.request(FEEDBACK, params).await.map_err(error)
    }
}

impl AppSession {
    async fn request(&self, method: &'static str, mut params: Value) -> Reply {
        params["threadId"] = json!(self.native);
        let (reply, answer) = oneshot::channel();
        self.tx
            .try_send(Request {
                method,
                params,
                reply,
            })
            .map_err(|err| match err {
                mpsc::error::TrySendError::Closed(_) => "session-stopped",
                mpsc::error::TrySendError::Full(_) => "request-failed",
            })?;
        tokio::time::timeout(Duration::from_secs(30), answer)
            .await
            .map_err(|_| "request-failed")?
            .map_err(|_| "session-stopped")?
    }

    pub async fn info(&self, server: &str, name: &str) -> Reply {
        let result = self
            .request(
                LIST,
                json!({"serverName":server,"detail":"toolsAndAuthOnly"}),
            )
            .await?;
        let tool = result["data"]
            .as_array()
            .ok_or("request-failed")?
            .iter()
            .find(|v| v["name"] == server)
            .and_then(|v| v["tools"].as_object())
            .and_then(|tools| tools.values().find(|v| v["name"] == name));
        let Some(tool) = tool else {
            return Ok(json!({"callable":false,"readOnly":false}));
        };
        // A server's readOnlyHint is descriptive. It cannot grant execution
        // outside the read-only turn's approved tool set.
        let callable = !self.read_only
            && tool["_meta"]["ui"]["visibility"]
                .as_array()
                .is_none_or(|list| list.iter().any(|v| v == "app"));
        let mut reply = json!({"tool":tool,"callable":callable,"readOnly":tool["annotations"]["readOnlyHint"]==true});
        if let Some(title) = tool["annotations"]["title"].as_str() {
            reply["title"] = json!(title);
        }
        Ok(reply)
    }

    pub async fn call(&self, server: &str, name: &str, arguments: Value) -> Reply {
        if self.read_only || self.info(server, name).await?["callable"] != true {
            return Err("tool-not-callable");
        }
        let mut result = self
            .request(
                CALL,
                json!({"server":server,"tool":name,"arguments":arguments}),
            )
            .await?;
        if !result["content"].is_array() {
            return Err("request-failed");
        }
        if let Some(obj) = result.as_object_mut() {
            obj.retain(|k, v| {
                matches!(k.as_str(), "content" | "structuredContent" | "_meta")
                    || (k == "isError" && *v == true)
            });
        }
        Ok(result)
    }

    pub async fn resource(&self, server: &str, uri: &str) -> Reply {
        let result = self
            .request(READ, json!({"server":server,"uri":uri}))
            .await?;
        if !result["contents"].is_array() {
            return Err("request-failed");
        }
        Ok(json!({"contents":result["contents"]}))
    }
}

pub(super) fn context(sink: &EventSink, thread: &str) -> Option<Map<String, Value>> {
    sink.kernel().read(|db|{
        let mut statement=db.prepare("SELECT c.item_id,c.text FROM mcp_app_model_context c
          JOIN orchestration_v2_projection_turn_items i ON c.item_id=i.turn_item_id
          LEFT JOIN orchestration_v2_projection_runs r ON i.run_id=r.run_id
          WHERE c.thread_id=?1 AND (r.status IS NULL OR r.status<>'rolled_back' OR r.thread_id<>c.thread_id)
          ORDER BY c.updated_at,c.item_id")?;
        let mut entries=Map::new();
        let mut rows=statement.query([thread])?;
        while let Some(row)=rows.next()?{
            let item=row.get::<_,String>(0)?;
            let text=row.get::<_,String>(1)?;
            let key=item.replace(|c:char|!c.is_ascii_alphanumeric() && !matches!(c,'_'|'.'|'-'),"_");
            entries.insert(format!("mcp_app_{key}"),json!({"kind":"untrusted","value":text}));
        }
        Ok(entries)
    }).ok().filter(|v|!v.is_empty())
}
