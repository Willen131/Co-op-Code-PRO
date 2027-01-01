use super::{diagnostic_id, sanitize_selection_with_providers};
use serde_json::{Value, json};

fn settings() -> Value {
    json!({
       "providerInstances": {"ag-work":{"driver":"antigravity","config":{
           "customModels":["custom-text",{"id":"custom-object","aliases":["Local Tool"]}]
       }}},
       "providerModelPreferences":{"ag-work":{"hiddenModels":["gemini-5-private"]}}
    })
}

fn providers() -> Vec<Value> {
    vec![
        json!({"instanceId":"ag-other","models":[{"slug":"gemini-5-neon"}]}),
        json!({"instanceId":"ag-work","models":[
           {"slug":"gemini-4-neon","name":"Gemini Neon","id":"neon4","aliases":["Ag Latest"],
            "capabilities":{"optionDescriptors":[{"id":"thought_level","type":"select","options":["low","medium","high","injected"],"promptInjectedValues":["injected"]}]}},
           {"slug":"gemini-5-private","aliases":["private-id"]},
           {"slug":"version-1.0"},{"slug":"version-10"}
        ]}),
    ]
}

#[test]
fn canonicalizes_only_unique_variants_and_respects_priority() -> Result<(), String> {
    for raw in [
        "gemini4Neon",
        "gemini_4_neon",
        "Gemini 4 Neon",
        "NEON4",
        "gemini neon",
        "Ag latest",
    ] {
        for options in [Value::Null, json!({"thought_level":"high"})] {
            let mut sel = json!({"instanceId":"ag-work","model":raw,"options":options});
            sanitize_selection_with_providers(
                &settings(),
                &providers(),
                &mut sel,
                None,
                true,
                true,
            )?;
            assert_eq!(sel["model"], "gemini-4-neon");
        }
    }
    for (raw, expected) in [
        ("custom-text", "custom-text"),
        ("local_tool", "custom-object"),
        ("default", "default"),
        ("antigravity-default", "antigravity-default"),
        ("version-10", "version-10"),
    ] {
        let mut sel = json!({"instanceId":"ag-work","model":raw});
        sanitize_selection_with_providers(&settings(), &providers(), &mut sel, None, false, true)?;
        assert_eq!(sel["model"], expected);
    }
    Ok(())
}

#[test]
fn tier_aliases_cannot_bypass_model_or_option_validation() -> Result<(), String> {
    let mut config = settings();
    config["providerModelPreferences"]["ag-work"]["hiddenModels"] =
        json!(["gemini-5-private", "gemini-4-neon-low"]);
    for (model, options) in [
        ("gemini-5-private-high", json!({})),
        ("private-id-high", json!({})),
        ("Gemini Neon-low", json!({})),
        ("gemini-4-neon-high", json!({"thought_level":"medium"})),
        (
            "gemini-4-neon",
            json!({"thought_level":"high","effort":"high"}),
        ),
        ("gemini-4-neon", json!({"effort":"injected"})),
        ("gemini-4-neon", json!({"effort":"minimal"})),
        ("gemini-4-neon", json!({"effort":"high\n"})),
        ("gemini-4-neon", json!({"effort":true})),
        (
            "gemini-4-neon",
            json!([{"id":"effort","value":"high","extra":true}]),
        ),
        ("gemini-4-neon-ultra", json!({})),
    ] {
        let mut sel = json!({"instanceId":"ag-work","model":model,"options":options});
        let original = sel.clone();
        assert!(
            sanitize_selection_with_providers(&config, &providers(), &mut sel, None, true, true)
                .is_err(),
            "{original}"
        );
        assert_eq!(sel, original);
    }
    let mut sel =
        json!({"instanceId":"ag-work","model":"gemini-4-neon","options":{"thought_level":"low"}});
    sanitize_selection_with_providers(
        &settings(),
        &providers(),
        &mut sel,
        Some("gemini4Neon-high"),
        false,
        true,
    )?;
    assert_eq!(sel["model"], "gemini-4-neon");
    assert_eq!(
        sel["options"],
        json!([{"id":"thought_level","value":"high"}])
    );
    Ok(())
}

#[test]
fn withdrawn_legacy_effort_is_not_replaced_by_an_invented_preference() -> Result<(), String> {
    let settings = settings();
    let catalog = [json!({"instanceId":"ag-work","models":[
        {"slug":"gemini-2.5-pro","capabilities":{"optionDescriptors":[
            {"id":"effort","type":"select","options":[{"id":"low"}]}]}}
    ]})];
    let mut saved = json!({"instanceId":"ag-work","model":"gemini-2.5-pro",
        "options":[{"id":"effort","value":"high"}]});
    let mut explicit = saved.clone();
    sanitize_selection_with_providers(&settings, &catalog, &mut saved, None, false, false)?;
    assert_eq!(saved["options"], json!([]));
    sanitize_selection_with_providers(&settings, &catalog, &mut explicit, None, true, true)?;
    assert_eq!(explicit["options"], json!([{"id":"effort","value":"low"}]));
    Ok(())
}

#[test]
fn literal_model_ids_win_and_legacy_effort_remains_the_wire_key() -> Result<(), String> {
    let settings = settings();
    let catalog = [json!({"instanceId":"ag-work","models":[
        {"slug":"literal-high","isCustom":true},
        {"slug":"literal","capabilities":{"optionDescriptors":[
            {"id":"effort","type":"select","options":["low","high"]}]}}
    ]})];
    let mut sel = json!({"instanceId":"ag-work","model":"literal-high"});
    sanitize_selection_with_providers(&settings, &catalog, &mut sel, None, true, true)?;
    assert_eq!(sel["model"], "literal-high");
    assert_eq!(sel["options"], json!([]));
    sel["model"] = json!("literal");
    sel["options"] = json!({"thought_level":"high"});
    sanitize_selection_with_providers(&settings, &catalog, &mut sel, None, true, true)?;
    assert_eq!(sel["options"], json!([{"id":"effort","value":"high"}]));
    Ok(())
}

#[test]
fn refuses_typos_collisions_and_hidden_aliases_without_mutating() -> Result<(), String> {
    for raw in [
        "gemini 5 neon",
        "version10",
        "private-id",
        "gemini-5-private",
    ] {
        let mut sel = json!({"instanceId":"ag-work","model":"default"});
        let before = sel.clone();
        let error = sanitize_selection_with_providers(
            &settings(),
            &providers(),
            &mut sel,
            Some(raw),
            false,
            true,
        )
        .err()
        .ok_or("invalid model accepted")?;
        assert_eq!(sel, before);
        assert!(!error.contains("gemini-5-private") && !error.contains("gemini-5-neon"));
        if raw == "version10" {
            assert!(
                error.contains("Ambiguous")
                    && error.contains("'version-10'")
                    && error.contains("'version-1.0'"),
                "{error}"
            );
        } else if raw == "gemini 5 neon" {
            assert!(
                error.contains("'gemini-4-neon' (options: thought_level (low, medium, high))"),
                "{error}"
            );
            assert!(!error.contains("injected"));
        }
    }
    Ok(())
}

#[test]
fn inheritance_and_empty_catalogs_do_not_lock_out_old_selections() -> Result<(), String> {
    let mut sel = json!({"instanceId":"ag-work","model":"retired","options":{"invalid":"bad"}});
    sanitize_selection_with_providers(&settings(), &providers(), &mut sel, None, false, false)?;
    assert_eq!(sel["model"], "retired");
    assert_eq!(sel["options"], json!([]));
    for models in [
        json!([]),
        json!([{"slug":"a","isCustom":true}]),
        json!([{"slug":"antigravity-default"}]),
    ] {
        let runtime = [json!({"instanceId":"ag-work","models":models})];
        sanitize_selection_with_providers(&settings(), &runtime, &mut sel, None, false, true)?;
        assert_eq!(sel["model"], "retired");
    }
    let mut config = settings();
    config["managedPolicy"] = json!({"limits":{"providers":{"allowedDrivers":["codex"]}}});
    let err = sanitize_selection_with_providers(&config, &providers(), &mut sel, None, false, true)
        .err()
        .ok_or("policy ignored")?;
    assert!(!err.contains("gemini"));
    Ok(())
}

#[test]
fn diagnostic_is_bounded_and_only_advertises_public_model_options() -> Result<(), String> {
    assert_eq!(diagnostic_id("a\nb\r`c"), "abc");
    let mut sel =
        json!({"instanceId":"ag-work","model":"gemini4Neon","options":{"reasoningEffort":"high"}});
    let error =
        sanitize_selection_with_providers(&settings(), &providers(), &mut sel, None, true, true)
            .err()
            .ok_or("wrong option accepted")?;
    assert!(
        error.contains("unsupported antigravity option `reasoningEffort` at index 0"),
        "{error}"
    );
    assert!(error.contains("thought_level (low, medium, high)"));
    assert!(!error.contains("injected"));
    let raw = format!("bad`{}", "z".repeat(4096));
    let err = sanitize_selection_with_providers(
        &settings(),
        &providers(),
        &mut sel,
        Some(&raw),
        false,
        true,
    )
    .err()
    .ok_or("unknown model accepted")?;
    assert!(!err.contains('`') && err.len() < 600);
    Ok(())
}
