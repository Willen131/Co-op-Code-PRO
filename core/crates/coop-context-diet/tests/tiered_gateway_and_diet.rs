use std::collections::{HashMap, HashSet};

use coop_context_diet::{
    COOP_TOOL_CALL_NAME, COOP_TOOL_HELP_NAME, CompactToolSpec, ContextDietError,
    ExpandCallerScope, ExpandRefInput, FORGE_ONLY_TOOLS, FoldToolOutputInput, LINKS_ONLY_TOOLS,
    MCP_CORE_TOOL_NAMES, MCP_GATEWAY_TOOL_NAMES, MCP_READONLY_LEAF_TOOL_NAMES,
    McpExtensionToolGroup, McpMountTier, McpTieredGateway, MountedMcpProfile, OutputDietStore,
    SUBAGENT_HIDDEN_TOOLS, StoreAndFoldInput, TOOL_SEARCH_NAME, ToolVisibilityScope,
    enhance_validation_error_text, find_closest_tool_names, fold_tool_output,
    format_unknown_tool_message, strip_ansi_and_progress,
};
use coop_primitives::ThreadId;
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn tiered_gateway_enforces_tiers_comount_and_recursive_denial() {
    assert_eq!(MCP_READONLY_LEAF_TOOL_NAMES.len(), 4);
    assert_eq!(MCP_CORE_TOOL_NAMES.len(), 12);
    assert!(MCP_CORE_TOOL_NAMES.contains(&"task_wait"));
    assert_eq!(MCP_GATEWAY_TOOL_NAMES.len(), 2);

    let readonly_scope = ToolVisibilityScope {
        read_only: true,
        has_thread_caller: true,
        mounted_profile: Some(MountedMcpProfile {
            tier: McpMountTier::FullEager,
            prewarmed_groups: vec![McpExtensionToolGroup::Browser],
        }),
        ..ToolVisibilityScope::default()
    };
    assert!(McpTieredGateway::is_tool_visible_for_profile("coop_expand_ref", &readonly_scope, None));
    assert!(!McpTieredGateway::is_tool_visible_for_profile("delegate_task", &readonly_scope, None));
    assert!(!McpTieredGateway::is_tool_visible_for_profile(COOP_TOOL_CALL_NAME, &readonly_scope, None));
    assert!(McpTieredGateway::check_gateway_target_access("preview_status", &readonly_scope, None).is_some());

    let mut caps = HashSet::new();
    caps.insert(String::from("preview"));
    let smart_scope = ToolVisibilityScope {
        capabilities: Some(caps),
        has_thread_caller: true,
        subagent: true,
        linked_environments: Some(false),
        forge: Some(false),
        mounted_profile: Some(MountedMcpProfile {
            tier: McpMountTier::SmartTiered,
            prewarmed_groups: vec![McpExtensionToolGroup::Preview],
        }),
        ..ToolVisibilityScope::default()
    };
    // Preview prewarm co-mounts browser tools too.
    assert!(McpTieredGateway::is_tool_visible_for_profile("html_preview", &smart_scope, None));
    assert!(McpTieredGateway::is_tool_visible_for_profile("preview_open", &smart_scope, None));
    assert!(McpTieredGateway::is_tool_visible_for_profile(COOP_TOOL_HELP_NAME, &smart_scope, None));
    assert!(!McpTieredGateway::is_tool_visible_for_profile(SUBAGENT_HIDDEN_TOOLS[0], &smart_scope, None));
    assert!(!McpTieredGateway::is_tool_visible_for_profile(LINKS_ONLY_TOOLS[0], &smart_scope, None));
    assert!(!McpTieredGateway::is_tool_visible_for_profile(FORGE_ONLY_TOOLS[0], &smart_scope, None));

    // Recursive gateway calls denied.
    for target in [COOP_TOOL_HELP_NAME, COOP_TOOL_CALL_NAME, TOOL_SEARCH_NAME] {
        let denial = McpTieredGateway::check_gateway_target_access(target, &smart_scope, None);
        assert!(denial.is_some_and(|d| d.code == "invalid_request"));
    }

    // FullEager hides gateway tools and mounts permitted extension tools directly.
    let eager_scope = ToolVisibilityScope {
        has_thread_caller: true,
        mounted_profile: Some(MountedMcpProfile {
            tier: McpMountTier::FullEager,
            prewarmed_groups: vec![],
        }),
        ..ToolVisibilityScope::default()
    };
    assert!(!McpTieredGateway::is_tool_visible_for_profile(COOP_TOOL_CALL_NAME, &eager_scope, None));
    assert!(McpTieredGateway::is_tool_visible_for_profile("html_render", &eager_scope, None));
}

#[test]
fn compact_signature_caps_and_fuzzy_self_healing() {
    let many_enums: Vec<serde_json::Value> = (0..15).map(|i| json!(format!("v{i}"))).collect();
    let deep_schema = json!({
        "type": "object",
        "required": ["mode"],
        "properties": {
            "mode": { "enum": many_enums },
            "nested": {
                "type": "object",
                "properties": {
                    "l2": {
                        "type": "object",
                        "properties": {
                            "l3": {
                                "type": "object",
                                "properties": {
                                    "l4": { "type": "object", "properties": { "l5": { "type": "string" } } }
                                }
                            }
                        }
                    }
                }
            }
        }
    });
    let tool = CompactToolSpec {
        name: String::from("preview_navigate"),
        description: Some("Navigate the active preview browser tab to a target URL. ".repeat(4)),
        input_schema: Some(deep_schema),
        enabled_when: None,
    };
    let sig = McpTieredGateway::format_compact_tool_signature(&tool);
    assert!(sig.starts_with("preview_navigate(args: {"));
    assert!(sig.contains("..."));
    assert!(sig.contains("l4?: { l5?: unknown }"));

    let catalog = vec![
        tool.clone(),
        CompactToolSpec {
            name: String::from("preview_open"),
            description: Some(String::from("Open preview tab")),
            input_schema: None,
            enabled_when: None,
        },
    ];
    let matches = find_closest_tool_names("mcp_coop-code_preview_navigat", &catalog, 3);
    assert_eq!(matches.first().map(String::as_str), Some("preview_navigate"));
    let unknown_msg = format_unknown_tool_message("preview_navigat", &catalog);
    assert!(unknown_msg.contains("Did you mean:"));
    assert!(unknown_msg.contains("preview_navigate("));
    let enhanced = enhance_validation_error_text("Missing key: mode", false, &tool);
    assert!(enhanced.contains("Expected signature:\npreview_navigate("));
}

#[test]
fn output_diet_strips_ansi_dedups_and_cascades_format_folders() {
    let noisy = "\x1b[31merror\x1b[0m\nDownloading 50% [====]\rDownloading 100% [====]\nhello\nhello\nhello\nhello\n";
    let cleaned = strip_ansi_and_progress(noisy);
    assert!(!cleaned.contains("\x1b["));
    assert!(!cleaned.contains("Downloading 100%"));

    let res = fold_tool_output(&FoldToolOutputInput {
        text: noisy,
        exit_code: Some(1),
        ..FoldToolOutputInput::default()
    });
    assert!(res.text.contains("... (repeated 4 times)"));
    assert!(res.summary_signals.iter().any(|s| s == "exit=1"));

    // JSON cascade
    let items: Vec<serde_json::Value> = (0..120)
        .map(|i| json!({ "id": i, "payload": "x".repeat(30) }))
        .collect();
    let json_text = serde_json::to_string_pretty(&items).unwrap_or_default();
    let json_folded = fold_tool_output(&FoldToolOutputInput {
        text: &json_text,
        ref_id: Some("ref_a1b2c3d4"),
        ..FoldToolOutputInput::default()
    });
    assert!(json_folded.folded);
    assert!(json_folded.text.contains("json_array(120)"));
    assert!(json_folded.text.contains("#ref_a1b2c3d4"));

    // Git diff cascade
    let mut diff_lines = vec![
        String::from("diff --git a/src/a.rs b/src/a.rs"),
        String::from("--- a/src/a.rs"),
        String::from("+++ b/src/a.rs"),
        String::from("@@ -1,100 +1,100 @@"),
    ];
    for i in 0..150 {
        diff_lines.push(format!("+let line_{i} = \"{}\";", "v".repeat(30)));
    }
    let diff_text = diff_lines.join("\n");
    let diff_folded = fold_tool_output(&FoldToolOutputInput {
        text: &diff_text,
        ref_id: Some("ref_00112233"),
        ..FoldToolOutputInput::default()
    });
    assert!(diff_folded.folded);
    assert!(diff_folded.text.contains("[Folded "));

    // HTML cascade
    let html_body = (0..120)
        .map(|i| format!("<p>paragraph {i} {}</p>", "z".repeat(25)))
        .collect::<Vec<_>>()
        .join("\n");
    let html_text = format!("<html><head><script>evil()</script></head><body>{html_body}</body></html>");
    let html_folded = fold_tool_output(&FoldToolOutputInput {
        text: &html_text,
        ..FoldToolOutputInput::default()
    });
    assert!(html_folded.folded);
    assert!(!html_folded.text.contains("evil()"));
}

#[test]
fn output_diet_store_clamps_over_budget_and_enforces_lineage_and_grep() -> TestResult {
    // Small 4 KiB per-thread cap to test the >4 MiB dangling-#ref_ fix deterministically!
    let store = OutputDietStore::new(2, 4_096);
    let root_id = ThreadId::new("thread_root")?;
    let child_id = ThreadId::new("thread_child")?;
    let unrelated_id = ThreadId::new("thread_other")?;

    let mut huge = String::from("HEAD_SENTINEL_LINE\n");
    for i in 0..300 {
        huge.push_str(&format!("middle line {i}: {}\n", "a".repeat(30)));
    }
    huge.push_str("TAIL_SENTINEL_LINE\n");
    assert!(huge.len() > 4_096);

    let stored = store.store_and_fold(&StoreAndFoldInput {
        thread_id: child_id.clone(),
        text: &huge,
        tool_name: Some("coop_smart_exec"),
        command: Some("cargo test"),
        exit_code: Some(0),
        workspace_root: None,
        threshold_chars: Some(500),
    });
    assert!(stored.clamped);
    let Some(ref_id) = stored.ref_id.as_deref() else {
        return Err("expected ref_id to be allocated for folded output".into());
    };
    assert!(stored.result.text.contains(&format!("#{ref_id}")));

    let mut parents = HashMap::new();
    parents.insert(child_id.clone(), root_id.clone());

    // Parent can read child ref immediately — never dangles even when clamped!
    let expanded = store.expand_ref(
        &ExpandRefInput {
            ref_id: &format!("#{ref_id}"),
            caller: ExpandCallerScope::Thread(root_id.clone()),
            start_line: None,
            end_line: None,
            grep: Some("SENTINEL"),
            max_chars: Some(4_000),
        },
        |tid| parents.get(tid).cloned(),
    )?;
    assert!(expanded.clamped);
    assert!(expanded.text.contains("HEAD_SENTINEL_LINE"));
    assert!(expanded.text.contains("TAIL_SENTINEL_LINE"));

    // Invalid regex falls back to case-insensitive substring grep.
    let sub_grep = store.expand_ref(
        &ExpandRefInput {
            ref_id,
            caller: ExpandCallerScope::ExternalClient,
            start_line: None,
            end_line: None,
            grep: Some("[unclosed"),
            max_chars: Some(1_000),
        },
        |_| None,
    )?;
    assert_eq!(sub_grep.owner_thread_id, child_id);

    // Unrelated thread is denied even with cyclic lineage map.
    let mut cyclic = HashMap::new();
    cyclic.insert(child_id.clone(), child_id.clone());
    let denied = store.expand_ref(
        &ExpandRefInput {
            ref_id,
            caller: ExpandCallerScope::Thread(unrelated_id),
            start_line: Some(1),
            end_line: Some(5),
            grep: None,
            max_chars: None,
        },
        |tid| cyclic.get(tid).cloned(),
    );
    assert!(matches!(denied, Err(ContextDietError::AccessDenied { .. })));

    // Thread LRU eviction removes ref_index cleanly.
    let t2 = ThreadId::new("thread_2")?;
    let t3 = ThreadId::new("thread_3")?;
    let pad = "line\n".repeat(400);
    let _ = store.store_and_fold(&StoreAndFoldInput {
        thread_id: t2,
        text: &pad,
        tool_name: None,
        command: None,
        exit_code: None,
        workspace_root: None,
        threshold_chars: Some(100),
    });
    let _ = store.store_and_fold(&StoreAndFoldInput {
        thread_id: t3,
        text: &pad,
        tool_name: None,
        command: None,
        exit_code: None,
        workspace_root: None,
        threshold_chars: Some(100),
    });
    let evicted = store.expand_ref(
        &ExpandRefInput {
            ref_id,
            caller: ExpandCallerScope::ExternalClient,
            start_line: None,
            end_line: None,
            grep: None,
            max_chars: None,
        },
        |_| None,
    );
    assert!(matches!(evicted, Err(ContextDietError::UnresolvedRef { .. })));
    Ok(())
}

#[test]
fn single_line_byte_pages_preserve_utf8_and_recheck_ownership() -> TestResult {
    let store = OutputDietStore::default();
    let thread = ThreadId::new("t")?;
    let owner = ExpandCallerScope::Thread(thread.clone());
    for text in [format!("<div>{}</div>", "中".repeat(4000)),
                 "😀abc".repeat(3000), json!({"k":"x".repeat(30000)}).to_string()] {
        let folded = store.store_and_fold(&StoreAndFoldInput {
            thread_id: thread.clone(), text: &text, tool_name: None, command: None,
            exit_code: None, workspace_root: None, threshold_chars: None,
        });
        assert!(folded.result.text.len() <= 8192 && folded.result.text.len() < text.len());
        let id = folded.ref_id.ok_or("missing ref")?;
        let line = store.expand_ref(&ExpandRefInput {
            ref_id: &id, caller: owner.clone(), start_line: None, end_line: None,
            grep: None, max_chars: Some(256),
        }, |_| None)?;
        assert!(line.truncated && line.text.chars().count() <= 256);
        let mut restored = String::new();
        loop {
            let page = store.expand_bytes(&id, &owner, restored.len(), 257, |_| None)?;
            assert_eq!(page.total_bytes, text.len());
            assert!(page.text.len() <= 257 && !page.text.is_empty());
            restored.push_str(&page.text);
            if !page.has_more {
                assert!(page.next_byte_offset.is_none());
                break;
            }
            assert_eq!(page.next_byte_offset, Some(restored.len()));
        }
        assert_eq!(restored, text);
        if text.starts_with('😀') {
            assert!(store.expand_bytes(&id, &owner, 1, 256, |_| None).is_err());
            assert!(store.expand_bytes(&id, &owner, 0, 3, |_| None).is_err());
        }
        let other = ExpandCallerScope::Thread(ThreadId::new("other")?);
        assert!(store.expand_bytes(&id, &other, 0, 256, |_| None).is_err());
    }
    Ok(())
}
