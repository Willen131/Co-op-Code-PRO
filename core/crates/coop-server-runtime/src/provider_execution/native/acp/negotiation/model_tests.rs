use super::*;
use acp::AcpProtocolGeneration::{V1, V2};

#[test]
fn antigravity_sentinels_never_switch_or_pin_a_concrete_model() -> Result {
    let opened = json!({"models":{
        "currentModelId":"agent-choice",
        "availableModels":[{"modelId":"agent-choice"}]
    }});
    let reply = json!({"sessionId":"s","models":{"currentModelId":"another-choice"}});
    for sentinel in ["default", "antigravity-default"] {
        let selected = resolve_model(&opened, "antigravity", sentinel, None)?;
        for generation in [V1, V2] {
            assert!(model_request(&opened, "s", generation, "antigravity", &selected)?.is_none());
        }
        validate_target(&reply, "s", "antigravity", sentinel)?;
        assert!(validate_target(&reply, "other", "antigravity", sentinel).is_err());
        assert!(validate_reply(&json!({"success":false}), "s", "antigravity", sentinel).is_err());
    }
    assert!(resolve_model(&opened, "grok", "antigravity-default", None).is_err());
    assert!(validate_target(&reply, "s", "grok", "antigravity-default").is_err());
    Ok(())
}

#[test]
fn canonical_model_id_is_used_on_the_wire_and_when_checking_replies() -> Result {
    let opened = json!({"models":{"currentModelId":"A","availableModels":[
        {"modelId":"A"}, {"id":"Agent-2.5-Pro"}, {"modelId":"Agent-2.5-Pro"}
    ]}});
    for driver in ["antigravity", "grok", "acpRegistry", "kiro", "fx"] {
        let selected = resolve_model(&opened, driver, "AGENT_2_5 Pro", None)?;
        assert_eq!(selected, "Agent-2.5-Pro");
        for generation in [V1, V2] {
            let request = model_request(&opened, "s", generation, driver, &selected)?;
            let expected = if matches!(driver, "fx" | "kiro") {
                acp::build_session_set_config_option_request("s", "model", "Agent-2.5-Pro")
            } else {
                acp::build_session_set_model_request(generation, "s", "Agent-2.5-Pro")
            };
            assert_eq!(request, Some(expected));
        }
        validate_reply(&json!({"modelId":"Agent-2.5-Pro"}), "s", driver, &selected)?;
        assert!(validate_reply(&opened, "s", driver, &selected).is_err());
        let same = resolve_model(&opened, driver, "a", None)?;
        assert!(model_request(&opened, "s", V1, driver, &same)?.is_none());
    }
    Ok(())
}

#[test]
fn exact_id_wins_but_ambiguous_or_missing_ids_fail_with_session_choices() -> Result {
    let opened = json!({"models":{"currentModelId":"missing","availableModels":[
        {"modelId":"agent-pro"}, {"id":"AGENT_PRO"}, {"id":"safe\n`name"}
    ]}});
    assert_eq!(
        resolve_model(&opened, "antigravity", "AGENT_PRO", None)?,
        "AGENT_PRO"
    );
    for (selected, reason) in [
        ("agent.pro", "ambiguous"),
        ("missing", "unavailable"),
        ("bad\n`id", "unavailable"),
        ("safename", "unavailable"),
    ] {
        let error = resolve_model(&opened, "antigravity", selected, None)
            .err()
            .ok_or("unexpected model resolution")?
            .to_string();
        for detail in [
            reason,
            "availableModels",
            "agent-pro",
            "AGENT_PRO",
            "safename",
        ] {
            assert!(error.contains(detail), "{error}");
        }
        assert!(!error.contains(char::is_control));
        assert!(!error.contains('`'));
    }
    Ok(())
}

#[test]
fn missing_or_empty_catalog_leaves_the_requested_id_intact() -> Result {
    for opened in [json!({}), json!({"models":{"availableModels":[]}})] {
        assert_eq!(
            resolve_model(&opened, "grok", "vendor/model-2", None)?,
            "vendor/model-2"
        );
    }
    let opened = json!({"models":{"availableModels":[{"name":"vendor/model-2"}]}});
    assert!(resolve_model(&opened, "grok", "vendor/model-2", None).is_err());
    Ok(())
}

pub(super) fn agy_inventory() -> Result<Value> {
    let models: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../scripts/approval-journey/agy-models.json"
    )))
    .map_err(|e| e.to_string())?;
    assert_eq!(models.as_array().map(Vec::len), Some(23));
    Ok(json!({"models":{"availableModels":models,"currentModelId":"gemini-4-neon-low"}}))
}

#[test]
fn mixed_model_aliases_respect_literal_ids_and_ambiguous_families() -> Result {
    let mut opened = agy_inventory()?;
    opened["configOptions"] = json!([{"id":"model","currentValue":"gemini-4-neon","options":[
        {"value":"gemini-4-neon"},{"value":"Agent_1"},{"value":"agent-1"},{"value":"agent-1-high"}
    ]}]);
    for (requested, expected, tier) in [
        ("Gemini 4 Neon", "gemini-4-neon", None),
        ("Gemini 4 Neon Low", "gemini-4-neon", Some("low")),
        ("agent-1-high", "agent-1-high", None),
        ("Agent_1-medium", "Agent_1", Some("medium")),
    ] {
        let selected = resolve_model(&opened, "antigravity", requested, None)?;
        assert_eq!(selected, expected);
        assert_eq!(inline::implied_level(requested, &selected), tier);
        assert!(inline::InlineModel::advertised(&opened, "antigravity", &selected).is_none());
        let request = model_request(&opened, "s", V1, "antigravity", &selected)?;
        if selected == "gemini-4-neon" {
            assert!(request.is_none());
        } else {
            assert_eq!(
                request,
                Some(acp::build_session_set_config_option_request(
                    "s", "model", expected
                ))
            );
        }
    }
    for bad in [
        "agent.1",
        "agent.1-low",
        "gemini-4-carbon-high",
        "gemini-4-neon-huge",
    ] {
        assert!(resolve_model(&opened, "antigravity", bad, None).is_err());
    }
    Ok(())
}

#[test]
fn mixed_confirmations_check_every_wire_id_and_preserve_explicit_tiers() -> Result {
    let reply = json!({"models":{"currentModelId":"carbon-high"},
        "configOptions":[{"id":"model","currentValue":"carbon"}]});
    validate_reply(&reply, "s", "antigravity", "carbon")?;
    validate_reply(&reply, "s", "antigravity", "carbon-high")?;
    for target in ["carbon-low", "carbon-high-medium", "car", "neon"] {
        assert!(validate_reply(&reply, "s", "antigravity", target).is_err());
    }
    assert!(validate_reply(&reply, "s", "grok", "carbon").is_err());
    for field in ["currentModelId", "modelId"] {
        let mut contradictory = reply.clone();
        contradictory[field] = json!("neon-high");
        assert!(validate_reply(&contradictory, "s", "antigravity", "carbon").is_err());
    }
    let mut contradictory = reply;
    contradictory["configOptions"] = json!([
        {"id":"model","currentValue":"carbon"},{"id":"model","currentValue":"neon"}
    ]);
    assert!(validate_reply(&contradictory, "s", "antigravity", "carbon").is_err());
    Ok(())
}

#[test]
fn agy_inline_tiers_use_wire_id_for_switch_and_confirmation() -> Result {
    let opened = agy_inventory()?;
    for (slug, level, expected) in [
        ("gemini-4-neon", Some("high"), "gemini-4-neon-high"),
        ("Gemini 4 Neon", Some("xhigh"), "gemini-4-neon-xhigh"),
        ("gemini-4-carbon", Some("xhigh"), "gemini-4-carbon-high"),
        ("gemini-4-neon", None, "gemini-4-neon-low"),
        ("gemini-4-hydrogen", None, "gemini-4-hydrogen-high"),
        ("gemini-helium-medium", None, "gemini-helium-medium"),
        ("claude-opus-5-5", Some("medium"), "claude-opus-5-5-medium"),
        ("claude-sonnet-5-5", Some("max"), "claude-sonnet-5-5-high"),
        (
            "gemini-pro-orchestrator-neon",
            None,
            "gemini-pro-orchestrator-neon",
        ),
        ("gemini-pro-orchestrator", None, "gemini-pro-orchestrator"),
    ] {
        let wire = resolve_model(&opened, "antigravity", slug, level)?;
        assert_eq!(wire, expected);
        validate_reply(
            &json!({"models":{"currentModelId":expected}}),
            "s",
            "antigravity",
            &wire,
        )?;
        let request = model_request(&opened, "s", V1, "antigravity", &wire)?;
        assert_eq!(request.is_none(), expected == "gemini-4-neon-low");
        if let Some((_, params)) = request {
            assert_eq!(params["modelId"], expected);
        }
    }
    assert!(resolve_model(&opened, "antigravity", "gemini-4-neon", Some("minimal")).is_err());
    assert!(resolve_model(&opened, "antigravity", "gemini-4-neon", Some("huge")).is_err());
    assert!(resolve_model(&opened, "grok", "gemini-4-neon", Some("high")).is_err());
    assert!(validate_reply(&opened, "s", "antigravity", "gemini-4-neon-high").is_err());
    Ok(())
}

#[test]
fn inline_tiers_never_shadow_a_literal_or_pick_an_ambiguous_family() -> Result {
    let mut opened = json!({"models":{"availableModels":[
        {"id":"Agent_1-high"}, {"id":"agent-1-low"}, {"id":"agent-1-medium"}
    ]}});
    assert!(resolve_model(&opened, "antigravity", "Agent.1", Some("high")).is_err());
    assert_eq!(
        resolve_model(&opened, "antigravity", "agent-1", Some("high"))?,
        "agent-1-medium"
    );
    opened["models"]["availableModels"][0] = json!({"id":"agent-1"});
    assert_eq!(
        resolve_model(&opened, "antigravity", "agent_1", Some("high"))?,
        "agent-1"
    );
    Ok(())
}

#[test]
fn suffix_only_selection_skips_empty_acks_but_honors_explicit_controls() -> Result {
    let opened = agy_inventory()?;
    let inline = inline::InlineModel::advertised(&opened, "antigravity", "gemini-4-carbon-high")
        .ok_or("missing inline model")?;
    for id in ["thought_level", "effort"] {
        let mut request = acp::build_session_set_config_option_request("s", id, "xhigh");
        for snapshot in [json!({}), Value::Null, json!({"configOptions":[]})] {
            assert!(!inline::configure_control(
                Some(&inline),
                &mut request,
                &snapshot
            ));
        }
        let updated = json!({"configOptions":[{"id":"effort","options":[{"id":"high"}]}]});
        assert!(inline::configure_control(
            Some(&inline),
            &mut request,
            &updated
        ));
        assert_eq!(request.1["configId"], "effort");
        assert_eq!(request.1["value"], "high");
    }
    assert!(
        inline::InlineModel::advertised(&opened, "antigravity", "gemini-pro-orchestrator-neon")
            .is_none()
    );
    assert!(
        inline::InlineModel::advertised(&opened, "antigravity", "gemini-4-carbon-xhigh").is_none()
    );
    Ok(())
}

#[test]
fn unprobed_antigravity_uses_the_sessions_only_reasoning_control() -> Result {
    for (alias, id) in [("effort", "thought_level"), ("thought_level", "effort")] {
        let snapshot = json!({"configOptions":[{"id":id,"options":[{"value":"high"}]}]});
        let mut request = acp::build_session_set_config_option_request("s", alias, "xhigh");
        assert!(inline::configure_control(None, &mut request, &snapshot));
        assert!(negotiate(&mut request, &snapshot, true, false)?);
        assert_eq!(request.1["configId"], id);
        assert_eq!(request.1["value"], "high");
    }
    Ok(())
}
