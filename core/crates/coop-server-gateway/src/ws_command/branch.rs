use super::*;

#[cfg(test)]
#[path = "branch/tests.rs"]
mod tests;

pub(super) fn check_provider(
    home: &std::path::Path,
    cmd: &CommandEnvelope,
) -> Result<(), GatewayError> {
    if cmd.command.command_type == "provider.switch" {
        let settings = crate::ws_rpc_settings::SettingsStore::open(home).snapshot();
        let instance = required_str(&cmd.command.fields["modelSelection"], "instanceId")?;
        let cfg = &settings["providerInstances"][&instance];
        let driver = cfg["driver"].as_str().unwrap_or(&instance);
        let enabled = cfg["enabled"]
            .as_bool()
            .or_else(|| cfg["config"]["enabled"].as_bool())
            .unwrap_or_else(|| cfg.is_object() || matches!(driver, "codex" | "claudeAgent"));
        if !enabled
            || !coop_server_runtime::built_in_provider_drivers()
                .iter()
                .any(|p| p.metadata().driver_kind == driver)
        {
            return Err(bad("target provider unavailable"));
        }
    }
    Ok(())
}

pub(super) fn decode(payload: &Value, now: &str) -> Result<CommandEnvelope, GatewayError> {
    let command_type = required_str(payload, "type")?;
    let command_id = required_str(payload, "commandId")?;
    let mut fields = serde_json::Map::new();
    let mut copy = |keys: &[&str]| {
        for &k in keys {
            if let Some(v) = payload.get(k) {
                fields.insert(k.to_owned(), v.clone());
            }
        }
    };
    let thread_key = match command_type.as_str() {
        "thread.fork" | "thread.merge_back" => {
            let source = required_str(payload, "sourceThreadId")?;
            if source == required_str(payload, "targetThreadId")? {
                return Err(bad("source and target must differ"));
            }
            let point = &payload["sourcePoint"];
            match required_str(point, "type")?.as_str() {
                "run" => {
                    required_str(point, "runId")?;
                }
                "checkpoint" => {
                    required_str(point, "checkpointId")?;
                }
                "latest_stable" => {}
                _ => return Err(bad("invalid source point")),
            }
            if !matches!(
                payload["createdBy"].as_str(),
                Some("user" | "system" | "agent")
            ) || !matches!(
                payload["creationSource"].as_str(),
                Some("web" | "mobile" | "server" | "provider" | "mcp")
            ) {
                return Err(bad("invalid creation origin"));
            }
            if payload.get("createdAt").is_some() {
                required_str(payload, "createdAt")?;
            }
            copy(&[
                "sourceThreadId",
                "targetThreadId",
                "sourcePoint",
                "createdBy",
                "creationSource",
                "createdAt",
            ]);
            if command_type == "thread.fork" {
                if payload.get("sideChat").is_some_and(|v| !v.is_boolean()) {
                    return Err(bad("invalid sideChat"));
                }
                if payload.get("title").is_some() {
                    required_str(payload, "title")?;
                }
                copy(&["title", "sideChat"]);
            }
            "targetThreadId"
        }
        "thread.created.record" => {
            for key in ["parentRunId", "parentNodeId", "targetThreadId"] {
                required_str(payload, key)?;
            }
            if payload.get("targetRunId") != Some(&Value::Null) {
                required_str(payload, "targetRunId")?;
            }
            copy(&[
                "parentRunId",
                "parentNodeId",
                "targetThreadId",
                "targetRunId",
            ]);
            "parentThreadId"
        }
        "thread.title.regeneration.complete" => {
            required_str(payload, "requestId")?;
            if payload.get("title").is_some() {
                required_str(payload, "title")?;
            }
            if let Some(outcome) = payload.get("outcome")
                && (!matches!(
                    outcome["status"].as_str(),
                    Some("renamed" | "unchanged" | "failed")
                ) || outcome.get("message").is_some_and(|v| !v.is_string()))
            {
                return Err(bad("invalid title regeneration outcome"));
            }
            copy(&["requestId", "title", "outcome"]);
            "threadId"
        }
        "provider.switch" => {
            model_selection(&payload["modelSelection"])?;
            copy(&["modelSelection"]);
            "threadId"
        }
        "provider-session.detach" => {
            required_str(payload, "providerSessionId")?;
            if payload.get("reason").is_some_and(|s| !s.is_string()) {
                return Err(bad("invalid reason"));
            }
            copy(&["providerSessionId", "reason"]);
            "threadId"
        }
        _ => return Err(bad("invalid branch command")),
    };
    for key in [
        "sourceThreadId",
        "targetThreadId",
        "parentRunId",
        "parentNodeId",
        "targetRunId",
        "providerSessionId",
        "requestId",
        "title",
    ] {
        if let Some(s) = fields.get_mut(key)
            && let Some(v) = s.as_str()
        {
            *s = json!(v.trim());
        }
    }
    for (object, key) in [
        ("sourcePoint", "runId"),
        ("sourcePoint", "checkpointId"),
        ("modelSelection", "instanceId"),
        ("modelSelection", "model"),
    ] {
        if let Some(value) = fields.get_mut(object).and_then(|v| v.get_mut(key))
            && let Some(s) = value.as_str()
        {
            *value = json!(s.trim());
        }
    }
    Ok(CommandEnvelope {
        command_id,
        thread_id: required_str(payload, thread_key)?,
        command: OrchestrationCommand {
            command_type,
            fields,
        },
        occurred_at: now.to_owned(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })
}
