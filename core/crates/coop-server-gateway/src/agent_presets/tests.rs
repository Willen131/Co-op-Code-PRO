use super::*;

fn configured() -> Value {
    json!({"agentPresets":[
        {"id":"sec-audit","name":"只读代码体检","readOnly":true,
         "skills":["audit"],"instructions":"private-text", "preloadToolGroups":["preview"]},
        {"id":"wine","name":"Review","readOnly":true},
        {"id":"wine2","name":"Review","readOnly":false},
        {"id":"ship-it","name":"Ship","preloadToolGroups":["browser","unknown"]},
        {"id":"ship_it","name":"Other"},
        {"id":"CODE","name":"Code one"},{"id":"code","name":"Code two"}
    ]})
}

#[test]
fn resolution_prioritizes_exact_ids_and_never_guesses() -> Result<(), String> {
    let settings = configured();
    for input in [
        "sec-audit",
        "SEC-AUDIT",
        "只读代码体检",
        "sec_audit",
        "SecAudit",
        "Sec Audit",
    ] {
        let preset = resolve_preset(&settings, input)?;
        assert_eq!(preset.id, "sec-audit");
        assert!(preset.read_only);
        let text = preset.prompt("Check");
        assert!(text.starts_with(READ_ONLY_SUBAGENT_BRIEFING_GUARD));
        assert!(text.ends_with("private-text\n\n[Skills: audit]\n\nCheck"));
        let mut cmd = json!({});
        preset.attach(&mut cmd);
        assert_eq!(cmd["presetId"], "sec-audit");
        assert_eq!(cmd["presetReadOnly"], true);
        assert!(cmd.get("presetPrewarmToolGroups").is_none());
    }
    assert_eq!(resolve_preset(&settings, "code")?.name, "Code two");
    for (query, a, b) in [
        ("Review", "wine", "wine2"),
        ("ShipIt", "ship-it", "ship_it"),
        ("Code", "CODE", "code"),
    ] {
        let error = resolve_preset(&settings, query)
            .err()
            .ok_or("collision accepted")?;
        assert!(
            error.contains("Ambiguous")
                && error.contains(a)
                && error.contains(b)
                && error.contains("readOnly="),
            "{error}"
        );
    }
    let mut cmd = json!({});
    resolve_preset(&settings, "ship-it")?.attach(&mut cmd);
    assert_eq!(cmd["presetPrewarmToolGroups"], json!(["browser"]));
    Ok(())
}

#[test]
fn typos_suggest_only_public_candidate_fields() -> Result<(), String> {
    let settings = configured();
    for input in ["只读体检", "sec-audt"] {
        let error = resolve_preset(&settings, input)
            .err()
            .ok_or("typo accepted")?;
        assert!(
            error.contains("sec-audit")
                && error.contains("只读代码体检")
                && error.contains("readOnly=true")
                && error.contains("orchestrator_capabilities"),
            "{error}"
        );
        assert!(!error.contains("private-text"));
        assert!(error.matches("readOnly=").count() <= 3);
    }
    for query in ["bad\ninput".to_string(), format!("`{}", "a".repeat(2048))] {
        let error = resolve_preset(&settings, &query)
            .err()
            .ok_or("invalid identifier accepted")?;
        assert!(!error.contains(['`', '\n']) && error.len() < 650);
    }
    Ok(())
}

#[test]
fn read_only_rejects_escalation_before_mutating_inputs() -> Result<(), String> {
    for mut input in [
        json!({"runtimeMode":"full-access"}),
        json!({"runtimeMode":"auto"}),
        json!({"runtimeMode":"auto-accept-edits"}),
        json!({"isolation":"worktree"}),
        json!({"workspaceStrategy":{"type":"worktree"}}),
        json!({"interactionMode":"default"}),
        json!({"approvalDelegation":"parent"}),
    ] {
        let before = input.clone();
        let error = enforce_read_only(&mut input, Some("sec-audit"))
            .err()
            .ok_or("escalation accepted")?;
        if input["runtimeMode"] == "full-access" {
            assert_eq!(
                error,
                format_readonly_full_access_rejection(Some("sec-audit"))
            );
        }
        assert_eq!(before, input);
    }
    let mut inherited = json!({"runtimeMode":"inherit","interactionMode":"inherit"});
    enforce_read_only(&mut inherited, None)?;
    assert_eq!(
        inherited,
        json!({"runtimeMode":"approval-required","interactionMode":"plan","isolation":"shared","approvalDelegation":"user"})
    );
    Ok(())
}
