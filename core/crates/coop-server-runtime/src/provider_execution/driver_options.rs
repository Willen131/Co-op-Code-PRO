pub(super) use coop_primitives::model_id::diagnostic_id;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MAX_OPTION_BYTES: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    Choices(&'static [&'static str]),
    Boolean,
    Argument,
    Identifier,
}

use Rule::{Argument, Boolean, Choices, Identifier};

const OPTIONS: &[(&str, &str, Rule)] = &[
    ("codex", "reasoningEffort", Choices(&[
        "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent",
    ])),
    ("grok", "reasoningEffort", Choices(&["none", "minimal", "low", "medium", "high", "xhigh"])),
    ("codex", "serviceTier", Choices(&["default", "priority", "fast", "flex", "auto", "standard"])),
    ("codex", "cyberAccessProgram", Identifier),
    ("claudeAgent", "effort", Choices(&["low", "medium", "high", "xhigh", "max"])),
    ("claudeAgent", "thinking", Boolean),
    ("claudeAgent", "alwaysThinkingEnabled", Boolean),
    ("claudeAgent", "fastMode", Boolean),
    ("claudeAgent", "ultracode", Boolean),
    ("cursor", "reasoning", Argument),
    ("cursor", "fastMode", Boolean),
    ("cursor", "thinking", Boolean),
    ("pi", "thinking", Choices(&["off", "minimal", "low", "medium", "high", "xhigh"])),
    ("opencode", "variant", Argument),
    ("opencode", "agent", Argument),
    ("muse", "reasoningEffort", Argument),
    ("acpRegistry", "thought_level", Argument),
    ("kiro", "effort", Argument),
    ("kiro", "agent", Argument),
    ("fx", "effort", Argument),
    ("antigravity", "effort", Argument),
    ("antigravity", "thought_level", Argument),
];

impl Rule {
    fn accepts(self, value: &Value) -> bool {
        match self {
            Choices(values) => value.as_str().is_some_and(|s| values.contains(&s)),
            Boolean => value.is_boolean(),
            Argument => value.as_str().is_some_and(|s| {
                s.len() <= MAX_OPTION_BYTES
                    && !s.trim().is_empty()
                    && !s.trim_start().starts_with('-')
                    && !s.contains(char::is_control)
            }),
            Identifier => value.as_str().is_some_and(|s| {
                s.len() <= MAX_OPTION_BYTES
                    && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                    && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
            }),
        }
    }

    fn requirement(self) -> String {
        match self {
            Choices(values) => format!("expected one of {}", values.join(", ")),
            Boolean => "expected a boolean".into(),
            Argument => format!("expected a nonblank argument up to {MAX_OPTION_BYTES} bytes without control characters or a leading dash"),
            Identifier => format!("expected an ASCII identifier up to {MAX_OPTION_BYTES} bytes starting with a letter or digit and containing only letters, digits, '.', '_' or '-'"),
        }
    }

    fn schema(self) -> Value {
        match self {
            Choices(values) => json!({"enum":values}),
            Boolean => json!({"type":"boolean"}),
            Argument => json!({"type":"string","minLength":1,"maxLength":MAX_OPTION_BYTES}),
            Identifier => json!({"type":"string","minLength":1,"maxLength":MAX_OPTION_BYTES,
                "pattern":"^[a-zA-Z0-9][a-zA-Z0-9._-]*$"}),
        }
    }
}

/// MCP has a single options object across drivers. Validate against the resolved driver again at admission.
pub fn driver_options_schema() -> Value {
    let mut groups = BTreeMap::<&str, Vec<Rule>>::new();
    for &(_, id, rule) in OPTIONS {
        let rules = groups.entry(id).or_default();
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    let mut properties = serde_json::Map::new();
    for (id, rules) in groups {
        let schema = match rules.as_slice() {
            [rule] => rule.schema(),
            _ => json!({"anyOf":rules.into_iter().map(Rule::schema).collect::<Vec<_>>()}),
        };
        properties.insert(id.into(), schema);
    }
    json!({"type":"object", "additionalProperties":false, "properties":properties})
}

pub fn driver_option_schema(driver: &str, id: &str) -> Option<Value> {
    option_rule(driver, id).map(Rule::schema)
}

fn option_rule(driver: &str, id: &str) -> Option<Rule> {
    OPTIONS.iter().find_map(|&(kind, key, rule)| (kind == driver && key == id).then_some(rule))
}

pub fn validate_driver_option(driver: &str, id: &str, value: &Value) -> bool {
    option_rule(driver, id).is_some_and(|rule| rule.accepts(value))
}

// Model-specific descriptors may narrow these choices. Never derive fallback
// suggestions from rejected values or prompt-injected model metadata.
fn driver_hints(driver: &str) -> String {
    OPTIONS.iter()
        .filter(|(kind, _, _)| *kind == driver)
        .map(|&(_, key, rule)| {
            let values = match rule {
                Choices(values) => values.join(", "),
                Boolean => "false, true".into(),
                Identifier => "ASCII identifier".into(),
                Argument if matches!(key, "effort" | "thought_level" | "reasoning" | "reasoningEffort") => {
                    "model-dependent, e.g. low, medium, high".into()
                }
                Argument => "string".into(),
            };
            format!("{key} ({values})")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn validate_driver_options(driver: &str, options: &Value) -> Result<(), String> {
    validated_options(driver, options).map(|_| ())
}

pub(super) fn validated_options<'a>(
    driver: &str,
    options: &'a Value,
) -> Result<BTreeMap<&'a str, &'a Value>, String> {
    if !OPTIONS.iter().any(|(kind, _, _)| *kind == driver) {
        return Err(format!("unknown provider driver `{}`", diagnostic_id(driver)));
    }
    let mut entries = BTreeMap::new();
    if options.is_null() {
        return Ok(entries);
    }
    let items = options
        .as_array()
        .ok_or("expected an array of driver options")?;
    for (index, item) in items.iter().enumerate() {
        let fields = item
            .as_object()
            .filter(|fields| fields.len() == 2)
            .ok_or_else(|| format!("expected a two-field object for driver option {index}"))?;
        let (Some(id), Some(value)) = (
            fields.get("id").and_then(Value::as_str),
            fields.get("value"),
        ) else {
            return Err(format!("expected id and value for driver option {index}"));
        };
        let rule = option_rule(driver, id).ok_or_else(|| {
            format!(
                "unsupported {driver} option `{}` at index {index}. Valid options: {}.",
                diagnostic_id(id), driver_hints(driver)
            )
        })?;
        if !rule.accepts(value) {
            return Err(format!(
                "invalid {driver} option `{id}` at index {index}: {}. Valid options: {}.",
                rule.requirement(), driver_hints(driver)
            ));
        }
        if entries.insert(id, value).is_some() {
            return Err(format!("duplicate {driver} option {id}"));
        }
    }
    Ok(entries)
}

#[cfg(test)]
mod diagnostic_tests;

#[cfg(test)]
mod tests {
    use super::{driver_option_schema, driver_options_schema};
    use crate::provider_execution::{
        ProviderExecution, claude, codex,
        programs::Program,
        tests::{TestResult, fixture},
        validate_driver_option, validate_driver_options,
    };
    use serde_json::{Value, json};

    #[test]
    fn every_registered_driver_has_an_explicit_option_policy() -> TestResult {
        let drivers = crate::built_in_provider_drivers();
        for driver in &drivers {
            let kind = driver.metadata().driver_kind;
            validate_driver_options(kind, &json!([]))?;
            for &(owner, id, rule) in super::OPTIONS {
                let value = match rule {
                    super::Boolean => json!(false),
                    super::Choices(values) => json!(values[0]),
                    super::Argument | super::Identifier => json!("standard"),
                };
                let options = json!([{"id":id,"value":value}]);
                assert_eq!(validate_driver_options(kind, &options).is_ok(),
                    validate_driver_option(kind, id, &value), "{kind}/{id}");
                if kind == owner {
                    validate_driver_options(kind, &options)?;
                }
            }
        }
        assert!(validate_driver_options("unknown", &Value::Null).is_err());
        Ok(())
    }

    #[test]
    fn cyber_access_program_requires_a_bounded_codex_identifier() {
        let id = "cyberAccessProgram";
        let schema = driver_options_schema();
        assert_eq!(schema["properties"][id]["type"], "string");
        assert_eq!(schema["properties"][id]["maxLength"], 128);
        for value in [json!("standard"), json!("program-v2.acme_lab"), json!("a".repeat(128))] {
            assert!(validate_driver_option("codex", id, &value));
            assert!(!validate_driver_option("grok", id, &value));
        }
        for value in [
            json!(""), json!(" "), json!("--flag"), json!("a\nb"), json!("a/b"),
            json!(" x"), json!("a".repeat(129)), json!(true), json!({"enabled":true}),
        ] {
            assert!(!validate_driver_option("codex", id, &value));
        }
        assert_eq!(driver_option_schema("codex", id).as_ref(), Some(&schema["properties"][id]));
        assert!(driver_option_schema("grok", id).is_none());
    }

    #[test]
    fn effort_and_thinking_levels_are_driver_specific() {
        for level in [
            "none",
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ] {
            let value = json!(level);
            assert!(codex::supported_options(
                &json!([{"id":"reasoningEffort","value":value}])
            ));
            assert_eq!(
                validate_driver_option("grok", "reasoningEffort", &value),
                !matches!(level, "max" | "ultra" | "persistent")
            );
            assert_eq!(
                validate_driver_option("claudeAgent", "effort", &value),
                matches!(level, "low" | "medium" | "high" | "xhigh" | "max")
            );
            assert_eq!(
                validate_driver_option("pi", "thinking", &value),
                matches!(level, "minimal" | "low" | "medium" | "high" | "xhigh")
            );
        }
        assert!(validate_driver_option("pi", "thinking", &json!("off")));
        assert!(!validate_driver_option(
            "codex",
            "reasoningEffort",
            &json!("off")
        ));
        for tier in ["priority", "fast", "flex", "default", "auto", "standard"] {
            assert!(validate_driver_option("codex", "serviceTier", &json!(tier)));
            assert!(!validate_driver_option("grok", "serviceTier", &json!(tier)));
        }
    }

    #[test]
    fn claude_preserves_boolean_values_and_rejects_strings() -> TestResult {
        for id in ["thinking", "alwaysThinkingEnabled", "fastMode", "ultracode"] {
            for enabled in [true, false] {
                let options = claude::options(&json!([
                    {"id":id,"value":enabled}, {"id":"effort","value":"max"}
                ]))?;
                assert_eq!(options.get(id), Some(&json!(enabled)));
                assert_eq!(options.get("effort"), Some(&json!("max")));
            }
            assert!(claude::options(&json!([{"id":id,"value":"true"}])).is_err());
            assert!(
                claude::options(&json!([
                    {"id":id,"value":false}, {"id":id,"value":true}
                ]))
                .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn free_form_values_are_bounded_in_bytes_and_safe_as_arguments() {
        for (driver, id) in [
            ("opencode", "variant"),
            ("opencode", "agent"),
            ("cursor", "reasoning"),
            ("muse", "reasoningEffort"),
            ("acpRegistry", "thought_level"),
            ("kiro", "effort"),
            ("kiro", "agent"),
            ("fx", "effort"),
            ("antigravity", "effort"),
            ("antigravity", "thought_level"),
        ] {
            let limit = "é".repeat(64);
            assert!(validate_driver_option(driver, id, &json!(limit)));
            assert!(!validate_driver_option(driver, id, &json!(limit + "a")));
            for invalid in ["", " ", "-flag", " -flag", "x\n", "x\u{85}y"] {
                assert!(!validate_driver_option(driver, id, &json!(invalid)));
            }
            assert!(!validate_driver_option(driver, id, &json!(true)));
        }
    }

    #[test]
    fn rejects_malformed_unknown_and_duplicate_entries() {
        for options in [
            json!({"effort":"high"}),
            json!([null]),
            json!([{"id":"effort"}]),
            json!([{"value":"high"}]),
            json!([{"id":42,"value":"high"}]),
            json!([{"id":"effort","value":"high","extra":true}]),
            json!([{"id":"effort","value":null}]),
            json!([{"id":"effort","value":"high"},{"id":"agent","value":"test"}]),
            json!([{"id":"effort","value":"low"},{"id":"effort","value":"high"}]),
        ] {
            assert!(validate_driver_options("fx", &options).is_err());
        }
        for driver in ["cursor", "muse", "acpRegistry"] {
            assert!(validate_driver_options(driver, &Value::Null).is_ok());
            assert!(validate_driver_options(driver, &json!([])).is_ok());
            assert!(
                validate_driver_options(driver, &json!([{"id":"effort","value":"low"}])).is_err()
            );
        }
    }

    #[test]
    fn delegation_checks_the_configured_driver_and_all_entries() -> TestResult {
        let (_dir, sink) = fixture()?;
        let service = ProviderExecution::new(sink, Default::default())?;
        assert!(!service.supports_delegation("claudeAgent", &Value::Null));
        assert!(!service.supports_delegation("custom", &Value::Null));
        for (driver, id) in [("kiro", "agent"), ("antigravity", "thought_level")] {
            let program = Program {
                driver,
                path: Default::default(),
                args: vec![],
                auth_method: None,
                environment: vec![],
            };
            service.refresh_programs([("custom".into(), program)].into());
            let options = json!([{"id":"effort","value":"high"},{"id":id,"value":"custom"}]);
            assert!(service.supports_delegation("custom", &options));
            assert!(!service.supports_delegation("codex", &options));
            let invalid = json!([{"id":"effort","value":"high"},{"id":id,"value":"-flag"}]);
            assert!(!service.supports_delegation("custom", &invalid));
        }
        Ok(())
    }
}
