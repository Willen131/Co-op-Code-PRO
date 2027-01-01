//! Exercise project registration and scoped inspection over HTTP
//! Isolated workspace and disallowed sibling directory
use super::*;

fn extract_project_id(sc: &Value) -> TestResult<String> {
    sc.get("projectId")
        .and_then(Value::as_str)
        .or_else(|| {
            sc.get("project")
                .and_then(|p| p.get("id"))
                .and_then(Value::as_str)
        })
        .or_else(|| sc.get("id").and_then(Value::as_str))
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("missing projectId in structuredContent: {sc}").into())
}

#[tokio::test]
async fn select_workspace_whitelist_and_read_workspace_modes() -> TestResult {
    let dir = TempDir::new("ws")?;
    let allowed_root = dir.0.join("allowed");
    let alpha = allowed_root.join("alpha");
    let outside = dir.0.join("outside");
    std::fs::create_dir_all(alpha.join("src").join("nested"))?;
    std::fs::create_dir_all(&outside)?;
    // A tempdir inside another repository must not inherit that repository's ignore rules.
    let init = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&alpha)
        .status()?;
    assert!(init.success());
    std::fs::write(
        alpha.join("README.md"),
        "L1_HEADER_ALPHA\nL2_needle_plain_token_here\nL3_pattern_42_match\nL4_middle_body\nL5_FOOTER_OMEGA\n",
    )?;
    std::fs::write(
        alpha.join("src").join("lib.rs"),
        "pub fn greet() -> &'static str {\n    \"hello_external_mcp\"\n}\n// needle_plain_token inside src\n// regex_item_789\n",
    )?;
    std::fs::write(
        alpha.join("src").join("nested").join("data.txt"),
        "nested_line_1\nnested_line_2\n",
    )?;
    std::fs::create_dir_all(alpha.join(".ssh"))?;
    std::fs::write(
        alpha.join(".ssh").join("hidden.txt"),
        "needle_plain_token hidden data",
    )?;
    let secret_file = outside.join("secret.txt");
    std::fs::write(&secret_file, "TOP_SECRET_OUTSIDE_WORKSPACE\n")?;

    let token = "t".repeat(40);
    let srv = spawn_external_mcp(
        &dir.0,
        ExternalMcpConfig {
            static_bearer_token: Some(token.clone()),
            allowed_roots: vec![allowed_root.clone()],
            default_runtime_mode: String::from("approval-required"),
            ..ExternalMcpConfig::default()
        },
        None,
    )
    .await?;
    let client = no_redirect_client()?;

    // 1. Whitelisted temp dir auto-registration by path + idempotency + select by projectId
    let sel_path = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        1,
        "coop_select_workspace",
        json!({ "path": alpha.to_string_lossy() }),
    )
    .await?;
    let sc_sel = structured_content(&sel_path, "select whitelisted path")?;
    let project_id = extract_project_id(sc_sel)?;
    let dispatch = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        16,
        "coop_dispatch_task",
        json!({"workspacePath":alpha,"title":" [Gemini] [Gemini] once","prompt":"Inspect",
            "modelSelection":{"instanceId":"antigravity","model":"gemini-4-neon",
                "options":{"thought_level":"high"}},"runtimeMode":"auto"}),
    )
    .await?;
    let started = structured_content(&dispatch, "dispatch by path")?;
    assert_eq!(started["projectId"], project_id);
    assert_eq!(started["runtimeMode"], "approval-required");
    let thread = srv
        .shell
        .thread_projection(started["threadId"].as_str().ok_or("thread")?)?;
    assert_eq!(thread["thread"]["title"], "[Gemini] once");
    assert_eq!(
        thread["thread"]["modelSelection"]["options"][0],
        json!({"id":"thought_level","value":"high"})
    );
    let scoped = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        17,
        "coop_read_workspace",
        json!({"threadId":started["threadId"],"mode":"read","path":"README.md","endLine":1}),
    )
    .await?;
    assert!(
        structured_content(&scoped, "thread read")?
            .to_string()
            .contains("L1_HEADER_ALPHA")
    );
    let created = srv.shell.launch_thread(&json!({
        "projectId":project_id, "title":"privileged", "runtimeMode":"full-access",
        "interactionMode":"default","workspaceStrategy":{"type":"root"}
    }))?;
    let thread_id = created["threadId"].as_str().ok_or("thread missing")?;
    for (name, arguments) in [
        (
            "coop_send_followup",
            json!({"threadId":thread_id,"prompt":"must be denied"}),
        ),
        ("coop_stop_thread", json!({"threadId":thread_id})),
    ] {
        let response = mcp_tool_call(&client, srv.addr, &token, &[], 14, name, arguments).await?;
        assert_tool_rejected(&response, name);
    }
    let empty_diff = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        15,
        "coop_thread_diff",
        json!({"threadId":thread_id}),
    )
    .await?;
    assert_eq!(structured_content(&empty_diff, "empty diff")?["diff"], "");

    let snap = srv.shell.shell_snapshot()?;
    let projects = snap["projects"]
        .as_array()
        .ok_or("missing projects in shell_snapshot")?;
    assert!(
        projects
            .iter()
            .any(|p| p["id"].as_str() == Some(project_id.as_str()))
    );

    let sel_again = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        2,
        "coop_select_workspace",
        json!({ "path": alpha.to_string_lossy() }),
    )
    .await?;
    assert_eq!(
        extract_project_id(structured_content(&sel_again, "select path idempotent")?)?,
        project_id
    );

    let sel_by_id = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        3,
        "coop_select_workspace",
        json!({ "projectId": project_id }),
    )
    .await?;
    assert_eq!(
        extract_project_id(structured_content(&sel_by_id, "select by projectId")?)?,
        project_id
    );

    // 2. Unauthorized, unknown projectId, and traversal paths rejected
    let sel_unknown = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        4,
        "coop_select_workspace",
        json!({ "projectId": "proj_missing_999" }),
    )
    .await?;
    assert_tool_rejected(&sel_unknown, "select unknown projectId");
    for bad_path in [
        String::from(r"\\server\share\repo"),
        format!("{}/NUL.txt", alpha.display()),
        outside.to_string_lossy().into_owned(),
        format!("{}/../outside", alpha.display()),
        String::from("../outside"),
    ] {
        let rej = mcp_tool_call(
            &client,
            srv.addr,
            &token,
            &[],
            5,
            "coop_select_workspace",
            json!({ "path": bad_path }),
        )
        .await?;
        assert_tool_rejected(&rej, &format!("select rejected path `{bad_path}`"));
    }
    let snap_after = srv.shell.shell_snapshot()?;
    assert_eq!(snap_after["projects"].as_array().map(Vec::len), Some(1));

    // 3. read_workspace mode=list (root and subdirectory)
    let list_root = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        6,
        "coop_read_workspace",
        json!({ "projectId": project_id, "mode": "list" }),
    )
    .await?;
    let list_root_txt = structured_content(&list_root, "read_workspace list root")?.to_string();
    assert!(list_root_txt.contains("README.md") && list_root_txt.contains("src"));
    assert!(!list_root_txt.contains("secret.txt"));

    let list_src = mcp_tool_call(
        &client,
        srv.addr,
        &token,
        &[],
        7,
        "coop_read_workspace",
        json!({ "projectId": project_id, "mode": "list", "path": "src" }),
    )
    .await?;
    let list_src_txt = structured_content(&list_src, "read_workspace list src")?.to_string();
    assert!(list_src_txt.contains("lib.rs") && list_src_txt.contains("nested"));

    // 4. read_workspace mode=search (plain query vs regex=true vs regex=false)
    let search_plain = mcp_tool_call(
        &client, srv.addr, &token, &[], 8, "coop_read_workspace",
        json!({ "projectId": project_id, "mode": "search", "query": "needle_plain_token", "regex": false }),
    ).await?;
    let plain_txt = structured_content(&search_plain, "read_workspace search plain")?.to_string();
    assert!(!plain_txt.contains("hidden.txt"));
    assert!(plain_txt.contains("README.md") && plain_txt.contains("lib.rs"));

    let search_re = mcp_tool_call(
        &client, srv.addr, &token, &[], 9, "coop_read_workspace",
        json!({ "projectId": project_id, "mode": "search", "query": "regex_item_[0-9]+", "regex": true }),
    ).await?;
    let re_txt = structured_content(&search_re, "read_workspace search regex")?.to_string();
    assert!(re_txt.contains("regex_item_789") && re_txt.contains("lib.rs"));

    let search_lit = mcp_tool_call(
        &client, srv.addr, &token, &[], 10, "coop_read_workspace",
        json!({ "projectId": project_id, "mode": "search", "query": "regex_item_[0-9]+", "regex": false }),
    ).await?;
    let lit_txt = structured_content(&search_lit, "read_workspace search literal")?.to_string();
    assert!(!lit_txt.contains("regex_item_789"));

    // 5. read_workspace mode=read with startLine & endLine
    let read_slice = mcp_tool_call(
        &client, srv.addr, &token, &[], 11, "coop_read_workspace",
        json!({ "projectId": project_id, "mode": "read", "path": "README.md", "startLine": 2, "endLine": 4 }),
    ).await?;
    let sc_read = structured_content(&read_slice, "read_workspace read slice")?;
    let slice_txt = sc_read
        .get("content")
        .or_else(|| sc_read.get("text"))
        .and_then(Value::as_str)
        .map_or_else(|| sc_read.to_string(), str::to_owned);
    assert!(
        slice_txt.contains("L2_needle_plain_token_here")
            && slice_txt.contains("L3_pattern_42_match")
            && slice_txt.contains("L4_middle_body")
    );
    assert!(!slice_txt.contains("L1_HEADER_ALPHA") && !slice_txt.contains("L5_FOOTER_OMEGA"));

    let read_src = mcp_tool_call(
        &client, srv.addr, &token, &[], 12, "coop_read_workspace",
        json!({ "projectId": project_id, "mode": "read", "path": "src/lib.rs", "startLine": 1, "endLine": 3 }),
    ).await?;
    let src_txt = structured_content(&read_src, "read_workspace read src")?.to_string();
    assert!(src_txt.contains("hello_external_mcp") && !src_txt.contains("regex_item_789"));

    // 6. read_workspace traversal and unknown projectId rejection
    for (label, args) in [
        (
            "protected child",
            json!({"projectId":project_id,"mode":"read","path":".ssh/hidden.txt"}),
        ),
        (
            "tilde",
            json!({"projectId":project_id,"mode":"read","path":"./~/hidden.txt"}),
        ),
        (
            "read traversal",
            json!({ "projectId": project_id, "mode": "read", "path": "../outside/secret.txt" }),
        ),
        (
            "read absolute outside",
            json!({ "projectId": project_id, "mode": "read", "path": secret_file.to_string_lossy() }),
        ),
        (
            "list traversal",
            json!({ "projectId": project_id, "mode": "list", "path": "../outside" }),
        ),
        (
            "search traversal",
            json!({ "projectId": project_id, "mode": "search", "path": "../outside", "query": "TOP_SECRET" }),
        ),
        (
            "unknown project",
            json!({ "projectId": "proj_unknown_404", "mode": "list" }),
        ),
    ] {
        let rej = mcp_tool_call(
            &client,
            srv.addr,
            &token,
            &[],
            13,
            "coop_read_workspace",
            args,
        )
        .await?;
        assert_tool_rejected(&rej, label);
    }
    Ok(())
}

#[tokio::test]
async fn dispatch_distinguishes_inherited_and_explicit_variants() -> TestResult {
    let dir=TempDir::new("dispatch-model")?;
    let root=dir.0.join("repo");
    std::fs::create_dir_all(&root)?;
    std::fs::create_dir_all(dir.0.join("caches"))?;
    std::fs::create_dir_all(dir.0.join("userdata"))?;
    std::fs::write(dir.0.join("userdata/settings.json"), json!({
        "providerInstances":{"opencode":{"driver":"opencode","enabled":true}}
    }).to_string())?;
    std::fs::write(dir.0.join("caches/opencode.json"),json!({
        "installed":true,"auth":{"status":"authenticated"},"models":[{
        "slug":"known","capabilities":{"optionDescriptors":[{
            "id":"variant","type":"select","options":[{"id":"high"}]
        }]}
    }]}).to_string())?;
    let token=random_hex(24);
    let srv=spawn_external_mcp(&dir.0, ExternalMcpConfig{
        static_bearer_token:Some(token.clone()),allowed_roots:vec![root.clone()],..Default::default()
    },None).await?;
    let model=json!({"instanceId":"opencode","model":"known","options":[{"id":"variant","value":"low"}]});
    srv.shell.mutate_project(&json!({"type":"project.create","projectId":"project",
        "workspaceRoot":root,"title":"Model tests","defaultModelSelection":model}))?;
    let client=no_redirect_client()?;
    let mut args=json!({"projectId":"project","title":"Check variant","prompt":"test"});
    for number in 1..=3 {
        if number==2 {args["modelSelection"]=model.clone();}
        if number==3 {args["modelSelection"]["model"]=json!("custom/free");}
        let response=mcp_tool_call(&client,srv.addr,&token,&[],number,"coop_dispatch_task",args.clone()).await?;
        if number==2 {
            assert_tool_rejected(&response,"explicit invalid variant");
            assert!(response.to_string().contains("high"),"{response}");
            continue;
        }
        let data=structured_content(&response,"dispatch")?;
        let row=srv.shell.thread_projection(data["threadId"].as_str().ok_or("no thread")?)?;
        let expected=if number==1 {json!([])}else{model["options"].clone()};
        assert_eq!(row["thread"]["modelSelection"]["options"],expected);
    }
    Ok(())
}
