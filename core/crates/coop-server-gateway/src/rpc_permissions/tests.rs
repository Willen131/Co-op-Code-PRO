use super::*;
use serde_json::json;

fn session(scope: &str, mobile: bool) -> AuthenticatedSession {
    AuthenticatedSession {
        session_id: "test".into(),
        subject: "test".into(),
        scopes: vec![scope.into()],
        method: "test".into(),
        jkt: None,
        is_mobile_access: mobile,
        is_mcp_client: false,
        expires_at: i64::MAX,
        renewable: false,
    }
}

#[test]
fn every_method_has_an_explicit_policy_and_unknown_methods_fail_closed() {
    for &method in coop_contracts::generated::ws_methods::ALL_WS_METHODS {
        if method == "server.updateSettings" {
            assert_eq!(static_required_scope(method), None);
        } else {
            assert!(static_required_scope(method).is_some(), "{method}");
        }
        assert!(
            authorize(method, &json!({}), &session("", false)).is_err(),
            "{method}"
        );
    }
    for method in ["orchestration.futureWrite", "future.operation", ""] {
        assert!(matches!(
            authorize(method, &json!({}), &session("*", false)),
            Err(GatewayError::UnknownMethod { .. })
        ));
    }
}

#[test]
fn project_overrides_require_both_grants_when_providers_can_change() {
    let settings = session("settings:write", false);
    let providers = session("providers:manage", false);
    let mut both = settings.clone();
    both.scopes.push("providers:manage".into());
    let check = |entry: Value, actor: &AuthenticatedSession| {
        authorize(
            "server.updateSettings",
            &json!({"patch":{"projectSettingsOverrides":{
                "a":{"defaultAutoPull":true}, "b":entry
            }}}),
            actor,
        )
    };
    assert!(check(json!({"defaultModelSelection":null}), &settings).is_ok());
    for entry in [
        Value::Null,
        json!({"providerInstances":{}}),
        json!({"providerInstances":{"custom":{"enabled":false}}}),
    ] {
        assert!(check(entry.clone(), &settings).is_err());
        assert!(check(entry.clone(), &providers).is_err());
        assert!(check(entry, &both).is_ok());
    }
    assert!(check(json!(false), &both).is_err());
}

#[test]
fn server_read_permissions_and_mobile_overrides() {
    for (method, scope) in [
        ("server.getUsageSummary", "diagnostics:read"),
        ("server.usageMonitor", "diagnostics:read"),
        ("server.refreshUsageRates", "diagnostics:read"),
        ("review.getBranchCommits", "filesystem:read"),
        ("review.getDiffPreview", "filesystem:read"),
        ("review.getDiffFileContents", "filesystem:read"),
        (
            "scheduledTasks.listWebhookDeliveries",
            "orchestration:operate",
        ),
        ("scheduledTasks.getWebhookDelivery", "orchestration:operate"),
    ] {
        assert_eq!(static_required_scope(method), Some(scope));
        assert!(authorize(method, &json!({}), &session("orchestration:read", false)).is_err());
        assert!(authorize(method, &json!({}), &session(scope, false)).is_ok());
    }
    let mobile = session("orchestration:operate", true);
    assert!(authorize("server.refreshUsageMonitor", &json!({}), &mobile).is_ok());
    assert!(authorize("filesystem.browse", &json!({}), &mobile).is_err());
    assert!(authorize("shell.openInEditor", &json!({}), &mobile).is_err());
    assert!(authorize("scheduledTasks.getWebhookDelivery", &json!({}), &mobile).is_err());
}

#[test]
fn mobile_skill_access_requires_read_and_rejects_workspace_selection() {
    let method = "provider.skills.list";
    let read = session("orchestration:read", true);
    let input = json!({"instanceId":"codex"});
    assert_eq!(paired_phone_rpc_scope(method), Some("orchestration:read"));
    assert!(crate::check_rpc_permission(method, &read).is_ok());
    assert!(authorize(method, &input, &read).is_ok());
    for scope in [
        "",
        "orchestration:operate",
        "filesystem:read",
        "providers:manage",
    ] {
        let actor = session(scope, true);
        assert!(crate::check_rpc_permission(method, &actor).is_err());
        assert!(authorize(method, &input, &actor).is_err());
    }
    let workspace = json!({"instanceId":"codex", "cwd":"/project"});
    assert!(matches!(
        authorize(method, &workspace, &session("*", true)),
        Err(GatewayError::Forbidden { .. })
    ));
    for method in [
        method,
        "provider.skills.detail",
        "provider.skills.readBundledFile",
    ] {
        assert!(authorize(method, &workspace, &session("orchestration:read", false)).is_ok());
        assert!(authorize(method, &workspace, &session("orchestration:operate", false)).is_err());
    }
}

#[test]
fn mobile_denials_precede_admin_and_paired_scope_grants() {
    let phone = session("*", true);
    for method in [
        "projects.readFile",
        "projects.writeFile",
        "projects.searchContents",
        "projects.searchEntries",
        "projects.listEntries",
        "projects.listIgnoredFiles",
        "projects.createNew",
        "projects.createFromThread",
        "projects.ensureScratch",
        "projects.mutate",
        "filesystem.browse",
        "filesystem.getMetadata",
        "provider.skills.detail",
        "provider.skills.readBundledFile",
    ] {
        assert!(
            matches!(
                crate::check_rpc_permission(method, &phone),
                Err(GatewayError::Forbidden { .. })
            ),
            "{method}"
        );
        assert!(
            matches!(
                authorize(method, &json!({}), &phone),
                Err(GatewayError::Forbidden { .. })
            ),
            "{method}"
        );
    }
}

#[test]
fn mobile_asset_urls_require_read_and_an_explicitly_shared_resource_kind() {
    let method = "assets.createUrl";
    let read = session("orchestration:read", true);
    assert!(crate::check_rpc_permission(method, &read).is_ok());
    for tag in [
        "attachment",
        "workspace-file",
        "media-file",
        "draft-workspace-file",
        "project-favicon",
        "tool-output-image",
    ] {
        let value = json!({"resource":{"_tag":tag}});
        assert!(authorize(method, &value, &read).is_ok(), "{tag}");
        assert!(authorize(method, &value, &session("filesystem:read", true)).is_err());
        assert_eq!(
            authorize(method, &value, &session("orchestration:read", false)).is_ok(),
            tag == "attachment",
            "{tag}"
        );
    }
    for resource in [
        json!({"_tag":"native-app-icon","app":{"_tag":"app-path","path":"C:/app.exe"}}),
        json!({"_tag":"native-app-icon"}),
        json!({"_tag":"new-asset-type"}),
        json!({"_tag":1}),
        Value::Null,
    ] {
        assert!(matches!(
            authorize(method, &json!({"resource":resource}), &session("*", true)),
            Err(GatewayError::Forbidden { .. })
        ));
    }
}

#[test]
fn signout_and_thread_bound_git_actions_require_extra_scopes() {
    let mut actor = session("orchestration:operate", false);
    let cmd = json!({"type":"delegated_task.request","text":"other","task":" /LOGOUT "});
    assert!(authorize("orchestration.dispatchCommand", &cmd, &actor).is_err());
    actor.scopes.push("providers:manage".into());
    assert!(authorize("orchestration.dispatchCommand", &cmd, &actor).is_ok());
    let git = session("source-control:write", false);
    assert!(
        authorize(
            "git.runStackedAction",
            &json!({"threadId":"t","action":"create_pr"}),
            &git
        )
        .is_err()
    );
    assert!(
        authorize(
            "git.preparePullRequestThread",
            &json!({"threadId":"t","mode":"worktree"}),
            &git
        )
        .is_err()
    );
}
