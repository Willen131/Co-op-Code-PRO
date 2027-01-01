//! ACP v1 and v2 session-config-options define both config_option_update and
//! set_config_option replies as complete lists. Only a missing list preserves state.
use super::*;
use std::collections::HashMap;

pub(super) fn apply(snapshot: &mut Value, reply: Value) {
    if reply["configOptions"].is_array() {
        *snapshot = reply;
    }
}

#[derive(Default)]
pub(super) struct ConfigUpdates {
    latest: HashMap<String, Value>,
    bytes: usize,
    pub(super) error_code: Option<i64>,
}

impl ConfigUpdates {
    pub(super) fn finish_call(
        self,
        data: Value,
        session: Option<&str>,
        (method, params): &(&str, Value),
    ) -> Result<Value> {
        // A v1 ACK has no config snapshot. A queued notification can still
        // describe the previous model or the mode before this request.
        if *method == acp::methods::SESSION_SET_MODE {
            return Ok(data);
        }
        if *method == acp::methods::SESSION_SET_MODEL
            && let Some(options) = session.and_then(|sid| self.latest.get(sid))
            && let Some(items) = options.as_array()
        {
            let target = &params["modelId"];
            let mut models = items.iter().filter(|o| o["id"] == "model").peekable();
            // Older agents advertise only reasoning choices on a switch.
            // A tiered wire id already carries that information itself.
            if models.peek().is_none() {
                if target
                    .as_str()
                    .and_then(coop_primitives::model_id::split_acp_tier)
                    .is_some()
                    || items.iter().any(|o| o["id"] == "mode")
                {
                    return Ok(data);
                }
            } else if models.any(|o| o["currentValue"] != *target) {
                return Ok(data);
            }
        }
        self.finish(data, session)
    }

    pub(super) fn push(&mut self, id: String, options: Value, bytes: usize) -> Result {
        // Before session/new returns we cannot know which session is ours. Account
        // for every frame, including replacements, and delay validation until then.
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > LIMIT {
            return Err("ACP configuration updates exceed frame budget".into());
        }
        self.latest.insert(id, options);
        Ok(())
    }

    pub(super) fn finish(mut self, mut data: Value, session: Option<&str>) -> Result<Value> {
        if data.get("configOptions").is_some() {
            return Ok(data);
        }
        let Some(options) = session
            .or_else(|| data["sessionId"].as_str())
            .and_then(|id| self.latest.remove(id))
        else {
            return Ok(data);
        };
        let items = options.as_array().ok_or("invalid ACP config update")?;
        if !(data.is_null() || data.is_object())
            || items
                .iter()
                .any(|item| item["id"].as_str().is_none_or(str::is_empty))
        {
            return Err("invalid ACP config update".into());
        }
        data["configOptions"] = options;
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_acks_ignore_stale_updates_but_keep_direct_replies() -> Result {
        use acp::AcpProtocolGeneration::V1;
        let choices = json!([{"id":"thought_level","options":[{"value":"xhigh"}]}]);
        for request in [
            acp::build_session_set_model_request(V1, "s", "carbon-high"),
            acp::build_session_set_mode_request(V1, "s", "plan"),
        ] {
            for reply in [
                Value::Null,
                json!({}),
                json!({"configOptions":[]}),
                json!({"models":{"currentModelId":"wrong"},"success":false}),
            ] {
                let mut updates = ConfigUpdates::default();
                updates.push("s".into(), choices.clone(), 100)?;
                assert_eq!(
                    updates.finish_call(reply.clone(), Some("s"), &request)?,
                    reply
                );
            }
        }
        let request = acp::build_session_set_model_request(V1, "s", "carbon");
        let mut updates = ConfigUpdates::default();
        updates.push("s".into(), choices.clone(), 100)?;
        assert_eq!(
            updates.finish_call(json!({}), Some("s"), &request)?["configOptions"],
            choices
        );
        Ok(())
    }

    #[test]
    fn acp_new_selects_its_own_latest_notification_before_validation() -> Result {
        let mut updates = ConfigUpdates::default();
        updates.push("other".into(), json!(null), 100)?;
        updates.push("s".into(), json!([{"id":"effort"}]), 100)?;
        updates.push("foreign".into(), json!([{"id":"mode"}]), 100)?;
        let latest = json!([{"id":"thought_level","options":[{"id":"medium"}]}]);
        updates.push("s".into(), latest.clone(), 100)?;
        updates.push("foreign".into(), json!([{"value":"invalid"}]), 100)?;
        let reply = updates.finish(json!({"sessionId":"s"}), None)?;
        assert_eq!(reply["configOptions"], latest);
        Ok(())
    }

    #[test]
    fn acp_malformed_current_session_notification_still_fails() -> Result {
        for options in [json!(null), json!([{}]), json!([{"id":""}])] {
            let mut updates = ConfigUpdates::default();
            updates.push("s".into(), options, 100)?;
            assert!(updates.finish(json!({"sessionId":"s"}), None).is_err());
        }
        Ok(())
    }

    #[test]
    fn acp_mode_ack_preserves_state_but_full_options_replace_it() -> Result {
        let mut model = json!({"configOptions":[
            {"id":"thought_level","options":[{"id":"xhigh"}]},
            {"id":"effort","options":[{"id":"low"}]}
        ]});
        apply(&mut model, json!({"modeId":"plan"}));
        assert_eq!(model["configOptions"][0]["id"], "thought_level");
        let mut updates = ConfigUpdates::default();
        updates.push(
            "s".into(),
            json!([{"id":"mode","currentValue":"plan"}]),
            100,
        )?;
        apply(&mut model, updates.finish(json!({}), Some("s"))?);
        assert_eq!(
            model["configOptions"],
            json!([{"id":"mode","currentValue":"plan"}])
        );
        apply(&mut model, json!({"configOptions":[]}));
        assert_eq!(model["configOptions"], json!([]));
        Ok(())
    }

    #[test]
    fn acp_direct_snapshot_wins_over_pending_notifications_and_rejects_other_sessions() -> Result {
        for (session, result) in [("s", json!({"configOptions":[]})), ("other", json!({}))] {
            let mut updates = ConfigUpdates::default();
            updates.push("s".into(), json!([{"id":"effort"}]), 100)?;
            let reply = updates.finish(result.clone(), Some(session))?;
            assert_eq!(reply, result);
        }
        Ok(())
    }

    #[test]
    fn acp_empty_notification_resets_and_updates_are_bounded_across_sessions() -> Result {
        let mut updates = ConfigUpdates::default();
        updates.push("s".into(), json!([{"id":"effort"}]), 100)?;
        updates.push("s".into(), json!([]), 100)?;
        let reply = updates.finish(json!(null), Some("s"))?;
        assert_eq!(reply["configOptions"], json!([]));
        let mut flood = ConfigUpdates::default();
        flood.push("s".into(), json!([{"id":"effort"}]), LIMIT)?;
        assert!(flood.push("foreign".into(), json!([]), 1).is_err());
        Ok(())
    }
}
