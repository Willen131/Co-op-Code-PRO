use super::*;

#[test]
fn skill_names_cannot_override_an_execution_kind_or_external_tool() {
    assert!(is_skill_reader(
        &json!({"kind":"other","toolName":"view_file"})
    ));
    assert!(!is_skill_reader(
        &json!({"kind":"read","toolName":"mcp__read_file"})
    ));
    assert!(!is_skill_reader(
        &json!({"kind":"execute","toolName":"Read"})
    ));
    assert!(is_skill_activation(
        &json!({"kind":"other","toolName":"ActivateSkill"})
    ));
    assert!(is_skill_activation(&json!({"title":"Load skill"})));
    for tool in [
        json!({"kind":"execute","toolName":"Skill"}),
        json!({"kind":"edit","title":"Activate skill"}),
        json!({"kind":"other","toolName":"mcp__remote__skill","title":"Skill"}),
        json!({"kind":"other","title":"Skill: run command"}),
    ] {
        assert!(!is_skill_activation(&tool));
    }
    assert_eq!(
        evaluate_permission_policy(true, RuntimeMode::Auto, Some("skill"), false),
        AcpPermissionDisposition::Deny
    );
}

#[test]
fn rejects_only_unambiguous_one_time_options() {
    let reject = json!({"kind":"reject_once","optionId":"r"});
    let always = json!({"kind":"reject_always","optionId":"never"});
    let offered = [reject.clone(), always.clone()];
    let cancelled = json!({"outcome":{"outcome":"cancelled"}});
    assert_eq!(
        build_permission_response(Some("r"), &offered),
        json!({"outcome":{"outcome":"selected","optionId":"r"}})
    );
    assert_eq!(
        build_permission_response(Some("never"), &offered),
        cancelled
    );
    assert_eq!(build_permission_response(None, &offered), cancelled);
    for other in [
        json!({"kind":"reject_once","optionId":"second"}),
        json!({"kind":"allow_once","optionId":"r"}),
        json!({"kind":"reject_always","optionId":"r"}),
        json!({"kind":"allow_once"}),
        json!({"kind":"allow_once","optionId":22}),
        json!({"kind":42,"optionId":"other"}),
    ] {
        assert_eq!(
            build_permission_response(Some("r"), &[reject.clone(), other]),
            cancelled
        );
    }
    for id in [
        String::new(),
        "  ".to_owned(),
        "a\nb".to_owned(),
        "r".repeat(1025),
    ] {
        let options = [json!({"kind":"reject_once","optionId":id})];
        assert_eq!(build_permission_response(Some(&id), &options), cancelled);
    }
}
