use super::validate_driver_options;
use crate::provider_execution::{
    ProviderExecution,
    programs::Program,
    tests::{TestResult, fixture},
};
use serde_json::json;

#[test]
fn custom_instance_reports_its_resolved_driver_and_model_dependent_levels() -> TestResult {
    let (_dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink, Default::default())?;
    let program = Program {
        driver: "antigravity",
        path: Default::default(),
        args: vec![],
        auth_method: None,
        environment: vec![],
    };
    service.refresh_programs([("custom".into(), program)].into());
    let options = json!([{"id":"reasoningEffort","value":"hidden-value"}]);
    let err = service
        .validate_delegation("custom", &options)
        .err()
        .ok_or("accepted foreign key")?;
    assert!(err.starts_with("unsupported antigravity option `reasoningEffort` at index 0."));
    let (_, hints) = err.split_once("Valid options: ").ok_or("missing hints")?;
    for term in [
        "thought_level",
        "effort",
        "model-dependent",
        "low, medium, high",
    ] {
        assert!(hints.contains(term), "{err}");
    }
    for term in ["reasoningEffort", "hidden-value", "serviceTier"] {
        assert!(!hints.contains(term), "{err}");
    }
    Ok(())
}

#[test]
fn invalid_values_show_only_public_choices_and_keep_the_failed_index() -> TestResult {
    let invalid = json!([
        {"id":"thinking","value":true},
        {"id":"effort","value":"ultrathink"}
    ]);
    let err = validate_driver_options("claudeAgent", &invalid)
        .err()
        .ok_or("accepted prompt value")?;
    assert!(err.starts_with("invalid claudeAgent option `effort` at index 1: expected one of"));
    assert!(err.contains("effort (low, medium, high, xhigh, max)"));
    assert!(err.contains("thinking (false, true)"));
    assert!(!err.contains("ultrathink"));
    assert!(!err.contains("reasoningEffort"));
    Ok(())
}

#[test]
fn rejected_names_cannot_break_out_of_diagnostic_quotes() -> TestResult {
    let name = "bad`\r\n\u{1b}key";
    let unknown = validate_driver_options(name, &json!([]));
    let unsupported = validate_driver_options("opencode", &json!([{"id":name, "value":"private"}]));
    for result in [unknown, unsupported] {
        let err = result.err().ok_or("accepted malformed name")?;
        assert_eq!(err.matches('`').count(), 2);
        assert!(!err.contains(char::is_control));
        assert!(!err.contains("private"));
    }
    Ok(())
}
