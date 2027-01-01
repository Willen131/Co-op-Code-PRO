//! Only an existing dynamic tool item can select an app's server and provider thread.
use crate::{
    AuthenticatedSession, GatewayError, ws_rpc::WsRpcOutcome, ws_rpc_shell_store::ShellStore,
};
use coop_sqlite::{SqliteError, SqliteKernel};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::sync::Arc;

#[cfg(test)]
mod tests;

const MAX_CONTEXT: usize = 16 * 1024;
type Result<T> = std::result::Result<T, GatewayError>;

fn fail(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}
fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.trim().is_empty() && s.trim() == *s)
        .ok_or_else(|| fail("request-failed"))
}

struct Reference {
    provider: String,
    server: String,
    tool: String,
}

fn claude_name(server: &str, tool: &str) -> String {
    let escape = |s: &str| {
        s.replace(
            |c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'),
            "_",
        )
    };
    let mut prefix = escape(server);
    if server.starts_with("claude.ai ") {
        prefix = prefix
            .split('_')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("_");
    }
    format!("mcp__{prefix}__{}", escape(tool))
}

fn envelope(v: &Value, depth: u8, bytes: &mut usize, nodes: &mut u8) -> Option<Value> {
    if depth > 4 {
        return None;
    }
    *nodes = nodes.checked_sub(1)?;
    match v {
        Value::String(text) => {
            *bytes = bytes.checked_sub(text.len())?;
            let nested = serde_json::from_str(text).ok()?;
            envelope(&nested, depth + 1, bytes, nodes)
        }
        Value::Array(items) if items.len() <= 32 => items.iter().find_map(|block| {
            let value = block.get("text")?;
            envelope(value.get("text").unwrap_or(value), depth + 1, bytes, nodes)
        }),
        Value::Object(_) => {
            if let Some(child) = v
                .get("structuredContent")
                .filter(|c| !c.is_null())
                .or_else(|| v.get("content").filter(|c| !c.is_null()))
            {
                return envelope(child, depth + 1, bytes, nodes);
            }
            v.get("coopMcpApp").cloned()
        }
        _ => None,
    }
}

fn reference(payload: &Value, thread: &str, item: &str, provider: &str) -> Option<Reference> {
    if payload["type"] != "dynamic_tool"
        || payload["threadId"] != thread
        || payload["id"] != item
        || payload["providerThreadId"] != provider
        || provider.trim().is_empty()
    {
        return None;
    }
    let app = envelope(&payload["output"], 0, &mut 16384, &mut 128)?;
    let bounded = |name: &str| {
        app[name]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 256)
    };
    bounded("attachmentId")?;
    let server = bounded("server")?;
    let tool = bounded("tool")?;
    let uri = app["resourceUri"].as_str()?;
    if !uri.starts_with("ui://") || uri.encode_utf16().count() > 4096 {
        return None;
    }
    let name = payload["toolName"].as_str()?;
    if name != format!("{server}.{tool}") && name != claude_name(server, tool) {
        return None;
    }
    Some(Reference {
        provider: provider.to_owned(),
        server: server.to_owned(),
        tool: tool.to_owned(),
    })
}

fn lookup(db: &Connection, thread: &str, item: &str) -> rusqlite::Result<Option<Reference>> {
    let row=db.query_row(
        "SELECT i.payload_json,i.provider_thread_id FROM orchestration_v2_projection_turn_items i
         JOIN orchestration_v2_projection_threads t ON i.thread_id=t.thread_id
         WHERE i.thread_id=?1 AND i.turn_item_id=?2 AND i.type='dynamic_tool'
           AND i.provider_thread_id IS NOT NULL AND t.deleted_at IS NULL",
        (thread,item),|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
    Ok(row.and_then(|(raw, provider)| {
        reference(&serde_json::from_str(&raw).ok()?, thread, item, &provider)
    }))
}

fn descends(db: &Connection, conversation: &str, thread: &str) -> rusqlite::Result<bool> {
    // UNION deduplicates visited IDs, including malformed lineage cycles.
    db.query_row(
        "WITH RECURSIVE parents(id) AS (
           SELECT thread_id FROM orchestration_v2_projection_threads
           WHERE thread_id=?1 AND deleted_at IS NULL
           UNION SELECT json_extract(t.payload_json,'$.lineage.parentThreadId')
           FROM parents JOIN orchestration_v2_projection_threads t ON parents.id=t.thread_id
           WHERE t.deleted_at IS NULL AND json_extract(t.payload_json,'$.lineage.relationshipToParent')='fork'
        ) SELECT EXISTS(SELECT 1 FROM parents WHERE id=?2)",
        (conversation,thread),|r|r.get(0))
}

fn context(p: &Value) -> Result<String> {
    let mut parts = Vec::new();
    if let Some(content) = p.get("content") {
        for block in content
            .as_array()
            .ok_or_else(|| fail("unsupported-content"))?
        {
            if block["type"] != "text" {
                return Err(fail("unsupported-content"));
            }
            parts.push(
                block["text"]
                    .as_str()
                    .ok_or_else(|| fail("unsupported-content"))?
                    .to_owned(),
            );
        }
    }
    if let Some(value) = p.get("structuredContent") {
        if !value.is_object() {
            return Err(fail("unsupported-content"));
        }
        parts.push(value.to_string());
    }
    let text = parts.join("\n");
    if text.len() > MAX_CONTEXT {
        return Err(fail("request-failed"));
    }
    Ok(text)
}

async fn update(
    db: Arc<SqliteKernel>,
    thread: String,
    item: String,
    conversation: String,
    text: String,
) -> Result<WsRpcOutcome> {
    let ok=tokio::task::spawn_blocking(move||db.submit_write(move |tx|{
        let Some(app)=lookup(tx,&thread,&item)? else{return Ok(false);};
        if !descends(tx,&conversation,&thread)?{return Ok(false);}
        if text.trim().is_empty(){
            tx.execute("DELETE FROM mcp_app_model_context WHERE thread_id=?1 AND item_id=?2",(&conversation,&item))?;
        }else{
            tx.execute("INSERT INTO mcp_app_model_context(thread_id,item_id,server,tool,text,updated_at)
              VALUES(?1,?2,?3,?4,?5,strftime('%Y-%m-%dT%H:%M:%fZ','now'))
              ON CONFLICT(thread_id,item_id) DO UPDATE SET text=excluded.text,updated_at=excluded.updated_at",
              (&conversation,&item,&app.server,&app.tool,&text))?;
        }
        Ok(true)
    })).await.map_err(|_|fail("request-failed"))?.map_err(|_|fail("request-failed"))?;
    if !ok {
        return Err(fail("not-an-app"));
    }
    Ok(WsRpcOutcome::UnaryVoid)
}

struct Active {
    app: Reference,
    run: String,
    native: String,
}

fn running(
    db: &Connection,
    thread: &str,
    item: &str,
) -> std::result::Result<Result<Active>, SqliteError> {
    let Some(app) = lookup(db, thread, item)? else {
        return Ok(Err(fail("not-an-app")));
    };
    // Native turns are short-lived; never start or resume one to service an app.
    let row = db
        .query_row(
            "SELECT r.run_id,r.provider_instance_id,json_extract(a.payload_json,'$.nativeThreadId')
           FROM orchestration_v2_projection_runs r
           JOIN orchestration_v2_projection_run_attempts a ON r.thread_id=a.thread_id
            AND r.run_id=a.run_id AND a.attempt_id=json_extract(r.payload_json,'$.activeAttemptId')
            AND a.provider_instance_id=r.provider_instance_id AND a.provider_thread_id=r.provider_thread_id
           WHERE r.thread_id=?1 AND r.provider_thread_id=?2
             AND r.status='running' AND r.completed_at IS NULL AND a.status='running'
           ORDER BY r.ordinal DESC LIMIT 1",
            (thread, &app.provider),
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(match row {
        Some((run, instance, Some(native))) if instance == "codex" && !native.is_empty() => {
            Ok(Active { app, run, native })
        }
        Some((_, instance, _)) if instance != "codex" => Err(fail("provider-unsupported")),
        _ => Err(fail("session-stopped")),
    })
}

pub(crate) async fn dispatch(
    method: &str,
    p: &Value,
    shell: &ShellStore,
    user: &AuthenticatedSession,
) -> Result<WsRpcOutcome> {
    let scope = match method {
        "mcpApps.callTool" | "mcpApps.updateModelContext" => "orchestration:operate",
        "mcpApps.toolInfo" | "mcpApps.readResource" => "orchestration:read",
        _ => {
            return Err(GatewayError::UnknownMethod {
                method: method.into(),
            });
        }
    };
    if !user.has_scope(scope) || user.is_mcp_client {
        return Err(GatewayError::Forbidden {
            reason: format!("{method} requires {scope}"),
        });
    }
    let thread = required(p, "threadId")?;
    let item = required(p, "itemId")?;
    let db = shell.sqlite().clone();
    if method == "mcpApps.updateModelContext" {
        return update(
            db,
            thread.into(),
            item.into(),
            required(p, "conversationThreadId")?.into(),
            context(p)?,
        )
        .await;
    }
    let id = thread.to_owned();
    let key = item.to_owned();
    let active = tokio::task::spawn_blocking(move || db.read(|conn| running(conn, &id, &key)))
        .await
        .map_err(|_| fail("request-failed"))?
        .map_err(|_| fail("request-failed"))??;
    let session = shell
        .executor()
        .and_then(|runtime| {
            runtime.mcp_app_session(thread, &active.run, &active.app.provider, &active.native)
        })
        .ok_or_else(|| fail("session-stopped"))?;
    let server = &active.app.server;
    let result = match method {
        "mcpApps.callTool" => {
            if !p["arguments"].is_object() {
                return Err(fail("request-failed"));
            }
            session
                .call(server, required(p, "name")?, p["arguments"].clone())
                .await
        }
        "mcpApps.readResource" => session.resource(server, required(p, "uri")?).await,
        _ => session.info(server, required(p, "name")?).await,
    };
    result.map(WsRpcOutcome::Unary).map_err(fail)
}
