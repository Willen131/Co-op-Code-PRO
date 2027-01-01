//! Family links are server-owned. Deletion accepts only a selection of delegates.
use super::{GatewayError, Value, bad};

pub(super) fn validate(ty: &str, payload: &Value) -> Result<(), GatewayError> {
    if matches!(ty, "thread.create" | "thread.metadata.update")
        && [
            "lineage",
            "rootThreadId",
            "parentThreadId",
            "relationshipToParent",
            "sideChat",
        ]
        .iter()
        .any(|key| payload.get(key).is_some())
    {
        return Err(bad("thread lineage is managed by the server"));
    }
    if ty == "thread.delete" {
        if let Some(ids) = payload.get("delegatedThreadIds") {
            let ids = ids
                .as_array()
                .ok_or_else(|| bad("invalid delegated thread IDs"))?;
            for id in ids {
                if id.as_str().is_none_or(|s| s.trim().is_empty()) {
                    return Err(bad("invalid delegated thread IDs"));
                }
            }
        }
        if payload.get("onlyIfUnused").is_some_and(|v| !v.is_boolean()) {
            return Err(bad("invalid onlyIfUnused flag"));
        }
    }
    Ok(())
}

#[test]
fn metadata_rejects_lineage_even_with_a_valid_rename() {
    use serde_json::json;
    let mut command = json!({"type":"thread.metadata.update","threadId":"child","commandId":"rename","title":"valid"});
    assert!(super::decode(&command, "now").is_ok());
    command["lineage"] = json!({"parentThreadId":"other","rootThreadId":"other"});
    assert!(super::decode(&command, "now").is_err());
    command["lineage"] = Value::Null;
    assert!(super::decode(&command, "now").is_err());
}
