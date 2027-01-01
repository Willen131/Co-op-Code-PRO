use super::*;
use crate::{LiveWsRpcConfig, LiveWsRpcDispatcher, ServerMode};
use coop_mcp::{McpCapability, McpProfileTier};
use coop_sqlite::SqliteKernel;
use std::path::PathBuf;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

#[path = "delegation_tests.rs"]
mod delegation_tests;
#[path = "plan/tests.rs"]
mod plan_tests;

struct Home(PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> TestResult<(Home, Arc<Services>, McpInvocationScope)> {
    fixture_in("target/tmp-mcp-tests")
}

fn fixture_in(folder: &str) -> TestResult<(Home, Arc<Services>, McpInvocationScope)> {
    let home = Home(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join(folder)
            .join(format!("mcp-orchestrator-{}", random_hex(12))),
    );
    std::fs::create_dir_all(&home.0)?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("test.sqlite"))?);
    let dispatcher = LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            home_dir: home.0.clone(),
            cwd: home.0.to_string_lossy().into_owned(),
            environment_id: "env".into(),
            server_mode: ServerMode::Web,
            bind_host: "127.0.0.1".into(),
            cookie_name: "test".into(),
        },
        db,
        Default::default(),
    );
    let shell = dispatcher.shell_store();
    shell.allow_unattached_runs();
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"test",
        "workspaceRoot":home.0,"commandId":"create-p"}),
    )?;
    for id in ["parent", "child"] {
        shell.launch_thread(
            &json!({"commandId":id,"threadId":id,"projectId":"p","title":id,
            "initialMessage":{"messageId":format!("msg:{id}"),"text":"hello","attachments":[]}}),
        )?;
    }
    let scope = McpInvocationScope {
        thread: Some(McpThreadScope {
            thread_id: "parent".into(),
            provider_session_id: "session".into(),
            provider_instance_id: "codex".into(),
            subagent: false,
            profile_tier: McpProfileTier::FullEager,
            prewarmed_groups: vec![],
            read_only: false,
        }),
        client: None,
        capabilities: [McpCapability::Orchestration].into_iter().collect(),
        environment_id: "env".into(),
        request_namespace: "test".into(),
        linked_environments: false,
        forge_available: false,
        issued_at_ms: 0,
    };
    let services = Arc::new(Services {
        env: "env".into(),
        shell: Some(shell),
        dispatcher: Arc::new(dispatcher),
        attachments: None,
        expert: Default::default(),
        guides: Default::default(),
        diet: Default::default(),
        device_hub: Default::default(),
        owners: Default::default(),
    });
    Ok((home, services, scope))
}

#[tokio::test]
async fn queue_pages_unicode_and_rechecks_owner_and_queued_state() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let long = "🚲".repeat(1001);
    for id in ["one", "two"] {
        shell.dispatch_command(&json!({"type":"message.dispatch","threadId":"parent","commandId":id,
            "messageId":id,"text":long,"attachments":[],"dispatchMode":{"type":"queue_after_active"}}))?;
    }
    let list = json!({"action":"list","limit":1});
    let page = execute(&services, &scope, "coop_queue", &list).await?;
    assert_eq!(page["nextCursor"], 1);
    assert_eq!(page["items"][0]["text"], "🚲".repeat(1000));
    assert_eq!(page["items"][0]["truncated"], true);
    let mut args = json!({"action":"read","queuedRunId":"run:two"});
    assert_eq!(
        execute(&services, &scope, "coop_queue", &args).await?["text"],
        long
    );
    args["action"] = json!("reorder");
    assert!(
        execute(&services, &scope, "coop_queue", &args)
            .await
            .is_err()
    );
    args["beforeRunId"] = json!("run:one");
    execute(&services, &scope, "coop_queue", &args).await?;
    assert_eq!(
        execute(&services, &scope, "coop_queue", &list).await?["items"][0]["queuedRunId"],
        "run:two"
    );
    let edit = json!({"action":"edit","queuedRunId":"run:two","text":"updated"});
    let mut bad = scope.clone();
    bad.thread.as_mut().ok_or("thread")?.provider_instance_id = "other".into();
    assert!(execute(&services, &bad, "coop_queue", &edit).await.is_err());
    assert!(
        execute(
            &services,
            &scope,
            "coop_queue",
            &json!({"action":"edit","queuedRunId":"run:two","text":"/logout"})
        )
        .await
        .is_err()
    );
    execute(&services, &scope, "coop_queue", &edit).await?;
    assert_eq!(
        execute(&services, &scope, "coop_queue", &list).await?["items"][0]["text"],
        "updated"
    );
    execute(
        &services,
        &scope,
        "coop_queue",
        &json!({"action":"cancel","queuedRunId":"run:two"}),
    )
    .await?;
    assert!(
        execute(&services, &scope, "coop_queue", &edit)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn plan_updates_the_active_run_in_place_and_publishes_committed_events() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let mut rx = shell.subscribe_thread("parent");
    let plan = json!({"steps":[{"id":"first","title":"Do work","status":"in_progress"},
        {"id":"last","title":"Check","status":"pending"}]});
    assert_eq!(execute(&services, &scope, "task_plan", &plan).await?, "ok");
    for kind in ["node.updated", "plan.updated", "turn-item.updated"] {
        assert_eq!(rx.try_recv()?.event.event_type, kind);
    }
    let first = shell.thread_projection("parent")?;
    assert_eq!(first["plans"][0]["steps"][0]["status"], "running");
    let update = json!({"mode":"merge","steps":[{"title":"CHECK","status":"completed"},
        {"id":"first","title":"Done","status":"completed"}]});
    execute(&services, &scope, "task_plan", &update).await?;
    let latest = shell.thread_projection("parent")?;
    assert_eq!(latest["plans"].as_array().ok_or("plans")?.len(), 1);
    let saved = &latest["plans"][0];
    assert_eq!(saved["id"], first["plans"][0]["id"]);
    assert_eq!(saved["steps"][1]["id"], "last");
    assert_eq!(saved["status"], "completed");
    let item = latest["turnItems"]
        .as_array()
        .ok_or("items")?
        .iter()
        .find(|v| v["type"] == "todo_list")
        .ok_or("todo")?;
    assert_eq!(item["steps"], saved["steps"]);
    assert_eq!(item["planId"], saved["id"]);
    shell
        .dispatch_command(&json!({"type":"thread.stop","commandId":"stop","threadId":"parent"}))?;
    assert!(
        execute(&services, &scope, "task_plan", &plan)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn isolated_delegation_binds_once_and_preserves_child_edits_after_stop() -> TestResult {
    use crate::scheduled::worktree::git;
    use std::{fs, path::Path};
    let (home, services, scope) = fixture_in("target/tmp-rc3-delegate")?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let root = home.0.join("project");
    fs::create_dir(&root)?;
    shell.mutate_project(&json!({"type":"project.update","projectId":"p",
        "commandId":"root","workspaceRoot":root}))?;
    git(&root, &["init", "-b", "main"]).await?;
    fs::write(root.join("keep"), "base")?;
    fs::write(root.join("old"), "moved")?;
    fs::write(root.join("gone"), "delete")?;
    fs::write(root.join(".gitignore"), "ignored\n")?;
    git(&root, &["add", "."]).await?;
    git(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--no-gpg-sign",
            "-m",
            "base",
        ],
    )
    .await?;
    let base = git(&root, &["rev-parse", "HEAD"]).await?;
    fs::write(root.join("keep"), "dirty")?;
    fs::remove_file(root.join("gone"))?;
    git(&root, &["mv", "old", "new name"]).await?;
    fs::write(root.join("extra"), "untracked")?;
    fs::write(root.join("ignored"), "ignored")?;
    let args = json!({"task":"work","clientRequestId":"one","isolation":"worktree"});
    let first = execute(&services, &scope, "delegate_task", &args).await?;
    let workspace = &first["worktree"];
    assert_eq!(workspace["bound"], true);
    assert_eq!(workspace["baseRef"], base.trim());
    assert_eq!(workspace["dirtySync"]["copied"], 3);
    assert_eq!(workspace["dirtySync"]["deleted"], 2);
    let path = Path::new(required(workspace, "worktreePath")?);
    assert_eq!(fs::read_to_string(path.join("keep"))?, "dirty");
    assert_eq!(fs::read_to_string(path.join("new name"))?, "moved");
    assert_eq!(fs::read_to_string(path.join("extra"))?, "untracked");
    for name in ["old", "gone", "ignored"] {
        assert!(!path.join(name).exists());
    }
    let child = required(&first, "childThreadId")?;
    let projection = shell.thread_projection(child)?;
    assert_eq!(
        projection["thread"]["worktreePath"],
        workspace["worktreePath"]
    );
    assert_eq!(projection["runs"][0]["status"], "starting");
    fs::write(path.join("keep"), "child")?;
    let replay = execute(&services, &scope, "delegate_task", &args).await?;
    assert_eq!(replay["worktree"], *workspace);
    assert_eq!(fs::read_dir(home.0.join("worktrees"))?.count(), 1);
    shell.force_stop(&json!({"threadId":child}))?;
    let status = execute(
        &services,
        &scope,
        "task_status",
        &json!({"taskId":first["taskId"]}),
    )
    .await?;
    assert_eq!(status["worktree"], *workspace);
    assert_eq!(fs::read_to_string(path.join("keep"))?, "child");
    assert_eq!(fs::read_to_string(root.join("keep"))?, "dirty");
    let clean = execute(
        &services,
        &scope,
        "delegate_task",
        &json!({"task":"another","isolation":"worktree","syncDirtyWorktree":false}),
    )
    .await?;
    let second = Path::new(required(&clean["worktree"], "worktreePath")?);
    assert_ne!(path, second);
    assert_eq!(fs::read_to_string(second.join("keep"))?, "base");
    assert!(second.join("old").is_file());
    assert!(!second.join("extra").exists());
    assert!(shell.thread_projection("parent")?["thread"]["worktreePath"].is_null());
    // One checkout remains active. Fill every other slot before testing rollback.
    for _ in 1..*coop_server_runtime::MAX_ACTIVE_DELEGATED_TASKS_PER_THREAD {
        execute(&services, &scope, "delegate_task", &json!({"task":"fill"})).await?;
    }
    let before = git(&root, &["branch", "--list", "coop/delegate-*"]).await?;
    let registered = git(&root, &["worktree", "list", "--porcelain"]).await?;
    let checkout_dir = second.parent().ok_or("checkout parent")?;
    let entries = || {
        fs::read_dir(checkout_dir)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<std::io::Result<std::collections::BTreeSet<_>>>()
    };
    let directories = entries()?;
    assert!(
        execute(
            &services,
            &scope,
            "delegate_task",
            &json!({"task":"too many","isolation":"worktree","syncDirtyWorktree":true}),
        )
        .await
        .is_err()
    );
    assert_eq!(
        git(&root, &["branch", "--list", "coop/delegate-*"]).await?,
        before
    );
    assert_eq!(git(&root, &["worktree", "list", "--porcelain"]).await?, registered);
    assert_eq!(entries()?, directories);
    assert_eq!(fs::read_to_string(root.join("keep"))?, "dirty");
    assert_eq!(fs::read_to_string(path.join("keep"))?, "child");
    Ok(())
}

#[tokio::test]
async fn delegation_persists_child_and_guards_parent_and_approval_ownership() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let parent = shell.thread_projection("parent")?;
    let run = &parent["runs"][0];
    let mut cmd = json!({"type":"delegated_task.request","commandId":"spawn:one","parentThreadId":"parent",
        "parentRunId":run["id"],"parentNodeId":"wrong","task":"answer this","title":"check",
        "modelSelection":{"instanceId":"codex","model":"test"},"runtimeMode":"approval-required",
        "interactionMode":"default","createdBy":"agent","creationSource":"mcp"});
    assert!(shell.dispatch_command(&cmd).is_err());
    cmd["parentNodeId"] = run["rootNodeId"].clone();
    let seq = shell.dispatch_command(&cmd)?;
    assert_eq!(shell.dispatch_command(&cmd)?, seq);
    let id = "node:delegated-task:spawn%3Aone";
    let child = "thread:delegated-task:spawn%3Aone";
    let args = json!({"taskId":id});
    let status = execute(&services, &scope, "task_status", &args).await?;
    assert_eq!(status["childThreadId"], child);
    assert_eq!(
        shell.thread_projection(child)?["messages"][0]["text"],
        "answer this"
    );
    let mut wake = json!({"type":"delegated_task.wake-policy","parentThreadId":"child","taskId":id,
        "commandId":"wake","completionWake":"always"});
    assert!(shell.dispatch_command(&wake).is_err());
    wake["parentThreadId"] = json!("parent");
    shell.dispatch_command(&wake)?;
    assert_eq!(
        shell.thread_projection("parent")?["subagents"][0]["completionWake"],
        "always"
    );
    shell.dispatch_command(&json!({"type":"subagent.stop","threadId":"parent","runId":run["id"],"subagentId":id,"commandId":"stop-child"}))?;
    assert_eq!(
        shell.thread_projection(child)?["runs"][0]["status"],
        "interrupted"
    );
    assert_eq!(
        shell.thread_projection("parent")?["subagents"][0]["status"],
        "cancelled"
    );
    shell.dispatch_command(&json!({"type":"delegated_task.completion-delivery.dispose","parentThreadId":"parent","taskId":id,"commandId":"dispose"}))?;
    shell.dispatch_command(&json!({"type":"delegated_task.completion-delivery.acknowledge","parentThreadId":"parent","observedByRunId":run["id"],"taskId":id,"commandId":"ack"}))?;
    assert_eq!(
        shell.thread_projection("parent")?["subagents"][0]["completionDelivery"]["state"],
        "disposed"
    );
    cmd["commandId"] = json!("prepare");
    cmd["workspaceStrategy"] = json!({"type":"root"});
    shell.dispatch_command(&cmd)?;
    let prepared = "thread:delegated-task:prepare";
    assert_eq!(
        shell.thread_projection(prepared)?["runs"][0]["status"],
        "preparing"
    );
    shell.dispatch_command(&json!({"type":"prepared-run.release","threadId":prepared,"runId":"run:prepare","commandId":"release-child"}))?;
    assert_eq!(
        shell.thread_projection(prepared)?["runs"][0]["status"],
        "starting"
    );
    Ok(())
}

#[tokio::test]
async fn delegation_persists_unobserved_completion_and_starts_one_wake() -> TestResult {
    let (_home, services, _) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let parent = shell.thread_projection("parent")?;
    let run = &parent["runs"][0];
    shell.dispatch_command(
        &json!({"type":"delegated_task.request","commandId":"async","parentThreadId":"parent",
        "parentRunId":run["id"],"parentNodeId":run["rootNodeId"],"task":"check",
        "modelSelection":{"instanceId":"codex","model":"test"},"runtimeMode":"approval-required",
        "interactionMode":"default","createdBy":"agent","creationSource":"mcp"}),
    )?;
    let task = "node:delegated-task:async";
    shell.force_stop(&json!({"threadId":"thread:delegated-task:async"}))?;
    let mut unobserved = json!({"type":"delegated_task.completion-delivery.acknowledge",
        "parentThreadId":"parent","taskId":task,"commandId":"early","observedByRunId":null});
    shell.dispatch_command(&unobserved)?;
    assert_eq!(
        shell.thread_projection("parent")?["subagents"][0]["completionDelivery"]["state"],
        "pending"
    );
    shell.force_stop(&json!({"threadId":"parent"}))?;
    unobserved["commandId"] = json!("late");
    shell.dispatch_command(&unobserved)?;
    let parent = shell.thread_projection("parent")?;
    assert_eq!(
        parent["subagents"][0]["completionDelivery"]["state"],
        "claimed"
    );
    let delivery = &parent["runs"][0]["delegatedCompletion"]["delivery"];
    assert_eq!(delivery["taskIds"], json!([task]));
    let id = required(delivery, "messageId")?.to_owned();
    shell.start_reserved_wake("parent", &id);
    shell.start_reserved_wake("parent", &id);
    let latest = shell.thread_projection("parent")?;
    assert_eq!(latest["runs"].as_array().ok_or("runs")?.len(), 2);
    assert_eq!(latest["runs"][1]["userMessageId"], id);
    assert_eq!(latest["runs"][1]["status"], "starting");
    assert!(latest["messages"].as_array().ok_or("messages")?.iter().any(|m|
        m["id"] == id && m["delegatedCompletion"]["taskIds"] == json!([task]) &&
        m["text"].as_str().is_some_and(|t| t.contains(task))));
    shell.dispatch_command(&json!({"type":"notification.delivery.accept","threadId":"parent","messageId":id,"commandId":"accept-wake"}))?;
    let delivered = shell.thread_projection("parent")?;
    assert_eq!(delivered["subagents"][0]["completionDelivery"]["state"], "delivered");
    assert!(delivered["runs"][0]["delegatedCompletion"]["delivery"].is_null());
    Ok(())
}

#[tokio::test]
async fn queued_wake_can_be_withdrawn_while_parent_is_live() -> TestResult {
    let (_home, services, _) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let parent = shell.thread_projection("parent")?;
    let run = &parent["runs"][0];
    shell.dispatch_command(&json!({"type":"delegated_task.request","commandId":"async","parentThreadId":"parent",
        "parentRunId":run["id"],"parentNodeId":run["rootNodeId"],"task":"check","completionWake":"always",
        "modelSelection":{"instanceId":"codex","model":"test"},"runtimeMode":"approval-required",
        "interactionMode":"default","createdBy":"agent","creationSource":"mcp"}))?;
    let task = "node:delegated-task:async";
    shell.force_stop(&json!({"threadId":"thread:delegated-task:async"}))?;
    let parent = shell.thread_projection("parent")?;
    let id = required(&parent["runs"][0]["delegatedCompletion"]["delivery"], "messageId")?;
    shell.start_reserved_wake("parent", id);
    assert_eq!(shell.thread_projection("parent")?["runs"][1]["status"], "queued");
    shell.dispatch_command(&json!({"type":"delegated_task.completion-delivery.dispose","parentThreadId":"parent","taskId":task,"commandId":"discard-wake"}))?;
    let latest = shell.thread_projection("parent")?;
    assert_eq!(latest["runs"][1]["status"], "cancelled");
    assert!(latest["runs"][0]["delegatedCompletion"]["delivery"].is_null());
    Ok(())
}

#[tokio::test]
async fn delegated_mcp_wait_observes_child_terminal_commit_and_acknowledges_it() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let mut rx = shell.subscribe_thread("parent");
    let (state, ()) = tokio::try_join!(
        async {
            TestResult::<Value>::Ok(execute(&services,&scope,"delegate_task",
            &json!({"task":"check","mode":"wait","target":{"providerInstanceId":"claudeAgent","model":"test"}})).await?)
        },
        async {
            let task = loop {
                let e = rx.recv().await?;
                if e.event.event_type == "subagent.updated" {
                    break e.event.payload.clone();
                }
            };
            assert_eq!(task["driver"], "claudeAgent");
            shell.force_stop(&json!({"threadId":task["childThreadId"]}))?;
            TestResult::Ok(())
        }
    )?;
    assert_eq!(state["status"], "interrupted");
    assert_eq!(state["waitTimedOut"], false);
    assert_eq!(
        shell.thread_projection("parent")?["subagents"][0]["completionDelivery"]["state"],
        "acknowledged"
    );
    Ok(())
}

#[tokio::test]
async fn delegated_mcp_secret_uses_one_shot_owner_and_redacted_events() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let mut stream = shell.subscribe_thread("parent");
    let secret = random_hex(24);
    let args = json!({"label":"Example","reason":"test"});
    let (reply, ()) = tokio::try_join!(
        async {
            TestResult::<Value>::Ok(execute(&services, &scope, "request_secret", &args).await?)
        },
        async {
            let card = stream.recv().await?;
            let id = &card.event.payload["id"];
            assert_eq!(card.event.payload["secretStatus"], "pending");
            let mut payload = json!({"threadId":"child","turnItemId":id,"answer":{"type":"save","secret":secret}});
            assert!(
                shell
                    .secret_requests
                    .answer(shell, payload.clone())
                    .await
                    .is_err()
            );
            payload["threadId"] = json!("parent");
            let mut session = crate::AuthenticatedSession {
                session_id: "test".into(),
                subject: "test".into(),
                method: "browser-session-cookie".into(),
                scopes: vec!["orchestration:read".into()],
                is_mcp_client: false,
                is_mobile_access: false,
                renewable: false,
                jkt: None,
                expires_at: i64::MAX,
            };
            assert!(
                services
                    .dispatcher
                    .dispatch("secrets.answerRequest", payload.clone(), &session)
                    .await
                    .is_err()
            );
            session.scopes.push("orchestration:operate".into());
            services
                .dispatcher
                .dispatch("secrets.answerRequest", payload.clone(), &session)
                .await?;
            assert!(shell.secret_requests.answer(shell, payload).await.is_err());
            TestResult::Ok(())
        }
    )?;
    let key = required(&reply, "secretRef")?;
    assert!(shell.secret_requests.consume("child", key).is_none());
    assert!(
        shell
            .secret_requests
            .consume("parent", key)
            .is_some_and(|s| s.expose_secret() == secret.as_bytes())
    );
    assert!(shell.secret_requests.consume("parent", key).is_none());
    assert_eq!(stream.recv().await?.event.payload["secretStatus"], "saved");
    let leaks:bool=shell.sqlite().read(|db|Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_events WHERE instr(payload_json,?1)>0 OR instr(payload_json,?2)>0)",(&secret,key),|r|r.get(0))?))?;
    assert!(!leaks);
    let file = execute(
        &services,
        &scope,
        "request_secret",
        &json!({"label":"file","reason":"test","value":secret,"delivery":"file"}),
    )
    .await?;
    let path = required(&file, "file")?;
    assert!(std::fs::read(path)? == secret.as_bytes());
    std::fs::remove_file(path)?;
    Ok(())
}

#[tokio::test]
async fn delegated_mcp_enforces_parent_review_and_single_delivery() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let args = json!({"task":"check this","approvalDelegation":"parent","clientRequestId":"same"});
    let mut read_only = scope.clone();
    read_only.thread.as_mut().ok_or("scope")?.read_only = true;
    assert!(
        execute(&services, &read_only, "delegate_task", &args)
            .await
            .is_err()
    );
    let result = execute(&services, &scope, "delegate_task", &args).await?;
    assert_eq!(
        execute(&services, &scope, "delegate_task", &args).await?["taskId"],
        result["taskId"]
    );
    let child = required(&result, "childThreadId")?.to_owned();
    let tid = child.clone();
    let rid = required(&result, "childRunId")?.to_owned();
    shell.sqlite().submit_write(move|tx|{
        tx.execute("INSERT INTO orchestration_v2_projection_provider_sessions
            (provider_session_id,thread_id,provider,status,updated_at,payload_json)
             VALUES ('session1',?1,'codex','running','t','{}')",[&tid])?;
        for (i,prompt) in ["git status","git reset --hard","pwd","pwd"].iter().enumerate(){
            let id=format!("r{i}");
            let node=format!("n{i}");
            let kind = if i == 3 { "permission" } else { "command" };
            let capability = if i == 3 { "local_approval" } else { "live" };
            let req=json!({"id":id,"nodeId":node,"kind":kind,"status":"pending","createdAt":"t",
                "responseCapability":{"type":capability,"providerSessionId":"session1"},
                "parentReview":{"status":"reviewing","parentThreadId":"parent","updatedAt":"t"}});
            let n=json!({"id":node,"threadId":tid,"runId":rid,"kind":"approval","status":"waiting"});
            let mut item=json!({"id":format!("item{i}"),"threadId":tid,"runId":rid,"requestId":id,"nodeId":node,
                "requestKind":kind,"type":"approval_request","prompt":prompt,"ordinal":10+i});
            if capability == "local_approval" {
                item["options"] = json!([
                    {"decision":"cancel","label":"Cancel"},
                    {"decision":"decline","label":"Decline"},
                    {"decision":"acceptForSession","label":"Always allow this session"},
                    {"decision":"accept","label":"Allow once"}
                ]);
            }
            tx.execute("INSERT INTO orchestration_v2_projection_runtime_requests(runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json)
                    VALUES(?1,?2,?3,?5,'pending','t',?4)",(&id,&tid,&node,req.to_string(),kind))?;
            tx.execute("INSERT INTO orchestration_v2_projection_nodes(node_id,thread_id,run_id,root_node_id,kind,status,payload_json)
                VALUES(?1,?2,?3,'root','approval','waiting',?4)",(&node,&tid,&rid,n.to_string()))?;
            tx.execute("INSERT INTO orchestration_v2_projection_turn_items(turn_item_id,thread_id,run_id,node_id,ordinal,type,status,updated_at,payload_json)
                VALUES(?1,?2,?3,?4,?5,'approval_request','waiting','t',?6)",(format!("item{i}"),&tid,&rid,&node,(10+i) as i64,item.to_string()))?;
        }
        Ok(())
    })?;
    let list = execute(
        &services,
        &scope,
        "coop_child_approval",
        &json!({"action":"list"}),
    )
    .await?;
    assert_eq!(list["pending"].as_array().ok_or("pending")?.len(), 4);
    assert_eq!(list["pending"][3]["untrustedChildData"]["options"], json!([
        {"decision":"decline","label":"Decline"},
        {"decision":"accept","label":"Allow once"}
    ]));
    let local = json!({"threadId":child,"requestId":"r3","action":"approve"});
    let mut persistent = local.clone();
    persistent["decision"] = json!("acceptForSession");
    assert!(execute(&services, &scope, "coop_child_approval", &persistent).await.is_err());
    assert!(execute(&services, &read_only, "coop_child_approval", &local).await.is_err());
    assert_eq!(execute(&services, &scope, "coop_child_approval", &local).await?["action"], "approve");
    let mut approve = json!({"threadId":child,"requestId":"r0","action":"approve"});
    assert_eq!(
        execute(&services, &scope, "coop_child_approval", &approve).await?["action"],
        "approve"
    );
    assert!(
        execute(&services, &scope, "coop_child_approval", &approve)
            .await
            .is_err()
    );
    approve["requestId"] = json!("r1");
    assert_eq!(
        execute(&services, &scope, "coop_child_approval", &approve).await?["action"],
        "escalate"
    );
    shell.dispatch_command(&json!({"type":"runtime-request.parent-review.takeover","threadId":child,"commandId":"take","requestId":"r2"}))?;
    let remaining = execute(&services, &scope, "coop_child_approval", &json!({"action":"list"})).await?;
    assert_eq!(remaining["pending"], json!([]));
    approve["requestId"] = json!("r2");
    assert!(
        execute(&services, &scope, "coop_child_approval", &approve)
            .await
            .is_err()
    );
    let n:i64=shell.sqlite().read(|db|Ok(db.query_row("SELECT COUNT(*) FROM orchestration_v2_effect_outbox WHERE effect_type='runtime-request.respond'",[],|r|r.get(0))?))?;
    assert_eq!(n, 1);
    Ok(())
}

#[tokio::test]
async fn user_input_dismiss_resolves_a_message_question_once() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    shell.sqlite().submit_write(|tx|{
        tx.execute_batch(r#"
          INSERT INTO orchestration_v2_projection_runtime_requests
            (runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json)
            VALUES ('req','parent','q','user_input','pending','t',
            '{"id":"req","threadId":"parent","nodeId":"q","kind":"user_input","status":"pending","createdAt":"t","responseCapability":{"type":"message"}}');
        "#)?;
        Ok(())
    })?;
    assert_eq!(
        execute(
            &services,
            &scope,
            "coop_pending_request",
            &json!({"action":"list"})
        )
        .await?["requestIds"],
        json!(["req"])
    );
    let mut cmd = json!({"type":"thread.user-input.dismiss","commandId":"dismiss","threadId":"child","requestId":"req"});
    assert!(shell.dispatch_command(&cmd).is_err());
    cmd["threadId"] = json!("parent");
    let seq = shell.dispatch_command(&cmd)?;
    assert_eq!(shell.dispatch_command(&cmd)?, seq);
    let saved: String=shell.sqlite().read(|db|Ok(db.query_row("SELECT payload_json FROM orchestration_v2_projection_runtime_requests WHERE runtime_request_id='req' AND status='resolved'",[],|r|r.get(0))?))?;
    assert_eq!(serde_json::from_str::<Value>(&saved)?["decision"], "cancel");
    cmd["commandId"] = json!("dismiss-twice");
    assert!(shell.dispatch_command(&cmd).is_err());
    Ok(())
}

#[tokio::test]
async fn task_requires_both_parent_ownership_and_matching_child_run() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    shell.sqlite().submit_write(|tx|{
        tx.execute_batch(r#"
          INSERT INTO orchestration_v2_projection_subagents
            (subagent_id,thread_id,run_id,parent_node_id,provider,child_thread_id,origin,status,updated_at,payload_json,driver,provider_instance_id)
            VALUES ('task','parent',NULL,'root','codex','child','app_owned','running','t',
              '{"id":"task","origin":"app_owned","threadId":"parent","childThreadId":"child","status":"running"}','codex','codex');
          UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,
            '$.lineage.relationshipToParent','subagent','$.lineage.parentThreadId','parent') WHERE thread_id='child';
        "#)?;
        Ok(())
    })?;
    let args = json!({"taskId":"task"});
    assert!(
        execute(&services, &scope, "task_cancel", &args)
            .await
            .is_err()
    );
    shell.sqlite().submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,
           '$.delegatedTaskId','task') WHERE thread_id='child'",
            [],
        )?;
        Ok(())
    })?;
    let status = execute(&services, &scope, "task_status", &args).await?;
    assert_eq!(status["childThreadId"], "child");
    let mut other = scope.clone();
    other.thread.as_mut().ok_or("thread")?.thread_id = "child".into();
    assert!(
        execute(&services, &other, "task_cancel", &args)
            .await
            .is_err()
    );
    assert_eq!(
        execute(&services, &scope, "task_cancel", &args).await?["status"],
        "cancel_requested"
    );
    assert_eq!(
        execute(&services, &scope, "task_status", &args).await?["status"],
        "interrupted"
    );
    Ok(())
}

#[tokio::test]
async fn scheduled_list_defaults_to_the_caller_project_and_omits_webhook_secrets() -> TestResult {
    let (_home, services, scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    shell.sqlite().submit_write(|tx|{
        for project in ["p","other"] {
            tx.execute(
                r#"INSERT INTO scheduled_tasks
                (task_id,title,prompt,enabled,schedule_json,project_id,workspace_strategy_json,
                 model_selection_json,runtime_mode,interaction_mode,created_by,creation_source,
                 created_at,updated_at,last_run_status,run_count,webhook_token,webhook_secret)
                VALUES (?1,'Task','Review',1,'{"type":"webhook","signature":{"secret":"private","secretRef":"private"}}',
                 ?1,'{}','{}','auto','default','user','web','t','t','never',0,'private','private')"#,
                [project],
            )?;
        }
        Ok(())
    })?;
    let list = execute(&services, &scope, "list_scheduled_tasks", &json!({})).await?;
    assert_eq!(list["tasks"].as_array().ok_or("tasks")?.len(), 1);
    assert_eq!(list["tasks"][0]["scheduledTaskId"], "p");
    assert_eq!(list["tasks"][0]["webhookSignature"], "set");
    assert!(!list.to_string().contains("private"));
    Ok(())
}

#[tokio::test]
async fn inline_message_belongs_to_the_live_caller_and_persists_verbatim() -> TestResult {
    let (_home, services, mut scope) = fixture()?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    scope.thread.as_mut().ok_or("scope")?.read_only = true;
    let markdown = "Draft\n\n> delivery";
    let args = json!({"message":markdown});
    let mut rx = shell.subscribe_thread("parent");
    let sent = super::super::message::send(&services, &scope, &args).await?;
    let event = &rx.try_recv()?.event;
    assert_eq!(sent["sentMessage"], markdown);
    assert_eq!(event.payload["output"]["structuredContent"], sent);
    let projection = shell.thread_projection("parent")?;
    assert_eq!(
        projection["turnItems"].as_array().ok_or("turn")?.last(),
        Some(&event.payload)
    );
    assert!(
        !shell.thread_projection("child")?["turnItems"]
            .as_array()
            .ok_or("child")?
            .iter()
            .any(|v| v["toolName"] == "send_to_user")
    );
    shell
        .dispatch_command(&json!({"type":"thread.stop","commandId":"stop","threadId":"parent"}))?;
    assert!(
        super::super::message::send(&services, &scope, &args)
            .await
            .is_err()
    );
    Ok(())
}
