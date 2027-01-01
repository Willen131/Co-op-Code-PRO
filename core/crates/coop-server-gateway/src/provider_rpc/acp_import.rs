//! Rehydrate native ACP text via session/load without starting an agent turn.
use super::*;
use crate::ws_rpc_shell_store::ShellStore;

use std::fmt::Write;

fn encoded(s: &str) -> String {
    let mut out = String::new();
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn id_suffix(instance: &str, sid: &str) -> String {
    format!(
        "provider:acpRegistry:provider-instance:{}:native-thread:{}",
        encoded(instance),
        encoded(sid)
    )
}

async fn history(agent: &mut acp::Agent, cwd: &Path, sid: &str) -> Result<Vec<(bool, String)>> {
    let mut messages: Vec<(bool, String)> = vec![];
    let mut bytes = 0usize;
    let method = if agent.capabilities["loadSession"] == true {
        "session/load"
    } else if agent.capabilities["sessionCapabilities"]["resume"].is_object() {
        "session/resume"
    } else {
        return Err(unavailable("Agent cannot import native history."));
    };
    agent
        .request(method, json!({"sessionId":sid,"cwd":cwd,"mcpServers":[]}))
        .await?;
    for _ in 0..16384 {
        let msg = agent.read().await?;
        if msg.get("id").is_some() {
            agent.result(msg)?;
            return Ok(messages);
        }
        if msg["method"] != "session/update" || msg["params"]["sessionId"] != sid {
            continue;
        }
        let update = &msg["params"]["update"];
        let user = match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") => true,
            Some("agent_message_chunk") => false,
            _ => continue,
        };
        if update["content"]["type"] != "text" {
            continue;
        }
        let Some(text) = update["content"]["text"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        bytes += text.len();
        if bytes > 8 * 1024 * 1024 || messages.len() >= 2048 {
            return Err(bad("ACP history is too large to import."));
        }
        if let Some((role, previous)) = messages.last_mut()
            && *role == user
        {
            previous.push_str(text);
        } else {
            messages.push((user, text.into()));
        }
    }
    Err(bad("ACP session update limit exceeded."))
}

pub(super) async fn import(
    shell: &Arc<ShellStore>,
    agent: &mut acp::Agent,
    input: &Value,
    cwd: &Path,
    settings: &Value,
) -> Result<Value> {
    let iid = field(input, "instanceId")?;
    let project = field(input, "projectId")?;
    let sid = field(input, "sessionId")?;
    if sid.chars().count() > 1024 {
        return Err(bad("Invalid session id."));
    }
    if let Some(owner) = acp::owner(shell, iid, sid)? {
        return Ok(json!({"threadId":owner,"imported":false}));
    }
    let suffix = id_suffix(iid, sid);
    let thread = format!("thread:{suffix}");
    let provider = format!("provider-thread:{suffix}");
    let title = input["title"].as_str().unwrap_or("Imported ACP session");
    if title.trim().is_empty() || title.chars().count() > 1024 {
        return Err(bad("Invalid import title."));
    }
    let messages = history(agent, cwd, sid).await?;
    let now = crate::auth_schema::format_unix_secs_rfc3339(crate::auth::unix_now_secs());
    let cache =
        crate::provider_hydration::build_providers_snapshot_for_home(shell.home_dir(), settings);
    let models = cache
        .iter()
        .find(|p| p["instanceId"] == iid)
        .and_then(|p| p["models"].as_array());
    let model = models
        .and_then(|m| {
            m.iter()
                .find(|v| v["isDefault"] == true)
                .or_else(|| m.first())
        })
        .and_then(|m| m["slug"].as_str())
        .unwrap_or("default");
    let record = json!({"id":thread,"projectId":project,"title":title,"providerInstanceId":iid,
        "modelSelection":{"instanceId":iid,"model":model},"runtimeMode":"approval-required","interactionMode":"default",
        "createdBy":"user","creationSource":"web","branch":null,"worktreePath":null,"activeProviderThreadId":provider,"pullRequests":[],
        "lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":thread},"forkedFrom":null,
        "createdAt":now,"updatedAt":now,"archivedAt":null,"settledOverride":null,"settledAt":null,"snoozedUntil":null,
        "snoozedAt":null,"lastVisitedAt":null,"deletedAt":null,"historyOrigin":"v1_import"});
    let binding = json!({"id":provider,"driver":"acpRegistry","providerInstanceId":iid,
        "providerSessionId":null,"appThreadId":thread,"ownerNodeId":null,"status":"not_loaded","firstRunOrdinal":null,
        "lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,"contextUsage":null,"nativeConversationHeadRef":null,
        "nativeThreadRef":{"driver":"acpRegistry","nativeId":sid,"strength":"strong"},
        "nativeMetadata":{"itemIdentityVersion":2,"title":title,"updatedAt":input["updatedAt"]},"createdAt":now,"updatedAt":now});
    let rows = messages
        .into_iter()
        .filter(|(_, text)| !text.trim().is_empty())
        .map(|(user, text)| {
            json!({
                "role":if user{"user"}else{"assistant"},"text":text,"createdAt":now
            })
        })
        .collect::<Vec<_>>();
    let imported = shell.import_transcript(
        &thread,
        json!({"root":cwd,"messages":rows,"thread":record,"providerThread":binding}),
    )?;
    let owner = acp::owner(shell, iid, sid)?
        .ok_or_else(|| unavailable("ACP session identity already used."))?;
    Ok(json!({"threadId":owner,"imported":imported}))
}
