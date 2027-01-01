use super::*;
use crate::attachments::AttachmentStore;
use std::{collections::HashSet, path::PathBuf};

pub(super) fn register(install: &impl Fn(&str, Value, &[&str])) {
    let item = json!({"type":"object","additionalProperties":false,"required":["type","id","name","mimeType","sizeBytes"],
        "properties":{"type":{"enum":["image","file"]},"id":{"type":"string","minLength":1,"maxLength":128},
        "name":{"type":"string","minLength":1,"maxLength":255},"mimeType":{"type":"string","minLength":1,"maxLength":100},
        "sizeBytes":{"type":"integer","minimum":1,"maximum":52428800},
        "source":{"type":"object","required":["_tag"],"additionalProperties":false,"properties":{"_tag":{"const":"pasted-text"}}}}});
    install(
        "coop_thread_send_attachments",
        json!({"threadId":{"type":"string","minLength":1},
        "message":{"type":"string","maxLength":120000},"attachments":{"type":"array","minItems":1,"maxItems":8,"items":item}}),
        &["attachments"],
    );
}

struct Claims(Vec<PathBuf>);
impl Drop for Claims {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(super) async fn send(
    services: &Services,
    scope: &McpInvocationScope,
    args: &Value,
) -> ResultValue {
    let shell = services.shell.clone().ok_or_else(denied)?;
    let store = services.attachments.clone().ok_or_else(denied)?;
    let input = args["attachments"]
        .as_array()
        .filter(|a| (1..=8).contains(&a.len()))
        .ok_or_else(|| invalid("Expected 1–8 attachments."))?
        .clone();
    let mut ids = HashSet::new();
    for item in &input {
        if !ids.insert(field(item, "id")?.to_owned()) {
            return Err(invalid("Duplicate attachment."));
        }
    }
    let pending = ids
        .into_iter()
        .filter(|s| s.starts_with("pending-"))
        .collect::<Vec<_>>();
    let held = {
        let mut owners = services.owners.lock();
        if pending.iter().any(|id| {
            !owners.get(id).is_some_and(|(owner, at)| {
                owner == scope.session_key() && at.elapsed().as_secs() < 87000
            })
        }) {
            return Err(denied());
        }
        pending
            .iter()
            .filter_map(|id| owners.remove_entry(id))
            .collect::<Vec<_>>()
    };
    let scope = scope.clone();
    let args = args.clone();
    let result =
        tokio::task::spawn_blocking(move || claim_and_send(&shell, &store, &scope, &args, input))
            .await
            .unwrap_or_else(|_| Err(invalid("Attachment claim unavailable.")));
    if result.is_err() {
        services.owners.lock().extend(held);
    }
    result
}

fn claim_and_send(
    shell: &ShellStore,
    store: &AttachmentStore,
    scope: &McpInvocationScope,
    args: &Value,
    mut input: Vec<Value>,
) -> ResultValue {
    let actor = caller(shell, scope)?;
    let thread_id = args["threadId"]
        .as_str()
        .or(actor["id"].as_str())
        .ok_or_else(denied)?;
    let target = thread(shell, thread_id)?;
    within_limit(&actor, &target)?;
    if !target["archivedAt"].is_null() {
        return Err(denied());
    }
    let mut claims = Claims(Vec::new());
    let mut pending = Vec::new();
    for item in &mut input {
        let id = field(item, "id")?.to_owned();
        let path = store
            .locate(&id)
            .ok_or_else(|| invalid("Attachment unavailable."))?;
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .ok_or_else(denied)?;
        let bytes = std::fs::symlink_metadata(&path)
            .map_err(|_| denied())?
            .len();
        let mime = field(item, "mimeType")?;
        if item["sizeBytes"] != bytes || field(item, "name")?.contains(['/', '\\']) {
            return Err(invalid("Invalid attachment metadata."));
        }
        if let Some(rest) = id.strip_prefix("pending-") {
            let kind = field(item, "type")?;
            if (rest.len() == 36) != (kind == "image")
                || kind == "image"
                    && (item.get("source").is_some()
                        || mime
                            != match ext {
                                "jpg" => "image/jpeg",
                                "png" => "image/png",
                                "webp" => "image/webp",
                                "gif" => "image/gif",
                                _ => return Err(denied()),
                            })
            {
                return Err(invalid("Attachment type mismatch."));
            }
            let permanent = format!("{}-{rest}", &sha256_hex(thread_id)[..32]);
            let dest = path.with_file_name(format!("{permanent}.{ext}"));
            std::fs::hard_link(&path, &dest).map_err(|_| invalid("Cannot claim this upload."))?;
            claims.0.push(dest);
            pending.push(id);
            item["id"] = json!(permanent);
        } else {
            let previous=shell.sqlite().read(|db|Ok(db.query_row(
                "SELECT a.value FROM orchestration_v2_projection_messages m,json_each(m.payload_json,'$.attachments') a
                    WHERE m.thread_id=?1 AND json_extract(a.value,'$.id')=?2 LIMIT 1",[thread_id,&id],|r|r.get::<_,String>(0))?)).map_err(|_|denied())?;
            *item = serde_json::from_str(&previous).map_err(|_| denied())?;
        }
    }
    let command = format!("mcp:attachments:{}", random_hex(16));
    let message = format!("msg:{command}");
    let run = format!("run:{command}");
    shell.dispatch_command(&json!({"type":"message.dispatch","commandId":command,"threadId":thread_id,
        "messageId":message,"text":args["message"].as_str().unwrap_or_default(),"attachments":input,"creationSource":"mcp",
        "dispatchMode":{"type":"queue_after_active"}})).map_err(|_|invalid("Attachment message rejected."))?;
    claims.0.clear();
    for id in pending {
        let _ = store.delete_pending(&id);
    }
    let status=shell.sqlite().read(|db|Ok(db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=? AND run_id=?",
         [thread_id,&run],|r|r.get::<_,String>(0))?)).map_err(|_|invalid("Run unavailable."))?;
    Ok(json!({"threadId":thread_id,"runId":run,"messageId":message,"status":status}))
}
