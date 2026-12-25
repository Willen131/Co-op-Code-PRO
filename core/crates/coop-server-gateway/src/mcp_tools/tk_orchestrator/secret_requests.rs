//! Secret answers travel directly to a live request. Only card metadata enters the event log.
use crate::{GatewayError, random_hex, ws_rpc_shell_store::ShellStore};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_primitives::SecretBytes;
use coop_server_runtime::CommitCommandInput;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Write,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

struct Pending {
    thread: String,
    run: String,
    reply: oneshot::Sender<(Option<SecretBytes>, oneshot::Sender<bool>)>,
}
struct Saved {
    thread: String,
    expires: Instant,
    secret: SecretBytes,
}
#[derive(Default)]
pub(crate) struct SecretRequests {
    pending: Mutex<HashMap<String, Pending>>,
    refs: Arc<Mutex<HashMap<String, Saved>>>,
}
struct Guard<'a>(&'a SecretRequests, String);
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.pending.lock().remove(&self.1);
    }
}
fn invalid() -> GatewayError {
    GatewayError::BadRequest {
        reason: "Secret request is unavailable or already answered.".into(),
    }
}

fn active(shell: &ShellStore, tid: &str, rid: &str) -> bool {
    shell
        .sqlite()
        .read(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs r
      JOIN orchestration_v2_projection_threads t ON t.thread_id=r.thread_id
      WHERE r.thread_id=?1 AND r.run_id=?2 AND t.archived_at IS NULL AND t.deleted_at IS NULL
      AND r.status IN ('starting','running','waiting'))",
                (tid, rid),
                |r| r.get::<_, bool>(0),
            )?)
        })
        .unwrap_or(false)
}

impl SecretRequests {
    pub(crate) fn consume(&self, thread_id: &str, secret_ref: &str) -> Option<SecretBytes> {
        let mut refs = self.refs.lock();
        if refs.get(secret_ref)?.thread != thread_id {
            return None;
        }
        refs.remove(secret_ref)
            .filter(|s| s.expires > Instant::now())
            .map(|s| s.secret)
    }

    pub(crate) async fn answer(
        &self,
        shell: &ShellStore,
        mut payload: Value,
    ) -> Result<(), GatewayError> {
        let tid = payload["threadId"].as_str().ok_or_else(invalid)?.to_owned();
        let id = payload["turnItemId"]
            .as_str()
            .ok_or_else(invalid)?
            .to_owned();
        let secret = match payload["answer"]["type"].as_str() {
            Some("decline") => None,
            Some("save") => match payload["answer"]["secret"].take() {
                Value::String(s) if !s.trim().is_empty() && s.len() <= 65536 => {
                    Some(SecretBytes::new(s.into_bytes()))
                }
                _ => return Err(invalid()),
            },
            _ => return Err(invalid()),
        };
        let pending = {
            let mut requests = self.pending.lock();
            let current = requests.get(&id).ok_or_else(invalid)?;
            if current.thread != tid || !active(shell, &tid, &current.run) {
                return Err(invalid());
            }
            requests.remove(&id).ok_or_else(invalid)?
        };
        let (tx, rx) = oneshot::channel();
        pending.reply.send((secret, tx)).map_err(|_| invalid())?;
        if rx.await.unwrap_or(false) {
            Ok(())
        } else {
            Err(invalid())
        }
    }

    fn save(
        &self,
        shell: &ShellStore,
        tid: &str,
        secret: SecretBytes,
        file: bool,
    ) -> Result<Value, GatewayError> {
        let ttl = Duration::from_secs(24 * 3600);
        let id = random_hex(32);
        if file {
            let dir = shell.home_dir().join("secret-files");
            std::fs::create_dir_all(&dir).map_err(|_| invalid())?;
            let path = dir.join(&id);
            let mut out = coop_process_guard::create_private_file(&path).map_err(|_| invalid())?;
            let result = out
                .write_all(secret.expose_secret())
                .and_then(|_| out.sync_all());
            drop(out);
            if result.is_err() {
                let _ = std::fs::remove_file(&path);
                return Err(invalid());
            }
            let response = json!({"status":"saved","file":path});
            tokio::spawn(async move {
                tokio::time::sleep(ttl).await;
                let _ = std::fs::remove_file(path);
            });
            return Ok(response);
        }
        let key = format!("secret:{id}");
        self.refs.lock().insert(
            key.clone(),
            Saved {
                thread: tid.into(),
                expires: Instant::now() + ttl,
                secret,
            },
        );
        let refs = Arc::downgrade(&self.refs);
        let response = json!({"status":"saved","secretRef":key});
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            if let Some(map) = refs.upgrade() {
                map.lock().remove(&key);
            }
        });
        Ok(response)
    }

    pub(crate) async fn request(
        &self,
        shell: &ShellStore,
        run: &Value,
        args: &Value,
    ) -> Result<Value, GatewayError> {
        let tid = run["threadId"].as_str().ok_or_else(invalid)?;
        let rid = run["id"].as_str().ok_or_else(invalid)?;
        if !active(shell, tid, rid) {
            return Err(invalid());
        }
        if let Some(url) = args.get("url") {
            let url =
                reqwest::Url::parse(url.as_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Err(invalid());
            }
        }
        let file = args["delivery"] == "file";
        if let Some(value) = args.get("value") {
            let value = value
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 65536)
                .ok_or_else(invalid)?;
            return self.save(shell, tid, SecretBytes::from_slice(value.as_bytes()), file);
        }
        let id = format!("secret-request:{}", random_hex(24));
        let (tx, rx) = oneshot::channel();
        let mut events = shell.subscribe_thread(tid);
        self.pending.lock().insert(
            id.clone(),
            Pending {
                thread: tid.into(),
                run: rid.into(),
                reply: tx,
            },
        );
        let _guard = Guard(self, id.clone());
        let (now,ordinal):(String,i64)=shell.sqlite().read(|db|Ok(db.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now'),coalesce(max(ordinal),-1)+1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1",
            [tid],|r|Ok((r.get(0)?,r.get(1)?)))?)).map_err(|_|invalid())?;
        let mut item = json!({"id":id,"threadId":tid,"runId":rid,"nodeId":run["rootNodeId"],"providerThreadId":run["providerThreadId"],
            "providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,"status":"running","title":null,
            "startedAt":now,"updatedAt":now,"completedAt":null,"type":"secret_request","secretStatus":"pending",
            "label":args["label"],"reason":args["reason"]});
        for k in ["url", "placeholder"] {
            if let Some(value) = args.get(k) {
                item[k] = value.clone();
            }
        }
        if file {
            item["delivery"] = json!("file");
        }
        record(shell, &item).await?;
        let wait = Duration::from_millis(
            args["timeoutMs"]
                .as_u64()
                .unwrap_or(600_000)
                .clamp(1000, 3_600_000),
        );
        let stop = async {
            while active(shell, tid, rid) {
                if events.recv().await.is_err() {
                    break;
                }
            }
        };
        let mut ack = None;
        let result = tokio::select! {
            biased;
            _=stop=>Ok(json!({"status":"cancelled"})),
            answer=rx=>{
                let (secret,reply)=answer.map_err(|_|invalid())?;
                ack=Some(reply);
                match secret{Some(secret)=>self.save(shell,tid,secret,file),None=>Ok(json!({"status":"declined"}))}
            }
            _=tokio::time::sleep(wait)=>Ok(json!({"status":"timed_out"})),
        };
        let status = result
            .as_ref()
            .ok()
            .and_then(|v| v["status"].as_str())
            .unwrap_or("cancelled");
        let end = crate::auth_schema::format_unix_secs_rfc3339(crate::auth::unix_now_secs());
        item["completedAt"] = json!(end);
        item["updatedAt"] = json!(end);
        item["status"] = json!(if status == "saved" {
            "completed"
        } else {
            "cancelled"
        });
        item["secretStatus"] = json!(if status == "timed_out" {
            "cancelled"
        } else {
            status
        });
        record(shell, &item).await?;
        if let Some(tx) = ack {
            let _ = tx.send(result.is_ok());
        }
        result
    }
}

async fn record(shell: &ShellStore, p: &Value) -> Result<(), GatewayError> {
    let now = p["updatedAt"].as_str().ok_or_else(invalid)?;
    let tid = p["threadId"].as_str().ok_or_else(invalid)?;
    let id = random_hex(24);
    shell
        .event_sink()
        .commit_command(CommitCommandInput {
            command_id: id.clone(),
            command_type: "secret_request.record".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: tid.into(),
            occurred_at: now.into(),
            actor_kind: "server".into(),
            events: vec![OrchestrationDomainEvent {
                base: EventBase {
                    id: format!("evt:{id}"),
                    thread_id: tid.into(),
                    run_id: p["runId"].as_str().map(str::to_owned),
                    node_id: p["nodeId"].as_str().map(str::to_owned),
                    driver: None,
                    provider_instance_id: None,
                    raw_event_id: None,
                    occurred_at: now.into(),
                },
                event_type: "turn-item.updated".into(),
                payload: p.clone(),
            }],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await
        .map_err(|_| invalid())?;
    Ok(())
}
