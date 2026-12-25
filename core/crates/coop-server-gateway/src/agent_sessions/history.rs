//! Only explicitly selected workspace transcripts become stopped, run-less history.
use super::*;
use crate::{ws_rpc_shell_codec::required_str, ws_rpc_shell_store::ShellStore};
use rusqlite::OptionalExtension;
use std::fmt::Write;

fn invalid() -> GatewayError {
    GatewayError::BadRequest {
        reason: "Invalid import project or workspace changed".into(),
    }
}

pub(crate) fn import(shell: &ShellStore, p: &Value) -> Result<Value, GatewayError> {
    let profile = std::env::home_dir().ok_or_else(unavailable)?;
    import_with(shell, p, &profile, &|name| std::env::var_os(name))
}

pub(super) fn import_with(
    shell: &ShellStore,
    p: &Value,
    profile: &Path,
    env: &Environment<'_>,
) -> Result<Value, GatewayError> {
    let project = required_str(p, "projectId")?;
    let older = match p.get("includeOlder") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(invalid)?,
    };
    let root:String=shell.sqlite().read(|db|Ok(db.query_row("SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL",
        [&project],|r|r.get(0)).optional()?)).map_err(|_|unavailable())?.ok_or_else(invalid)?;
    let workspace = plain_disk_path(Path::new(&root));
    if !checked(workspace).is_ok_and(|m| m.is_some_and(|m| m.is_dir()))
        || p.get("expectedWorkspaceRoot").is_some_and(|v| {
            v.as_str()
                .is_none_or(|s| path_key(plain_disk_path(Path::new(s))) != path_key(workspace))
        })
    {
        return Err(invalid());
    }
    let data = plain_disk_path(shell.home_dir()).join("userdata");
    let (mut imported, mut skipped) = (0, 0);
    let mut remaining = 128 * 1024 * 1024u64;
    for (driver, dirs) in roots::configured(&data, profile, env)? {
        if !matches!(driver, "codex" | "claudeAgent") {
            continue;
        }
        for (instance, dir) in dirs {
            for path in discovery::Scan::candidates(driver, &dir, workspace, profile, older)? {
                let size = match checked(&path) {
                    Ok(Some(m))
                        if m.len() <= remaining && m.len() <= 16 * 1024 * 1024 && m.is_file() =>
                    {
                        m.len()
                    }
                    _ => {
                        skipped += 1;
                        continue;
                    }
                };
                remaining -= size;
                let Some(source) = bounded_text(&path, size).ok().flatten() else {
                    skipped += 1;
                    continue;
                };
                let Some((tid, fields)) =
                    decode(&source, driver, &instance, &project, &root, profile)
                else {
                    skipped += 1;
                    continue;
                };
                match shell.import_transcript(&tid, fields) {
                    Ok(true) => imported += 1,
                    Ok(false) => {}
                    Err(_) => skipped += 1,
                }
            }
        }
    }
    Ok(json!({"importedCount":imported,"skippedCount":skipped}))
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn content(v: &Value) -> Option<String> {
    if let Some(text) = v.as_str() {
        return Some(text.into());
    }
    let parts = v
        .as_array()?
        .iter()
        .filter(|p| {
            matches!(
                p["type"].as_str(),
                Some("input_text" | "output_text" | "text")
            )
        })
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn decode(
    source: &str,
    driver: &str,
    instance: &str,
    project: &str,
    root: &str,
    profile: &Path,
) -> Option<(String, Value)> {
    let mut native = String::new();
    let mut model = if driver == "codex" {
        "gpt-6-astra"
    } else {
        "claude-opus-5-5"
    }
    .to_owned();
    let mut messages = Vec::new();
    let mut found = false;
    let mut total = 0;
    for raw in source.lines().filter(|l| !l.trim().is_empty()) {
        let record: Value = serde_json::from_str(raw).ok()?;
        let payload = &record["payload"];
        let identity = if driver == "codex" && record["type"] == "session_meta" {
            if payload["source"].get("subagent").is_some()
                || payload["source"].get("subAgent").is_some()
            {
                return None;
            }
            Some((payload["id"].as_str()?, payload["cwd"].as_str()?))
        } else if driver == "claudeAgent"
            && record["sessionId"].is_string()
            && record["cwd"].is_string()
        {
            if record["isSidechain"] == true {
                return None;
            }
            Some((record["sessionId"].as_str()?, record["cwd"].as_str()?))
        } else {
            None
        };
        if let Some((id, cwd)) = identity {
            if (!native.is_empty() && native != id)
                || path_key(&roots::expand(cwd, profile))
                    != path_key(plain_disk_path(Path::new(root)))
            {
                return None;
            }
            if !found {
                native = id.into();
                found = true;
            }
        }
        let msg = if driver == "codex" {
            if record["type"] == "turn_context"
                && let Some(v) = payload["model"].as_str()
            {
                model = v.into();
            }
            if record["type"] != "response_item" || payload["type"] != "message" {
                continue;
            }
            payload
        } else {
            if record["isMeta"] == true
                || !matches!(record["type"].as_str(), Some("user" | "assistant"))
            {
                continue;
            }
            if let Some(v) = record["message"]["model"].as_str() {
                model = v.into();
            }
            &record["message"]
        };
        let Some(role @ ("user" | "assistant")) = msg["role"].as_str() else {
            continue;
        };
        if !found {
            return None;
        }
        let Some(text) = content(&msg["content"]).filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        if role == "user" && text.trim_start().starts_with("<environment_context>") {
            continue;
        }
        let at = record["timestamp"]
            .as_str()
            .filter(|s| s.len() >= 20 && s.len() <= 40 && s.contains('T') && s.ends_with('Z'))?;
        total += text.len();
        if total > 4 * 1024 * 1024 || messages.len() >= 2000 {
            return None;
        }
        messages.push(json!({"role":role,"text":text,"createdAt":at}));
    }
    if native.len() != 36
        || !native.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            14 => matches!(c, b'1'..=b'8'),
            19 => matches!(c.to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b'),
            _ => c.is_ascii_hexdigit(),
        })
    {
        return None;
    }
    let title = messages.iter().find(|m| m["role"] == "user")?["text"]
        .as_str()?
        .trim()
        .lines()
        .next()?
        .chars()
        .take(120)
        .collect::<String>();
    let created = &messages.first()?["createdAt"];
    let updated = &messages.last()?["createdAt"];
    let tid = format!("import:{instance}:{native}");
    let pid = format!(
        "provider-thread:provider:{driver}:provider-instance:{}:native-thread:{native}",
        encode(instance)
    );
    let thread = json!({"id":tid,"projectId":project,"createdBy":"system","creationSource":"server","title":title,
        "providerInstanceId":instance,"modelSelection":{"instanceId":instance,"model":model},"runtimeMode":"full-access","interactionMode":"default",
        "branch":null,"worktreePath":null,"activeProviderThreadId":pid,"historyOrigin":"v1_import","lineage":{"parentThreadId":null,
        "relationshipToParent":null,"rootThreadId":tid},"forkedFrom":null,"createdAt":created,"updatedAt":updated,
        "archivedAt":null,"settledOverride":"settled","settledAt":updated,"unsettledAt":null,"snoozedUntil":null,"snoozedAt":null,
        "pinnedAt":null,"pinOrderKey":null,"activeOrderKey":null,"lastVisitedAt":null,"deletedAt":null});
    let provider = json!({"id":pid,"appThreadId":tid,"driver":driver,"providerInstanceId":instance,"providerSessionId":null,
        "ownerNodeId":null,"nativeThreadRef":{"driver":driver,"nativeId":native,"strength":"strong"},"nativeConversationHeadRef":null,
        "status":"idle","firstRunOrdinal":null,"lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,"pendingBackgroundTasks":[],
        "createdAt":created,"updatedAt":updated});
    Some((
        tid,
        json!({"root":root,"thread":thread,"providerThread":provider,"messages":messages}),
    ))
}
