use super::{TempHome, TestResult};
use coop_server_gateway::provider_hydration::build_providers_snapshot_for_home;
use coop_server_gateway::provider_option_sanitizer::{
    sanitize_selection, sanitize_selection_with_providers,
};
use serde_json::{Value, json};

struct DriverCase {
    driver: &'static str,
    model: &'static str,
    descriptors: Value,
    valid: Value,
    probe_id: &'static str,
    dup_first: &'static str,
    dup_second: &'static str,
    invalid_explicit: &'static str,
    accepts_options: bool,
}

fn eleven_driver_cases() -> [DriverCase; 11] {
    [
        DriverCase {
            driver: "codex",
            model: "gpt-5.4",
            descriptors: json!([
                { "id": "reasoningEffort", "type": "select", "options": [{ "id": "low" }, { "id": "high" }] },
                { "id": "serviceTier", "type": "select", "options": [{ "id": "default" }, { "id": "priority" }] },
                { "id": "cyberAccessProgram", "type": "select", "options": [{ "id": "standard" }, { "id": "program-v2.acme_lab" }] }
            ]),
            valid: json!([
                { "id": "reasoningEffort", "value": "high" },
                { "id": "serviceTier", "value": "priority" },
                { "id": "cyberAccessProgram", "value": "standard" }
            ]),
            probe_id: "reasoningEffort",
            dup_first: "low",
            dup_second: "high",
            invalid_explicit: "off",
            accepts_options: true,
        },
        DriverCase {
            driver: "claudeAgent",
            model: "claude-sonnet-4-6",
            descriptors: json!([
                { "id": "effort", "type": "select", "options": [{ "id": "low" }, { "id": "high" }] },
                { "id": "thinking", "type": "boolean" }
            ]),
            valid: json!([
                { "id": "effort", "value": "high" },
                { "id": "thinking", "value": true }
            ]),
            probe_id: "effort",
            dup_first: "low",
            dup_second: "high",
            invalid_explicit: "minimal",
            accepts_options: true,
        },
        DriverCase {
            driver: "cursor",
            model: "composer-2",
            descriptors: json!([]),
            valid: json!([]),
            probe_id: "effort",
            dup_first: "low",
            dup_second: "high",
            invalid_explicit: "low",
            accepts_options: false,
        },
        DriverCase {
            driver: "grok",
            model: "grok-4",
            descriptors: json!([
                { "id": "reasoningEffort", "type": "select", "options": [{ "id": "low" }, { "id": "xhigh" }] }
            ]),
            valid: json!([{ "id": "reasoningEffort", "value": "xhigh" }]),
            probe_id: "reasoningEffort",
            dup_first: "low",
            dup_second: "xhigh",
            invalid_explicit: "max",
            accepts_options: true,
        },
        DriverCase {
            driver: "fx",
            model: "fx-pro",
            descriptors: json!([{ "id": "effort", "type": "select", "options": [{"id":"low"},{"id":"high"}] }]),
            valid: json!([{ "id": "effort", "value": "high" }]),
            probe_id: "effort",
            dup_first: "low",
            dup_second: "high",
            invalid_explicit: "-flag",
            accepts_options: true,
        },
        DriverCase {
            driver: "opencode",
            model: "opencode/claude-sonnet-4-6",
            descriptors: json!([
                { "id": "variant", "type": "select", "options": [{ "id": "low" }, { "id": "high" }] }
            ]),
            valid: json!([{ "id": "variant", "value": "high" }]),
            probe_id: "variant",
            dup_first: "low",
            dup_second: "high",
            invalid_explicit: "-flag",
            accepts_options: true,
        },
        DriverCase {
            driver: "antigravity",
            model: "gemini-2.5-pro",
            descriptors: json!([
                { "id": "effort", "type": "select", "options": [{"id":"high"}] },
                { "id": "thought_level", "type": "select", "options": [{"id":"light"},{"id":"deep"}] }
            ]),
            valid: json!([
                { "id": "effort", "value": "high" },
                { "id": "thought_level", "value": "deep" }
            ]),
            probe_id: "thought_level",
            dup_first: "light",
            dup_second: "deep",
            invalid_explicit: "-flag",
            accepts_options: true,
        },
        DriverCase {
            driver: "kiro",
            model: "claude-sonnet-4.5",
            descriptors: json!([
                { "id": "effort", "type": "select", "options": [{"id":"high"}] },
                { "id": "agent", "type": "select", "options": [{"id":"reviewer"},{"id":"coder"}] }
            ]),
            valid: json!([
                { "id": "effort", "value": "high" },
                { "id": "agent", "value": "reviewer" }
            ]),
            probe_id: "agent",
            dup_first: "reviewer",
            dup_second: "coder",
            invalid_explicit: "-flag",
            accepts_options: true,
        },
        DriverCase {
            driver: "pi",
            model: "pi-coder",
            descriptors: json!([
                { "id": "thinking", "type": "select", "options": [{ "id": "off" }, { "id": "high" }] }
            ]),
            valid: json!([{ "id": "thinking", "value": "high" }]),
            probe_id: "thinking",
            dup_first: "off",
            dup_second: "high",
            invalid_explicit: "max",
            accepts_options: true,
        },
        DriverCase {
            driver: "muse",
            model: "muse-1",
            descriptors: json!([]),
            valid: json!([]),
            probe_id: "effort",
            dup_first: "low",
            dup_second: "high",
            invalid_explicit: "low",
            accepts_options: false,
        },
        DriverCase {
            driver: "acpRegistry",
            model: "acp-agent-1",
            descriptors: json!([]),
            valid: json!([]),
            probe_id: "effort",
            dup_first: "low",
            dup_second: "high",
            invalid_explicit: "low",
            accepts_options: false,
        },
    ]
}

#[test]
fn all_eleven_drivers_full_chain_validation_duplicates_and_control_chars() -> TestResult {
    let home = TempHome::new("all-11-drivers")?;
    let settings = json!({});
    let cases = eleven_driver_cases();

    for case in &cases {
        home.write_cache(
            case.driver,
            &json!({
                "installed": true,
                "auth": { "status": "authenticated" },
                "models": [{
                    "slug": case.model,
                    "name": case.model,
                    "isCustom": false,
                    "capabilities": { "optionDescriptors": case.descriptors }
                }]
            }),
        )?;
    }

    let providers = build_providers_snapshot_for_home(home.path(), &settings);
    let hydrated: Vec<&str> = providers
        .iter()
        .filter_map(|p| p.get("driver").and_then(Value::as_str))
        .collect();
    assert_eq!(hydrated.len(), 11);
    for case in &cases {
        assert!(
            hydrated.contains(&case.driver),
            "missing hydrated driver {}",
            case.driver
        );
    }

    for case in &cases {
        let mut valid_sel = json!({
            "instanceId": case.driver,
            "model": case.model,
            "options": case.valid
        });
        sanitize_selection(home.path(), &settings, &mut valid_sel, None, true, true)?;
        assert_eq!(valid_sel["options"], case.valid, "driver {}", case.driver);
        if case.accepts_options {
            let free = [json!({"instanceId":case.driver,"models":[{
                "slug":case.model,"capabilities":{"optionDescriptors":[
                    {"type":"select","id":case.probe_id,"options":[]}
                ]}
            }]})];
            let mut selection = json!({"instanceId":case.driver,"model":case.model,
                "options":[{"id":case.probe_id,"value":case.dup_first}]});
            let expected = selection["options"].clone();
            for explicit in [true, false] {
                sanitize_selection_with_providers(
                    &settings,
                    &free,
                    &mut selection,
                    None,
                    explicit, explicit,
                )?;
                assert_eq!(selection["options"], expected);
            }
        }

        let mut dup_sel = json!({
            "instanceId": case.driver,
            "model": case.model,
            "options": [
                { "id": case.probe_id, "value": case.dup_first },
                { "id": case.probe_id, "value": case.dup_second }
            ]
        });
        let dup_err =
            sanitize_selection_with_providers(&settings, &providers, &mut dup_sel, None, true, true)
                .err()
                .ok_or_else(|| format!("expected duplicate error for {}", case.driver))?;
        assert!(
            dup_err.contains("Duplicate option"),
            "{}: {dup_err}",
            case.driver
        );

        sanitize_selection_with_providers(&settings, &providers, &mut dup_sel, None, false, false)?;
        let expected_dedup = if case.accepts_options {
            json!([{ "id": case.probe_id, "value": case.dup_first }])
        } else {
            json!([])
        };
        assert_eq!(dup_sel["options"], expected_dedup, "driver {}", case.driver);

        for ctrl in ["low\nbad", "low\0bad", "low\u{0085}bad"] {
            let mut ctrl_sel = json!({
                "instanceId": case.driver,
                "model": case.model,
                "options": [{ "id": case.probe_id, "value": ctrl }]
            });
            assert!(
                sanitize_selection_with_providers(
                    &settings,
                    &providers,
                    &mut ctrl_sel,
                    None,
                    true, true,
                )
                .is_err(),
                "expected control-char rejection for {}",
                case.driver
            );
            sanitize_selection_with_providers(&settings, &providers, &mut ctrl_sel, None, false, false)?;
            assert_eq!(ctrl_sel["options"], json!([]), "driver {}", case.driver);
        }

        let mut bad_sel = json!({
            "instanceId": case.driver,
            "model": case.model,
            "options": [{ "id": case.probe_id, "value": case.invalid_explicit }]
        });
        assert!(
            sanitize_selection_with_providers(&settings, &providers, &mut bad_sel, None, true, true)
                .is_err(),
            "expected invalid value rejection for {}",
            case.driver
        );
        sanitize_selection_with_providers(&settings, &providers, &mut bad_sel, None, false, false)?;
        assert_eq!(bad_sel["options"], json!([]), "driver {}", case.driver);
    }
    Ok(())
}
