//! Only a refusal of the value we just sent is evidence about model capabilities.
use super::*;
use acp_models::LevelEvidence;

const LADDER: &[&str] = &["xhigh", "high", "medium", "low"];
const INVALID_PARAMS: i64 = -32602;
const AGENT_ERROR: i64 = -32000;

fn rejected(error: &ProviderExecError, level: &str) -> bool {
    let Some(reason) = error.as_reason() else {
        return false;
    };
    let text = reason.to_ascii_lowercase();
    if !LADDER.contains(&level)
        || [
            "auth",
            "credential",
            "login",
            "sign in",
            "session",
            "connection",
            "network",
            "transport",
            "timeout",
            "timed out",
            "permission",
            "cancelled",
            "disconnected",
        ]
        .iter()
        .any(|word| text.contains(word))
    {
        return false;
    }
    let named = ["thought_level", "thinking level", "thought level"]
        .iter()
        .any(|name| text.contains(name));
    let mentioned = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|word| LADDER.contains(word));
    if mentioned.is_some_and(|value| value != level) {
        return false;
    }
    let message = text.strip_prefix("acp request rejected: ").unwrap_or(&text);
    if matches!(message, "invalid option value" | "invalid config value") {
        return true;
    }
    let invalid_value = [
        "invalid value",
        "invalid option value",
        "invalid config value",
    ]
    .iter()
    .any(|phrase| text.contains(phrase));
    if invalid_value && (named || mentioned.is_some()) {
        return true;
    }
    named
        && mentioned.is_some()
        && [
            "not offered",
            "not supported",
            "unsupported",
            "invalid",
            "not allowed",
            "not available",
            "not a valid",
        ]
        .iter()
        .any(|phrase| text.contains(phrase))
}

fn lower(snapshot: &Value, level: &str) -> Result<Option<&'static str>> {
    let Some(index) = LADDER.iter().position(|value| *value == level) else {
        return Ok(None);
    };
    let remaining = &LADDER[index + 1..];
    if snapshot.get("configOptions").is_none() {
        return Ok(remaining.first().copied());
    }
    let Some(descriptor) = descriptor(snapshot, "thought_level") else {
        return Ok(None);
    };
    let choices = descriptor["options"]
        .as_array()
        .ok_or("malformed ACP reasoning options")?;
    let Some(ceiling) = remaining.first() else {
        return Ok(None);
    };
    let selected = compatible(choices, ceiling)?;
    Ok(remaining
        .iter()
        .copied()
        .find(|level| Some(*level) == selected))
}

pub(super) struct Session<'a> {
    pub(super) id: &'a str,
    pub(super) target: &'a str,
    pub(super) next_id: &'a mut u32,
}

impl Session<'_> {
    async fn attempt(
        &mut self,
        pipe: &mut Pipe,
        request: Request,
        level: &str,
        snapshot: &mut Value,
    ) -> Result<bool> {
        let id = *self.next_id;
        *self.next_id += 1;
        let mut updates = ConfigUpdates::default();
        let result = pipe
            .call_with_updates(id, request, None, &mut updates)
            .await;
        let reply = match result {
            Ok(reply) => reply,
            Err(error)
                if matches!(updates.error_code, Some(INVALID_PARAMS | AGENT_ERROR))
                    && rejected(&error, level) =>
            {
                // A model can announce the actual choices just before rejecting a stale one.
                let update = updates.finish(Value::Null, Some(self.id))?;
                validate_target(&update, self.id, "antigravity", self.target)?;
                snapshot::apply(snapshot, update);
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        validate_target(&reply, self.id, "antigravity", self.target)?;
        if let Err(error) = validate_outcome(&reply) {
            let code = reply["error"]["code"].as_i64();
            if !matches!(code, None | Some(INVALID_PARAMS | AGENT_ERROR))
                || !rejected(&error, level)
            {
                return Err(error);
            }
            snapshot::apply(snapshot, reply);
            return Ok(false);
        }
        if descriptor(&reply, "thought_level")
            .and_then(|option| option.get("currentValue"))
            .is_some_and(|actual| actual != level)
            || current_model(&reply)
                .and_then(coop_primitives::model_id::split_acp_tier)
                .is_some_and(|(base, actual)| base == self.target && actual != level)
        {
            return Err("ACP provider did not apply requested thought level".into());
        }
        snapshot::apply(snapshot, reply);
        Ok(true)
    }

    pub(super) async fn apply(
        &mut self,
        pipe: &mut Pipe,
        mut request: Request,
        snapshot: &mut Value,
    ) -> Result<LevelEvidence> {
        let mut evidence = LevelEvidence::default();
        loop {
            let level = request.1["value"]
                .as_str()
                .ok_or("missing thought level")?
                .to_owned();
            if self.attempt(pipe, request, &level, snapshot).await? {
                evidence.accepted = Some(level);
                break;
            }
            let next = lower(snapshot, &level)?;
            evidence.rejected.push(level);
            let Some(value) = next else {
                tracing::warn!("No lower ACP thinking level available, keeping model default");
                break;
            };
            request = acp::build_session_set_config_option_request(self.id, "thought_level", value);
        }
        Ok(evidence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_learn_explicit_rejections_of_the_attempted_level() {
        for reason in [
            "ACP request rejected: Thinking level 'xhigh' is not offered for model 'b'",
            "Invalid value for option thought_level: xhigh",
            "ACP request rejected: invalid option value",
        ] {
            assert!(rejected(&ProviderExecError::failed(reason), "xhigh"));
        }
        for reason in [
            "ACP request rejected: Invalid params",
            "Authentication required (invalid thought_level xhigh)",
            "Session not found: unsupported thought_level",
            "Network disconnected: thinking level not supported",
            "Thinking level high is not offered for model b",
            "Invalid model",
            "Unsupported option thought_level",
            "provider pipe closed",
        ] {
            assert!(!rejected(&ProviderExecError::failed(reason), "xhigh"));
        }
        assert!(!rejected(&ProviderExecError::Interrupted, "xhigh"));
    }

    #[test]
    fn retries_are_strictly_descending_and_obey_updated_choices() -> Result {
        let unknown = json!({});
        assert_eq!(lower(&unknown, "xhigh")?, Some("high"));
        assert_eq!(lower(&unknown, "high")?, Some("medium"));
        assert_eq!(lower(&unknown, "medium")?, Some("low"));
        assert_eq!(lower(&unknown, "low")?, None);
        assert_eq!(lower(&unknown, "opaque")?, None);
        let updated = json!({"configOptions":[{"id":"thought_level","options":[
            {"value":"xhigh"},{"options":[{"id":"low"},{"value":"medium"}]}
        ]}]});
        assert_eq!(lower(&updated, "xhigh")?, Some("medium"));
        assert_eq!(lower(&updated, "medium")?, Some("low"));
        assert_eq!(lower(&json!({"configOptions":[]}), "xhigh")?, None);
        Ok(())
    }
}
