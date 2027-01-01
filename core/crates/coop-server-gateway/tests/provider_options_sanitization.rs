use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use coop_server_gateway::auth::random_hex;
use coop_server_gateway::provider_option_sanitizer::sanitize_selection;
use serde_json::{Value, json};

#[path = "provider_options_sanitization/driver_matrix.rs"]
mod driver_matrix;

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

struct TempHome(PathBuf);

impl TempHome {
    fn new(tag: &str) -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!("coop-opt-san-{tag}-{}", random_hex(8)));
        fs::create_dir_all(dir.join("caches"))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write_cache(&self, instance_id: &str, snapshot: &Value) -> TestResult {
        let file = self.0.join("caches").join(format!("{instance_id}.json"));
        fs::write(file, serde_json::to_vec(snapshot)?)?;
        Ok(())
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn opencode_cache_snapshot() -> Value {
    json!({
        "provider": {
            "instanceId": "opencode",
            "driver": "opencode",
            "installed": true,
            "version": "1.2.0",
            "auth": { "status": "authenticated" },
            "models": [
                {
                    "slug": "opencode/claude-sonnet-4-6",
                    "name": "Claude Sonnet 4.6",
                    "isCustom": false,
                    "capabilities": {
                        "optionDescriptors": [
                            {
                                "id": "variant",
                                "type": "select",
                                "options": [
                                    { "id": "low" },
                                    { "id": "medium" },
                                    { "id": "high" }
                                ]
                            }
                        ]
                    }
                },
                {
                    "slug": "opencode/mimo-v2.6-flash-free",
                    "name": "MiMo v2.6 Flash Free",
                    "isCustom": false,
                    "capabilities": {
                        "optionDescriptors": []
                    }
                }
            ]
        }
    })
}

#[test]
fn opencode_switch_to_mimo_clears_inherited_variant() -> TestResult {
    let home = TempHome::new("opencode-switch")?;
    home.write_cache("opencode", &opencode_cache_snapshot())?;
    let settings = json!({
        "providerInstances": {
            "opencode": { "driver": "opencode", "enabled": true }
        }
    });

    let mut selection = json!({
        "instanceId": "opencode",
        "model": "opencode/claude-sonnet-4-6",
        "options": [{ "id": "variant", "value": "low" }]
    });
    sanitize_selection(
        home.path(),
        &settings,
        &mut selection,
        Some("opencode/claude-sonnet-4-6"),
        false, true,
    )?;
    assert_eq!(
        selection["options"],
        json!([{ "id": "variant", "value": "low" }])
    );

    sanitize_selection(
        home.path(),
        &settings,
        &mut selection,
        Some("opencode/mimo-v2.6-flash-free"),
        false, true,
    )?;
    assert_eq!(selection["instanceId"], "opencode");
    assert_eq!(selection["model"], "opencode/mimo-v2.6-flash-free");
    assert_eq!(selection["options"], json!([]));

    let mut explicit = json!({
        "instanceId": "opencode",
        "model": "opencode/claude-sonnet-4-6",
        "options": [{ "id": "variant", "value": "low" }]
    });
    let err = sanitize_selection(
        home.path(),
        &settings,
        &mut explicit,
        Some("opencode/mimo-v2.6-flash-free"),
        true, true,
    )
    .err()
    .ok_or("expected unsupported variant error for mimo-v2.6-flash-free")?;
    assert!(
        err.contains("variant") && err.contains("opencode/mimo-v2.6-flash-free"),
        "{err}"
    );
    assert_eq!(explicit["model"], "opencode/claude-sonnet-4-6");
    Ok(())
}

#[test]
fn preset_invalid_variant_is_stripped_without_failing() -> TestResult {
    let home = TempHome::new("preset-strip")?;
    home.write_cache("opencode", &opencode_cache_snapshot())?;
    let settings = json!({
        "providerInstances": {
            "opencode": { "driver": "opencode", "enabled": true }
        },
        "agentPresets": [
            {
                "id": "preset-bad-variant",
                "modelSelection": {
                    "instanceId": "opencode",
                    "model": "opencode/claude-sonnet-4-6",
                    "options": [
                        { "id": "variant", "value": "turbo" },
                        { "id": "effort", "value": "high" }
                    ]
                }
            },
            {
                "id": "preset-mimo-variant",
                "modelSelection": {
                    "instanceId": "opencode",
                    "model": "opencode/mimo-v2.6-flash-free",
                    "options": [{ "id": "variant", "value": "low" }]
                }
            },
            {
                "id": "preset-trimmed-valid",
                "modelSelection": {
                    "instanceId": "opencode",
                    "model": "opencode/claude-sonnet-4-6",
                    "options": [
                        { "id": "variant", "value": " high " },
                        { "id": "variant", "value": "turbo" }
                    ]
                }
            }
        ]
    });

    let presets = settings["agentPresets"]
        .as_array()
        .ok_or("agentPresets missing")?;
    let expected = [
        json!([]),
        json!([]),
        json!([{ "id": "variant", "value": "high" }]),
    ];
    for (preset, want) in presets.iter().zip(expected) {
        let mut selection = preset["modelSelection"].clone();
        sanitize_selection(home.path(), &settings, &mut selection, None, false, false)?;
        assert_eq!(selection["options"], want, "preset {}", preset["id"]);
    }
    Ok(())
}

#[test]
fn cataloged_explicit_invalid_variant_lists_candidates_while_uncataloged_custom_passes()
-> TestResult {
    let home = TempHome::new("catalog-vs-custom")?;
    home.write_cache("opencode", &opencode_cache_snapshot())?;
    let settings = json!({
        "providerInstances": {
            "opencode": {
                "driver": "opencode",
                "enabled": true,
                "config": {
                    "customModels": [{
                        "slug": "custom/openrouter-preview",
                        "name": "OpenRouter Preview",
                        "isCustom": true,
                        "capabilities": { "optionDescriptors": [] }
                    }]
                }
            }
        }
    });

    let mut cataloged = json!({
        "instanceId": "opencode",
        "model": "opencode/claude-sonnet-4-6",
        "options": [{ "id": "variant", "value": "ultra" }]
    });
    let err = sanitize_selection(home.path(), &settings, &mut cataloged, None, true, true)
        .err()
        .ok_or("expected invalid variant candidate error")?;
    assert!(
        !err.contains("ultra") && err.contains("variant") && err.contains("low, medium, high"),
        "{err}"
    );

    for model in ["custom/local-unlisted", "custom/openrouter-preview"] {
        let mut custom = json!({
            "instanceId": "opencode",
            "model": model,
            "options": [{ "id": "variant", "value": "ultra" }]
        });
        sanitize_selection(home.path(), &settings, &mut custom, None, true, true)?;
        assert_eq!(
            custom["options"],
            json!([{ "id": "variant", "value": "ultra" }])
        );
    }

    for unsafe_val in ["-inject", "bad\nctrl", "bad\0ctrl"] {
        let mut unsafe_custom = json!({
            "instanceId": "opencode",
            "model": "custom/local-unlisted",
            "options": [{ "id": "variant", "value": unsafe_val }]
        });
        assert!(
            sanitize_selection(home.path(), &settings, &mut unsafe_custom, None, true, true).is_err()
        );
    }
    Ok(())
}

#[test]
fn codex_cyber_access_program_roundtrip_and_non_codex_rejection() -> TestResult {
    let home = TempHome::new("codex-cap")?;
    home.write_cache(
        "codex",
        &json!({
            "installed": true, "auth": { "status": "authenticated" },
            "models": [{
                "slug": "gpt-5.4", "name": "GPT-5.4", "isCustom": false,
                "capabilities": { "optionDescriptors": [{
                    "id": "cyberAccessProgram", "type": "select",
                    "options": [{ "id": "standard" }, { "id": "-bad" }]
                }] }
            }]
        }),
    )?;
    let settings = json!({});
    let mut ok = json!({"instanceId":"codex","model":"gpt-5.4","options":[{"id":"cyberAccessProgram","value":"standard"}]});
    sanitize_selection(home.path(), &settings, &mut ok, None, true, true)?;
    assert_eq!(
        ok["options"],
        json!([{"id":"cyberAccessProgram","value":"standard"}])
    );

    let mut bad = json!({"instanceId":"codex","model":"gpt-5.4","options":[{"id":"cyberAccessProgram","value":"-bad"}]});
    let err = sanitize_selection(home.path(), &settings, &mut bad, None, true, true)
        .err()
        .ok_or("expected invalid cyberAccessProgram rejection")?;
    assert!(
        err.contains("Valid options: cyberAccessProgram (standard)."),
        "{err}"
    );

    let mut uncat = json!({"instanceId":"codex","model":"custom/codex-unlisted","options":[{"id":"cyberAccessProgram","value":"program-v2.acme_lab"}]});
    sanitize_selection(home.path(), &settings, &mut uncat, None, true, true)?;
    assert_eq!(
        uncat["options"],
        json!([{"id":"cyberAccessProgram","value":"program-v2.acme_lab"}])
    );
    for invalid in [json!("-bad"), json!("a/b"), json!(true)] {
        let mut sel = json!({"instanceId":"codex","model":"custom/codex-unlisted","options":[{"id":"cyberAccessProgram","value":invalid}]});
        assert!(sanitize_selection(home.path(), &settings, &mut sel, None, true, true).is_err());
    }
    let mut grok = json!({"instanceId":"grok","model":"grok-4","options":[{"id":"cyberAccessProgram","value":"standard"}]});
    assert!(sanitize_selection(home.path(), &settings, &mut grok, None, true, true).is_err());
    sanitize_selection(home.path(), &settings, &mut grok, None, false, false)?;
    assert_eq!(grok["options"], json!([]));
    Ok(())
}
