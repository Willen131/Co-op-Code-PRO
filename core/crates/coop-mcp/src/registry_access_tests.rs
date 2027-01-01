//! Regression tests for registry.
    use super::*;

    #[test]
    fn project_thread_and_attachment_handlers_require_orchestration() {
        let mut request = McpSessionRequest::new("thread", "provider");
        request.capabilities = Some(BTreeSet::new());
        let scope = McpSessionRegistry::new("env", "http://localhost/mcp").issue(request).scope;
        for name in ["coop_project_list", "coop_thread_search", "coop_attachment_prepare_upload"] {
            assert!(scope.authorize_tool_call(name).is_err(), "{name}");
        }
    }

    #[test]
    fn client_scopes_and_identity_are_required_even_for_gateway_targets() {
        let mut scope = McpSessionRegistry::new("env", "http://localhost/mcp")
            .issue(McpSessionRequest::new("thread", "provider")).scope;
        scope.thread = None;
        assert!(scope.authorize_tool_call("coop_project_list").is_err());
        scope.client = Some(McpClientScope {
            subject: "client".into(), scopes: vec!["orchestration:read".into()],
            linked: false, link_expires_at: None, narrowed_runtime_mode: None,
            narrowed_interaction_mode: None, sender_thread: None,
        });
        assert!(scope.authorize_tool_call("coop_project_list").is_ok());
        assert!(scope.authorize_tool_call("mcp__coop-code__coop_attachment_discard").is_err());
    }
