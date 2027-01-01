//! Compatibility at the outbound boundary only. The original mobile contract
//! made completionWake optional but only accepted always and settled_only.
use serde_json::Value;

fn task(value: &mut Value) {
    if let Some(row) = value.as_object_mut()
        && row.get("completionWake").and_then(Value::as_str) == Some("never")
    {
        row.remove("completionWake");
    }
}

fn records(value: &mut Value) {
    if let Some(Value::Array(rows)) = value.get_mut("subagents") {
        for row in rows {
            task(row);
        }
    }
}

fn event(value: &mut Value) {
    if value.get("type").and_then(Value::as_str) == Some("subagent.updated")
        && let Some(payload) = value.get_mut("payload")
    {
        task(payload);
    }
}

/// Only visit protocol-owned records, never user JSON or tool results.
/// Run before ID compaction, chunking and compression, on a client-owned value.
pub(crate) fn for_client(mut value: Value, mobile: bool) -> Value {
    if mobile {
        records(&mut value);
        if let Some(projection) = value.get_mut("projection") {
            records(projection);
        }
        if let Some(snapshot) = value.get_mut("snapshot") {
            records(snapshot);
            if let Some(projection) = snapshot.get_mut("projection") {
                records(projection);
            }
        }
        if let Some(update) = value.get_mut("event") {
            event(update);
        }
        if let Some(Value::Array(events)) = value.get_mut("events") {
            for update in events {
                event(update);
            }
        }
        event(&mut value);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum LegacyWake {
        Always,
        SettledOnly,
    }

    #[derive(Deserialize)]
    struct LegacyTask {
        #[serde(rename = "completionWake")]
        wake: Option<LegacyWake>,
    }

    #[test]
    fn mobile_snapshots_and_history_decode_with_legacy_wake() -> Result<(), serde_json::Error> {
        let tasks = json!([
            {"id":"1","completionWake":"never","result":{"completionWake":"never"}},
            {"id":"2","completionWake":"settled_only"},{"id":"3","completionWake":"always"},{"id":"4"}
        ]);
        assert!(serde_json::from_value::<Vec<LegacyTask>>(tasks.clone()).is_err());
        for (raw, path) in [
            (json!({"subagents":tasks,"items":[]}), "/subagents"),
            (
                json!({"kind":"snapshot","projection":{"subagents":tasks}}),
                "/projection/subagents",
            ),
            (
                json!({"snapshot":{"projection":{"subagents":tasks}}}),
                "/snapshot/projection/subagents",
            ),
        ] {
            assert_eq!(for_client(raw.clone(), false), raw);
            let wire = for_client(raw, true);
            let rows = wire.pointer(path).cloned().unwrap_or_default();
            assert_eq!(rows[0]["result"]["completionWake"], "never");
            let parsed: Vec<LegacyTask> = serde_json::from_value(rows)?;
            assert!(parsed[0].wake.is_none() && parsed[3].wake.is_none());
            assert!(matches!(parsed[1].wake, Some(LegacyWake::SettledOnly)));
            assert!(matches!(parsed[2].wake, Some(LegacyWake::Always)));
        }
        Ok(())
    }

    #[test]
    fn mobile_replay_and_live_events_leave_unrelated_payloads_alone() {
        let update =
            json!({"type":"subagent.updated","payload":{"id":"1","completionWake":"never"}});
        let other = json!({"type":"message.updated","payload":{"completionWake":"never"}});
        let raw = json!({"kind":"event","event":update,"sequence":4});
        let compat = for_client(raw.clone(), true);
        assert_eq!(compat["event"]["payload"], json!({"id":"1"}));
        assert_eq!(compat["sequence"], 4);
        assert_eq!(for_client(raw, false)["event"], update);
        let replay = for_client(json!({"events":[update,other]}), true);
        assert_eq!(replay["events"][0]["payload"], json!({"id":"1"}));
        assert_eq!(replay["events"][1], other);
    }
}
