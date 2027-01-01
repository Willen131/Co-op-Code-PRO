use super::{public_option_descriptor, sanitize_selection_with_providers};
use serde_json::{Value, json};

#[test]
fn mcp_defaults_are_valid_choices_and_exclude_prompt_only_values() {
    let descriptor = json!({
        "id":"thought_level", "type":"select", "currentValue":"low",
        "options":[{"id":"hidden","isDefault":true},{"id":"low"},{"id":"high","isDefault":true}],
        "promptInjectedValues":["hidden"]
    });
    assert_eq!(
        public_option_descriptor("antigravity", &descriptor),
        Some(json!({"id":"thought_level","values":["low","high"],"default":"high"}))
    );
    let toggle = json!({"id":"fastMode","type":"boolean","currentValue":false});
    assert_eq!(
        public_option_descriptor("claudeAgent", &toggle),
        Some(json!({"id":"fastMode","values":[false,true],"default":false}))
    );
}

fn sample_providers() -> Vec<Value> {
    vec![
        json!({
            "instanceId": "codex-work",
            "driver": "codex",
            "models": [
                {
                    "slug": "gpt-5.4",
                    "name": "GPT-5.4", "aliases": ["5.4"],
                    "isCustom": false,
                    "capabilities": {"optionDescriptors": [
                        {"id": "reasoningEffort", "type": "select", "options": [{"id": "low"}, {"id": "high"}]},
                        {"id": "serviceTier", "type": "select", "options": [{"id": "default"}, {"id": "priority"}]}
                    ]}
                },
                {"slug": "gpt-4.1", "name": "GPT-4.1", "isCustom": false, "capabilities": {"optionDescriptors": []}},
                {"slug": "gpt-fallback", "name": "GPT Fallback", "isCustom": false, "capabilities": null},
                {"slug": "gpt-unprobed", "name": "GPT Unprobed", "isCustom": false, "capabilitiesProbed": false, "capabilities": {"optionDescriptors": []}}
            ]
        }),
        json!({
            "instanceId": "claudeAgent",
            "driver": "claudeAgent",
            "models": [
                {
                    "slug": "claude-sonnet-4-6",
                    "name": "Claude Sonnet 4.6",
                    "aliases": ["sonnet-alias"],
                    "isCustom": false,
                    "capabilities": {"optionDescriptors": [
                        {"id": "effort", "type": "select", "options": [{"id": "low"}, {"id": "medium"}, {"id": "high"}, {"id": "ultrathink"}], "promptInjectedValues": ["ultrathink"]},
                        {"id": "thinking", "type": "boolean"}
                    ]}
                },
                {
                    "slug": "claude-opus-4-6",
                    "name": "Claude Opus 4.6",
                    "isCustom": false,
                    "capabilities": {"optionDescriptors": [
                        {"id": "effort", "type": "select", "options": [{"id": "low"}, {"id": "high"}, {"id": "xhigh"}]},
                        {"id": "ultracode", "type": "boolean"}
                    ]}
                }
            ]
        }),
    ]
}

#[test]
fn unprobed_reasoning_defers_to_handshake_without_relaxing_known_or_custom_options()
-> Result<(), String> {
    let settings = json!({"providerInstances":{"work":{"driver":"kiro"}}});
    let mut providers = vec![json!({"instanceId":"work","models":[{
        "slug":"model", "capabilitiesProbed":false,
        "capabilities":{"optionDescriptors":[{"type":"select","id":"agent","options":[{"id":"reviewer"}]}]}
    }]})];
    let mut selection = json!({"instanceId":"work","model":"model",
        "options":[{"id":"agent","value":"reviewer"},{"id":"effort","value":"high"}]});
    sanitize_selection_with_providers(&settings, &providers, &mut selection, None, true, true)?;
    assert_eq!(selection["options"][1]["value"], "high");
    for (index, bad) in [(0, "unknown"), (1, "--flag")] {
        let mut invalid = selection.clone();
        invalid["options"][index]["value"] = json!(bad);
        assert!(
            sanitize_selection_with_providers(&settings, &providers, &mut invalid, None, true, true)
                .is_err()
        );
    }
    providers[0]["models"][0]["isCustom"] = json!(true);
    assert!(
        sanitize_selection_with_providers(&settings, &providers, &mut selection, None, true, true)
            .is_err()
    );
    providers[0]["models"][0]["isCustom"] = json!(false);
    providers[0]["models"][0]["capabilitiesProbed"] = json!(true);
    assert!(
        sanitize_selection_with_providers(&settings, &providers, &mut selection, None, true, true)
            .is_err()
    );
    Ok(())
}

#[test]
fn only_an_explicit_empty_select_accepts_driver_validated_free_text() -> Result<(), String> {
    let descriptor =
        json!({"id":"variant","type":"select","options":[],"promptInjectedValues":["prompt-only"]});
    assert_eq!(
        public_option_descriptor("opencode", &descriptor),
        Some(json!({"id":"variant","values":[]}))
    );
    assert_eq!(public_option_descriptor("codex", &descriptor), None);
    let mut providers = vec![json!({"instanceId":"opencode","models":[{
        "slug":"model","capabilities":{"optionDescriptors":[descriptor]}
    }]})];
    let mut selection = json!({"instanceId":"opencode","model":"model","options":[{"id":"variant","value":"dynamic"}]});
    let settings = json!({});
    sanitize_selection_with_providers(&settings, &providers, &mut selection, None, true, true)?;
    for bad in [
        json!(true),
        json!(null),
        json!("--bad"),
        json!("prompt-only"),
        json!("control\nchar"),
    ] {
        let mut invalid = selection.clone();
        invalid["options"][0]["value"] = bad;
        assert!(
            sanitize_selection_with_providers(&settings, &providers, &mut invalid, None, true, true)
                .is_err()
        );
    }
    for malformed in [
        json!({"id":"variant","options":[]}),
        json!({"id":"variant","type":"select"}),
        json!({"id":"variant","type":"select","options":null}),
        json!({"id":"variant","type":"select","options":[{"id":"--bad"}]}),
    ] {
        providers[0]["models"][0]["capabilities"]["optionDescriptors"][0] = malformed;
        let mut invalid = selection.clone();
        assert!(
            sanitize_selection_with_providers(&settings, &providers, &mut invalid, None, true, true)
                .is_err()
        );
        sanitize_selection_with_providers(&settings, &providers, &mut invalid, None, false, false)?;
        assert_eq!(invalid["options"], json!([]));
    }
    Ok(())
}

#[test]
fn inherited_values_are_projected_and_explicit_errors_do_not_echo_user_values() -> Result<(), String>
{
    let (settings, providers) = (sample_settings(), sample_providers());
    let mut selection = json!({"instanceId":"codex-work","model":"gpt-5.4",
        "options":[{"id":"reasoningEffort","value":"high","legacy":{"secret":true}}]});
    assert!(
        sanitize_selection_with_providers(&settings, &providers, &mut selection, None, true, true)
            .is_err()
    );
    sanitize_selection_with_providers(&settings, &providers, &mut selection, None, false, false)?;
    assert_eq!(
        selection["options"],
        json!([{"id":"reasoningEffort","value":"high"}])
    );
    for n in [1, 2] {
        selection["options"] = Value::Array(vec![
            json!({"id": format!("a\n{}", "z".repeat(5000)), "value":"sensitive-data"});
            n
        ]);
        let saved = selection.clone();
        let error =
            sanitize_selection_with_providers(&settings, &providers, &mut selection, None, true, true)
                .err()
                .ok_or("expected rejection")?;
        assert!(error.len() < 512 && !error.contains("sensitive-data") && !error.contains('\n'));
        assert_eq!(selection, saved);
    }
    Ok(())
}

#[test]
fn explicit_values_keep_control_characters_until_driver_validation() {
    for value in ["low\n", "\tlow", "-flag"] {
        let mut selection = json!({"instanceId":"opencode","model":"unknown","options":[{"id":"variant","value":value}]});
        assert!(
            sanitize_selection_with_providers(&json!({}), &[], &mut selection, None, true, true).is_err()
        );
    }
}

fn sample_settings() -> Value {
    json!({
        "providerInstances": {
            "codex-work": {
                "driver": "codex",
                "config": {"customModels": [{
                    "slug": "custom-codex",
                    "capabilities": {"optionDescriptors": [
                        {"id": "reasoningEffort", "type": "select", "options": [{"id": "low"}, {"id": "medium"}]}
                    ]}
                }]}
            }
        }
    })
}

#[test]
fn target_model_change_clears_inherited_options_while_same_model_sanitizes() -> Result<(), String> {
    let (settings, providers) = (sample_settings(), sample_providers());
    let mut sel = json!({"instanceId": "codex-work", "model": "gpt-5.4", "options": [
        {"id": "reasoningEffort", "value": "high"}, {"id": "effort", "value": "high"}
    ]});
    sanitize_selection_with_providers(&settings, &providers, &mut sel, Some("gpt-5.4"), false, true)?;
    assert_eq!(
        sel["options"],
        json!([{"id": "reasoningEffort", "value": "high"}])
    );

    sanitize_selection_with_providers(&settings, &providers, &mut sel, Some("gpt-4.1"), false, true)?;
    assert_eq!(sel["model"], "gpt-4.1");
    assert_eq!(sel["options"], json!([]));
    Ok(())
}

#[test]
fn explicit_and_inherited_ultracode_preserve_false_and_require_support() -> Result<(), String> {
    let providers = sample_providers();
    for explicit in [true, false] {
        for options in [
            json!({"effort":"ultracode","ultracode":false}),
            json!([{"id":"effort","value":"ultracode"},{"id":"ultracode","value":false}]),
        ] {
            let mut selection = json!({"instanceId":"claudeAgent","model":"claude-opus-4-6","options":options});
            sanitize_selection_with_providers(&Value::Null, &providers, &mut selection, None, explicit, explicit)?;
            assert_eq!(selection["options"],json!([{"id":"effort","value":"xhigh"},{"id":"ultracode","value":false}]));
        }
        let mut selection = json!({"instanceId":"claudeAgent","model":"sonnet-alias","options":{"effort":"ultracode"}});
        sanitize_selection_with_providers(&Value::Null, &providers, &mut selection, None, explicit, explicit)?;
        assert_eq!(selection["options"], json!([]));
        selection["options"] = json!({"effort":"ultracode","ultracode":true});
        let original = selection.clone();
        let result = sanitize_selection_with_providers(&Value::Null, &providers, &mut selection, None, explicit, explicit);
        if explicit {
            assert!(result.is_err());
            assert_eq!(selection, original);
        } else {
            result?;
            assert_eq!(selection["options"], json!([]));
        }
    }
    Ok(())
}

#[test]
fn inherited_strips_incompatible_and_migrates_legacy_ultracode() -> Result<(), String> {
    let (settings, providers) = (sample_settings(), sample_providers());
    let mut sonnet = json!({"instanceId": "claudeAgent", "model": "sonnet-alias", "options": [
        {"id": "effort", "value": "max"}, {"id": "thinking", "value": true}, {"id": "unknown", "value": "x"}
    ]});
    sanitize_selection_with_providers(&settings, &providers, &mut sonnet, None, false, false)?;
    assert_eq!(
        sonnet["options"],
        json!([{"id": "thinking", "value": true}])
    );

    let mut opus = json!({"instanceId": "claudeAgent", "model": "claude-opus-4-6", "options": [
        {"id": "effort", "value": "ultracode"}
    ]});
    sanitize_selection_with_providers(&settings, &providers, &mut opus, None, false, false)?;
    assert_eq!(
        opus["options"],
        json!([{"id": "effort", "value": "xhigh"}, {"id": "ultracode", "value": true}])
    );
    Ok(())
}

#[test]
fn explicit_incompatible_options_report_valid_candidates() -> Result<(), String> {
    let (settings, providers) = (sample_settings(), sample_providers());
    let mut bad_choice = json!({"instanceId": "claudeAgent", "model": "claude-sonnet-4-6", "options": [{"id": "effort", "value": "max"}]});
    let err = sanitize_selection_with_providers(&settings, &providers, &mut bad_choice, None, true, true)
        .err()
        .ok_or_else(|| String::from("expected invalid effort choice error"))?;
    assert!(
        err.contains("low, medium, high") && !err.contains("ultrathink"),
        "{err}"
    );

    let mut injected = json!({"instanceId": "claudeAgent", "model": "claude-sonnet-4-6", "options": [{"id": "effort", "value": "ultrathink"}]});
    assert!(
        sanitize_selection_with_providers(&settings, &providers, &mut injected, None, true, true)
            .is_err()
    );

    let mut bad_bool = json!({"instanceId": "claudeAgent", "model": "claude-sonnet-4-6", "options": [{"id": "thinking", "value": "yes"}]});
    let err = sanitize_selection_with_providers(&settings, &providers, &mut bad_bool, None, true, true)
        .err()
        .ok_or_else(|| String::from("expected boolean option error"))?;
    assert!(err.contains("false, true"), "{err}");

    let mut bad_id = json!({"instanceId": "claudeAgent", "model": "claude-opus-4-6", "options": [{"id": "fastMode", "value": true}]});
    let err = sanitize_selection_with_providers(
        &settings,
        &providers,
        &mut bad_id,
        Some("claude-sonnet-4-6"),
        true, true,
    )
    .err()
    .ok_or_else(|| String::from("expected unsupported option id error"))?;
    assert!(
        err.contains("effort (low, medium, high)") && err.contains("thinking (false, true)"),
        "{err}"
    );
    assert_eq!(bad_id["model"], "claude-opus-4-6");
    Ok(())
}

#[test]
fn catalog_miss_no_descriptors_and_custom_models_behave_as_specified() -> Result<(), String> {
    let (settings, providers) = (sample_settings(), sample_providers());
    for model in ["uncataloged-model", "gpt-fallback", "gpt-unprobed"] {
        let mut explicit_ok = json!({"instanceId": "codex-work", "model": model, "options": [{"id": "reasoningEffort", "value": "xhigh"}]});
        sanitize_selection_with_providers(&settings, &providers, &mut explicit_ok, None, true, true)?;
        let mut explicit_bad = json!({"instanceId": "codex-work", "model": model, "options": [{"id": "effort", "value": "high"}]});
        assert!(
            sanitize_selection_with_providers(&settings, &providers, &mut explicit_bad, None, true, true)
                .is_err()
        );
        let mut inherited = json!({"instanceId": "codex-work", "model": model, "options": [
            {"id": "reasoningEffort", "value": "xhigh"}, {"id": "effort", "value": "high"}
        ]});
        sanitize_selection_with_providers(&settings, &providers, &mut inherited, None, false, false)?;
        assert_eq!(
            inherited["options"],
            json!([{"id": "reasoningEffort", "value": "xhigh"}])
        );
    }
    let mut probed_empty = json!({"instanceId": "codex-work", "model": "gpt-4.1", "options": [{"id": "reasoningEffort", "value": "high"}]});
    assert!(
        sanitize_selection_with_providers(&settings, &providers, &mut probed_empty, None, true, true)
            .is_err()
    );
    sanitize_selection_with_providers(&settings, &providers, &mut probed_empty, None, false, false)?;
    assert_eq!(probed_empty["options"], json!([]));

    let mut aliased = json!({"instanceId": "codex-work", "model": "5.4", "options": [{"id": "reasoningEffort", "value": "xhigh"}]});
    let err = sanitize_selection_with_providers(&settings, &providers, &mut aliased, None, true, true)
        .err()
        .ok_or_else(|| String::from("expected alias descriptor error"))?;
    assert!(err.contains("low, high"), "{err}");

    let mut custom = json!({"instanceId": "codex-work", "model": "custom-codex", "options": [{"id": "reasoningEffort", "value": "high"}]});
    let err = sanitize_selection_with_providers(&settings, &providers, &mut custom, None, true, true)
        .err()
        .ok_or_else(|| String::from("expected custom model descriptor error"))?;
    assert!(err.contains("low, medium"), "{err}");
    Ok(())
}

#[test]
fn cyber_access_program_sanitizes_cataloged_and_uncataloged_codex_models() -> Result<(), String> {
    let desc = json!({
        "id": "cyberAccessProgram", "type": "select",
        "options": [{"id": "standard"}, {"id": "program-v2.acme_lab"}, {"id": "-bad"}],
        "default": "-bad"
    });
    assert_eq!(
        public_option_descriptor("codex", &desc),
        Some(json!({"id": "cyberAccessProgram", "values": ["standard", "program-v2.acme_lab"]}))
    );
    assert_eq!(public_option_descriptor("grok", &desc), None);

    let settings = sample_settings();
    let providers = vec![json!({
        "instanceId": "codex-work", "driver": "codex",
        "models": [
            {"slug": "gpt-5.4", "capabilities": {"optionDescriptors": [desc]}},
            {"slug": "gpt-fallback", "capabilities": null}
        ]
    })];
    let mut cataloged = json!({"instanceId": "codex-work", "model": "gpt-5.4",
        "options": [{"id": "cyberAccessProgram", "value": "standard"}]});
    sanitize_selection_with_providers(&settings, &providers, &mut cataloged, None, true, true)?;
    assert_eq!(
        cataloged["options"],
        json!([{"id": "cyberAccessProgram", "value": "standard"}])
    );

    let mut bad_cataloged = json!({"instanceId": "codex-work", "model": "gpt-5.4",
        "options": [{"id": "cyberAccessProgram", "value": "-bad"}]});
    let err =
        sanitize_selection_with_providers(&settings, &providers, &mut bad_cataloged, None, true, true)
            .err()
            .ok_or_else(|| String::from("expected invalid cyberAccessProgram error"))?;
    assert!(
        err.contains("Valid options: cyberAccessProgram (standard, program-v2.acme_lab)."),
        "{err}"
    );

    for value in ["standard", "program-v2.acme_lab"] {
        let mut uncat = json!({"instanceId": "codex-work", "model": "gpt-fallback",
            "options": [{"id": "cyberAccessProgram", "value": value}]});
        sanitize_selection_with_providers(&settings, &providers, &mut uncat, None, true, true)?;
        assert_eq!(
            uncat["options"],
            json!([{"id": "cyberAccessProgram", "value": value}])
        );
    }
    for invalid in [json!("-bad"), json!("a/b"), json!(" x"), json!(true)] {
        let mut bad = json!({"instanceId": "codex-work", "model": "gpt-fallback",
            "options": [{"id": "cyberAccessProgram", "value": invalid}]});
        assert!(
            sanitize_selection_with_providers(&settings, &providers, &mut bad, None, true, true).is_err()
        );
    }
    let mut inherited = json!({"instanceId": "codex-work", "model": "gpt-5.4", "options": [
        {"id": "cyberAccessProgram", "value": " standard "},
        {"id": "cyberAccessProgram", "value": "-bad"}
    ]});
    sanitize_selection_with_providers(&settings, &providers, &mut inherited, None, false, false)?;
    assert_eq!(
        inherited["options"],
        json!([{"id": "cyberAccessProgram", "value": "standard"}])
    );

    let mut grok = json!({"instanceId": "grok", "model": "grok-4",
        "options": [{"id": "cyberAccessProgram", "value": "standard"}]});
    assert!(sanitize_selection_with_providers(&settings, &[], &mut grok, None, true, true).is_err());
    sanitize_selection_with_providers(&settings, &[], &mut grok, None, false, false)?;
    assert_eq!(grok["options"], json!([]));
    Ok(())
}
