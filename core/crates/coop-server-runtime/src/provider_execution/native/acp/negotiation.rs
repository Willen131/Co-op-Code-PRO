//! ACP configOptions describe one session at one point in time. A model change
//! invalidates the old reasoning choices even if the RPC reply is empty.
use super::*;
use crate::provider_execution::programs::{ProgramMeta, acp_models};

#[path = "negotiation/inline.rs"]
mod inline;
#[path = "negotiation/levels.rs"]
mod levels;
#[cfg(test)]
#[path = "negotiation/model_tests.rs"]
mod model_tests;
#[cfg(test)]
#[path = "negotiation/wire_tests.rs"]
mod wire_tests;

type Request = (&'static str, Value);

fn descriptor<'a>(result: &'a Value, key: &str) -> Option<&'a Value> {
    result["configOptions"]
        .as_array()?
        .iter()
        .find(|o| o["id"] == key)
}

fn current_model(result: &Value) -> Option<&str> {
    result["models"]["currentModelId"]
        .as_str()
        .or_else(|| result["currentModelId"].as_str())
        .or_else(|| result["modelId"].as_str())
        .or_else(|| descriptor(result, "model")?["currentValue"].as_str())
}

fn provider_default(driver: &str, selected: &str) -> bool {
    selected == "default" || (driver == "antigravity" && selected == "antigravity-default")
}

fn model_id(row: &Value) -> Option<&str> {
    row["modelId"]
        .as_str()
        .or_else(|| row["id"].as_str())
        .or_else(|| row.as_str())
}

fn resolve_model(
    opened: &Value,
    driver: &str,
    selected: &str,
    level: Option<&str>,
) -> Result<String> {
    use coop_primitives::model_id::fold;

    if inline::configured(opened, driver) && !provider_default(driver, selected) {
        return inline::config_model(opened, selected);
    }
    let Some(models) = opened["models"]["availableModels"]
        .as_array()
        .filter(|rows| !rows.is_empty() && !provider_default(driver, selected))
    else {
        return Ok(selected.to_owned());
    };
    let ids = models.iter().filter_map(model_id);
    let usable = ids
        .clone()
        .filter(|id| !id.trim().is_empty() && !id.contains(char::is_control) && !id.contains('`'));
    // A literal match always wins, including when two distinct ids fold to the same key.
    if usable.clone().any(|id| id == selected) {
        return Ok(selected.to_owned());
    }
    let key = fold(selected);
    let mut matches = usable
        .clone()
        .filter(|id| !key.is_empty() && fold(id) == key);
    let reason = if let Some(id) = matches.next() {
        if !matches.any(|other| other != id) {
            return Ok(id.to_owned());
        }
        "ambiguous"
    } else if driver == "antigravity" {
        match inline::resolve(usable, selected, level, current_model(opened)) {
            Ok(Some(id)) => return Ok(id.to_owned()),
            Ok(None) => "unavailable",
            Err(reason) => reason,
        }
    } else {
        "unavailable"
    };
    let available = ids
        .take(32)
        .map(diagnostic_id)
        .collect::<Vec<_>>()
        .join(", ");
    let suffix = if models.len() > 32 { ", ..." } else { "" };
    Err(ProviderExecError::failed(format!(
        "ACP model {} is {reason} in this session. availableModels: [{available}{suffix}]",
        diagnostic_id(selected)
    )))
}

fn current_selection(opened: &Value, configured: bool) -> Option<&str> {
    if configured
        && let Some(option) = descriptor(opened, "model")
        && let Some(id) = option["currentValue"].as_str()
    {
        return Some(id);
    }
    current_model(opened)
}

fn model_request(
    opened: &Value,
    id: &str,
    generation: acp::AcpProtocolGeneration,
    driver: &str,
    selected: &str,
) -> Result<Option<Request>> {
    let configured = inline::configured(opened, driver);
    let current = current_selection(opened, configured);
    if provider_default(driver, selected) || current == Some(selected) {
        return Ok(None);
    }
    if driver == "fx" && opened["configOptions"].is_array() && descriptor(opened, "model").is_none()
    {
        return Err("fx: session did not advertise the requested model option".into());
    }
    let request = if configured || matches!(driver, "fx" | "kiro") {
        acp::build_session_set_config_option_request(id, "model", selected)
    } else {
        acp::build_session_set_model_request(generation, id, selected)
    };
    validate_config_request(opened, &request)?;
    Ok(Some(request))
}

fn reasoning_key(key: &str) -> bool {
    matches!(
        key,
        "thought_level" | "reasoningEffort" | "effort" | acp::KIRO_EFFORT_CONFIG_ID
    )
}

fn compatible<'a>(choices: &'a [Value], requested: &str) -> Result<Option<&'a str>> {
    if flat_choices(choices).any(|item| choice_value(item).is_none()) {
        return Err("malformed ACP reasoning choice".into());
    }
    let values = flat_choices(choices).filter_map(choice_value);
    Ok(coop_primitives::model_id::compatible_tier(
        requested, values,
    ))
}

fn negotiate(
    request: &mut Request,
    snapshot: &Value,
    had_descriptors: bool,
    switched: bool,
) -> Result<bool> {
    let key = request.1["configId"]
        .as_str()
        .ok_or("missing ACP configId")?;
    if !reasoning_key(key) {
        validate_config_request(snapshot, request)?;
        return Ok(true);
    }
    let requested = request.1["value"]
        .as_str()
        .ok_or("missing ACP config value")?;
    let Some(option) = descriptor(snapshot, key) else {
        // An empty switch ACK says nothing about the new model. An explicit
        // configOptions list, even [], still describes all its controls.
        let unknown = !had_descriptors || switched;
        if unknown && snapshot.get("configOptions").is_none() {
            return Ok(true);
        }
        tracing::warn!(key, "Skipping unadvertised ACP reasoning control");
        return Ok(false);
    };
    let choices = option["options"]
        .as_array()
        .ok_or("malformed ACP reasoning options")?;
    let Some(selected) = compatible(choices, requested)? else {
        tracing::warn!(
            key,
            "No compatible ACP reasoning level, keeping provider default"
        );
        return Ok(false);
    };
    if selected != requested {
        tracing::warn!(
            key,
            selected,
            "Lowering ACP reasoning level for target model"
        );
        request.1["value"] = json!(selected);
    }
    Ok(true)
}

fn validate_target(reply: &Value, id: &str, driver: &str, selected: &str) -> Result {
    if !(reply.is_object() || reply.is_null())
        || reply
            .get("configOptions")
            .is_some_and(|opts| !opts.is_array())
        || reply.get("sessionId").is_some_and(|sid| sid != id)
    {
        return Err("invalid ACP configuration response".into());
    }
    if !provider_default(driver, selected) && !acp_models::matches_target(driver, selected, reply) {
        return Err("ACP provider did not select requested model".into());
    }
    Ok(())
}

fn validate_reply(reply: &Value, id: &str, driver: &str, selected: &str) -> Result {
    validate_target(reply, id, driver, selected)?;
    validate_outcome(reply)
}

fn validate_outcome(reply: &Value) -> Result {
    if reply["success"] == false || !reply["error"].is_null() {
        return Err(ProviderExecError::failed(
            extract_json_error(&reply["error"])
                .unwrap_or_else(|| "ACP provider rejected configuration".into()),
        ));
    }
    Ok(())
}

fn mode_request(
    source: &Value,
    id: &str,
    generation: acp::AcpProtocolGeneration,
    read_only: bool,
    driver: &str,
) -> Result<Option<(&'static str, Request)>> {
    if driver == "antigravity"
        && let Some(option) = descriptor(source, "mode")
    {
        let config = json!({"configOptions":[option]});
        return Ok(restricted_mode(&config, read_only)?.map(|mode| {
            (
                mode,
                acp::build_session_set_config_option_request(id, "mode", mode),
            )
        }));
    }
    let Some(mode) = restricted_mode(source, read_only)? else {
        return Ok(None);
    };
    let request = if source["modes"]["availableModes"]
        .as_array()
        .is_some_and(|modes| modes.iter().any(|m| m["id"] == mode))
    {
        acp::build_session_set_mode_request(generation, id, mode)
    } else {
        acp::build_session_set_config_option_request(id, "mode", mode)
    };
    validate_config_request(source, &request)?;
    Ok(Some((mode, request)))
}

pub(super) async fn configure(
    pipe: &mut Pipe,
    driver: &str,
    job: &Job,
    meta: Option<&ProgramMeta>,
    id: &str,
    generation: acp::AcpProtocolGeneration,
    opened: Value,
) -> Result<bool> {
    validate_reply(&opened, id, driver, "default")?;
    let level = option_by_id(job, "thought_level").or_else(|| option_by_id(job, "effort"));
    let requested = model(job)?;
    let selected = resolve_model(&opened, driver, requested, level)?;
    let configured = inline::configured(&opened, driver);
    let inline = inline::InlineModel::advertised(&opened, driver, &selected);
    let model = model_request(&opened, id, generation, driver, &selected)?;
    let switched = model.is_some();
    let had_descriptors = opened.get("configOptions").is_some();
    let fx_model = driver == "fx" && descriptor(&opened, acp::FX_MODEL_CONFIG_ID).is_some();
    let restricted = !full(job) && (job.access.read_only || !matches!(driver, "grok" | "kiro"));
    // Keep the original restriction when an agent omits mode information on model change.
    let mut mode = if restricted {
        mode_request(&opened, id, generation, job.access.read_only, driver)?
    } else {
        None
    };
    let mut next_id = 30;
    let mut snapshot = if let Some(request) = model {
        let updated = pipe.call(next_id, request, None).await?;
        next_id += 1;
        validate_reply(&updated, id, driver, &selected)?;
        updated
    } else {
        validate_target(&opened, id, driver, &selected)?;
        opened
    };
    let target = if provider_default(driver, &selected) {
        current_selection(&snapshot, configured)
            .unwrap_or(&selected)
            .to_owned()
    } else {
        selected.clone()
    };
    let mut requests = Vec::new();
    if driver == "fx" {
        let effort = option_by_id(job, "effort").or_else(|| {
            (fx_model && descriptor(&snapshot, acp::FX_EFFORT_CONFIG_ID).is_some())
                .then_some(acp::FX_DEFAULT_EFFORT)
        });
        if let Some(value) = effort {
            requests.push(acp::build_session_set_config_option_request(
                id,
                acp::FX_EFFORT_CONFIG_ID,
                value,
            ));
        }
    } else if configured {
        if let Some(value) = level.or_else(|| inline::implied_level(requested, &selected)) {
            requests.push(acp::build_session_set_config_option_request(
                id,
                "thought_level",
                value,
            ));
        }
    } else {
        requests.extend(option_requests(
            id,
            driver,
            option_pairs(job),
            job.access.read_only,
        ));
    }
    if !full(job) && driver == "kiro" {
        requests.push(acp::build_session_set_config_option_request(
            id,
            acp::KIRO_AUTOPILOT_CONFIG_ID,
            "off",
        ));
    }
    let mut evidence = acp_models::LevelEvidence::default();
    for mut request in requests {
        if driver == "antigravity"
            && !inline::configure_control(inline.as_ref(), &mut request, &snapshot)
        {
            continue;
        }
        if !negotiate(&mut request, &snapshot, had_descriptors, switched)? {
            continue;
        }
        if driver == "antigravity" && request.1["configId"] == "thought_level" {
            let mut session = levels::Session {
                id,
                target: &selected,
                next_id: &mut next_id,
            };
            evidence = session.apply(pipe, request, &mut snapshot).await?;
            continue;
        }
        let reply = pipe.call(next_id, request, None).await?;
        next_id += 1;
        validate_reply(&reply, id, driver, &selected)?;
        snapshot::apply(&mut snapshot, reply);
    }
    if restricted
        && (snapshot["modes"]["availableModes"].is_array()
            || descriptor(&snapshot, "mode").is_some())
    {
        mode = mode_request(&snapshot, id, generation, job.access.read_only, driver)?.or(mode);
    }
    if let Some((mode, request)) = mode {
        let applied = pipe.call(9, request, None).await?;
        validate_reply(&applied, id, driver, &selected)?;
        super::check_mode(&applied, Some(mode))?;
        snapshot::apply(&mut snapshot, applied);
    }
    if let Some(inline) = inline {
        return Ok(inline.observe(meta).await);
    }
    if evidence.accepted.is_some() || !evidence.rejected.is_empty() {
        return Ok(acp_models::observe_levels(meta, &target, &snapshot, &evidence).await);
    }
    Ok(acp_models::observe(meta, driver, &target, &snapshot).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acp::AcpProtocolGeneration::{V1, V2};

    #[test]
    fn acp_model_preflight_checks_target_without_using_source_effort() -> Result {
        let opened = json!({"configOptions":[
            {"id":"model","currentValue":"a","options":[{"group":"models","options":[{"value":"b"}]}]},
            {"id":"effort","options":[{"value":"low"}]}
        ]});
        for (driver, generation) in [("fx", V1), ("kiro", V1), ("antigravity", V2)] {
            assert_eq!(
                model_request(&opened, "s", generation, driver, "b")?,
                Some(acp::build_session_set_config_option_request(
                    "s", "model", "b"
                ))
            );
            assert!(model_request(&opened, "s", generation, driver, "a")?.is_none());
            assert!(model_request(&opened, "s", generation, driver, "bad").is_err());
        }
        let effort_only = json!({"configOptions":[{"id":"effort","options":[{"id":"low"}]}]});
        assert!(model_request(&effort_only, "s", V1, "fx", "b").is_err());
        assert!(model_request(&effort_only, "s", V1, "fx", "default")?.is_none());
        Ok(())
    }

    #[test]
    fn acp_reasoning_never_upgrades_or_guesses_vendor_order() -> Result {
        let options = [
            json!({"group":"balanced","options":[{"value":"medium"},{"value":"high"}]}),
            json!({"id":"low"}),
            json!({"value":"deep"}),
        ];
        assert_eq!(compatible(&options, "xhigh")?, Some("high"));
        assert_eq!(compatible(&options, "medium")?, Some("medium"));
        assert_eq!(compatible(&options, "minimal")?, None);
        assert_eq!(compatible(&options, "light")?, None);
        assert_eq!(compatible(&options, "deep")?, Some("deep"));
        assert!(compatible(&[json!({"value":1})], "low").is_err());
        Ok(())
    }

    #[test]
    fn acp_empty_switch_ack_keeps_explicit_thinking_levels() -> Result {
        for key in ["thought_level", "effort", "effortLevel", "reasoningEffort"] {
            for level in ["low", "medium", "high", "xhigh"] {
                let mut request = acp::build_session_set_config_option_request("s", key, level);
                for ack in [Value::Null, json!({}), json!({"modelId":"b"})] {
                    assert!(negotiate(&mut request, &ack, true, true)?);
                    assert_eq!(request.1["value"], level);
                }
                assert!(!negotiate(
                    &mut request,
                    &json!({"configOptions":[]}),
                    true,
                    true
                )?);
            }
        }
        Ok(())
    }

    #[test]
    fn acp_legacy_options_pass_through_but_known_stale_choices_do_not() -> Result {
        for key in ["effort", "thought_level", "effortLevel", "reasoningEffort"] {
            let mut request = acp::build_session_set_config_option_request("s", key, "xhigh");
            assert!(negotiate(&mut request, &json!({}), false, false)?);
            assert!(!negotiate(
                &mut request,
                &json!({"configOptions":[]}),
                false,
                false
            )?);
            assert!(!negotiate(&mut request, &json!({}), true, false)?);
            let updated = json!({"configOptions":[{"id":key,"options":[{"id":"medium"}]}]});
            assert!(negotiate(&mut request, &updated, true, false)?);
            assert_eq!(request.1["value"], "medium");
        }
        let mut mode = acp::build_session_set_config_option_request("s", "mode", "plan");
        let updated = json!({"configOptions":[{"id":"mode","options":[{"id":"ask"}]}]});
        assert!(negotiate(&mut mode, &updated, true, false).is_err());
        Ok(())
    }

    #[test]
    fn acp_rejects_unconfirmed_switches_and_malformed_replies() {
        for reply in [
            json!({"sessionId":"foreign"}),
            json!({"modelId":"a"}),
            json!({"models":{"currentModelId":"a"}}),
            json!({"configOptions":[{"id":"model","currentValue":"a"}]}),
            json!({"configOptions":"invalid"}),
            json!({"success":false}),
            json!({"error":{"message":"authentication required"}}),
        ] {
            assert!(validate_reply(&reply, "s", "antigravity", "b").is_err());
        }
    }
}
