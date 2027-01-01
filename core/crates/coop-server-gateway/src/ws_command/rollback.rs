use super::*;

pub(super) fn decode(payload: &Value, now: &str) -> Result<CommandEnvelope, GatewayError> {
    let mut fields = serde_json::Map::new();
    for key in ["scopeId", "checkpointId"] {
        fields.insert(key.into(), json!(required_str(payload, key)?));
    }
    if let Some(restore) = payload.get("restoreFiles") {
        fields.insert(
            "restoreFiles".into(),
            json!(
                restore
                    .as_bool()
                    .ok_or_else(|| bad("invalid restoreFiles"))?
            ),
        );
    }
    Ok(CommandEnvelope {
        command_id: required_str(payload, "commandId")?,
        thread_id: required_str(payload, "threadId")?,
        occurred_at: now.into(),
        command: OrchestrationCommand {
            command_type: "checkpoint.rollback".into(),
            fields,
        },
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })
}
