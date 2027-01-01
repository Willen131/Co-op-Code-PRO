use super::*;
use crate::auth::AuthService;
use crate::mobile_files::{MobileFilesConfig, MobileFilesService};
use crate::tailscale::TailscaleController;
use crate::ws_rpc::{DefaultWsRpcDispatcher, WsRpcHub};
use crate::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};
use coop_mcp::McpClientAuthenticator;
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use std::time::Duration;
use tokio::time::timeout;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    ctx: Arc<ExternalMcpContext>,
    scope: McpInvocationScope,
    old: Arc<Session>,
    _home: Home,
}

impl Fixture {
    async fn start(mode: &str) -> TestResult<Self> {
        let home = Home(std::env::temp_dir().join(format!("direct-race-{}", random_hex(12))));
        let root = home.0.join("workspace");
        std::fs::create_dir_all(&root)?;
        std::fs::create_dir_all(home.0.join("userdata"))?;
        let sqlite = Arc::new(SqliteKernel::open(&home.0.join("userdata/test.sqlite"))?);
        let auth = Arc::new(AuthService::new(
            sqlite.clone(),
            Arc::new(ServerSecretStore::new(home.0.join("secrets"))?),
            "test",
            None,
            None,
        )?);
        let state = Arc::new(GatewayState {
            environment_id: "test".into(),
            server_port: 0,
            origin_guard: Default::default(),
            ws_rpc: Arc::new(WsRpcHub::new(
                auth.clone(),
                Arc::new(DefaultWsRpcDispatcher),
            )),
            ws_voice: Arc::new(VoiceWsState {
                auth: auth.clone(),
                backend: Arc::new(DefaultVoiceStreamBackend::default()),
            }),
            device_hub: Arc::new(DeviceHubProxy::new(auth.clone(), None)),
            auth,
            mobile_files: Arc::new(MobileFilesService::new(MobileFilesConfig::default())),
            tailscale: Arc::new(TailscaleController::system()),
            mcp_oauth: Arc::new(coop_mcp::McpOAuthEngine::generate_random(true)),
            mcp_router: None,
            desktop_mobile_token: None,
            desktop_readiness_secret: None,
            mobile_enabled: Default::default(),
        });
        let token = random_hex(24);
        let ctx = Arc::new(ExternalMcpContext {
            env_id: state.environment_id.clone(),
            state,
            shell: Arc::new(ShellStore::new(sqlite, home.0.clone())),
            config: Arc::new(ExternalMcpConfig {
                enabled: true,
                port: 0,
                static_bearer_token: Some(token.clone()),
                allowed_roots: vec![root.clone()],
                default_runtime_mode: mode.into(),
            }),
            diet: Default::default(),
            access: Default::default(),
            telemetry: Default::default(),
        });
        let scope = crate::external_mcp::auth::Authenticator(ctx.clone())
            .authenticate(&token, "test")
            .ok_or("missing test scope")?;
        let started = session_call(
            &ctx,
            &scope,
            json!({
                "action":"start","workspacePath":root,"title":"Direct race",
                "prompt":"Start","runtimeMode":mode
            }),
        )
        .await?;
        let old = active(
            &ctx,
            &scope,
            started["threadId"].as_str().ok_or("missing thread")?,
        )?;
        Ok(Self {
            ctx,
            scope,
            old,
            _home: home,
        })
    }

    fn stop(&self) -> TestResult {
        self.ctx
            .shell
            .force_stop(&json!({"threadId":self.old.thread,"runId":self.old.run}))?;
        assert!(self.old.cancel.is_cancelled());
        Ok(())
    }

    async fn resume(&self) -> ResultValue {
        session_call(
            &self.ctx,
            &self.scope,
            json!({
                "action":"resume","threadId":self.old.thread,"prompt":"Resume"
            }),
        )
        .await
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.ctx.shell.sqlite().shutdown();
    }
}

async fn session_call(
    ctx: &Arc<ExternalMcpContext>,
    scope: &McpInvocationScope,
    args: Value,
) -> ResultValue {
    let tool = tools_direct_session::tools().remove(0);
    (tool.call)(ctx, scope, args).await
}

#[tokio::test]
async fn resume_rejects_until_command_cleanup_after_force_stop() -> TestResult {
    let f = Fixture::start("auto").await?;
    // Hold publication so the supervisor cannot signal completion even for a fast child.
    let blocked = f.old.publish.lock().await;
    let exec = tools_direct_exec::tools().remove(0);
    let job = (exec.call)(
        &f.ctx,
        &f.scope,
        json!({
            "threadId":f.old.thread,"mode":"run","command":"echo test","waitMs":0
        }),
    )
    .await?;
    assert_eq!(job["status"], "running");
    let gate = f.old.gate.lock().await;
    f.stop()?;
    let busy = timeout(Duration::from_secs(5), f.resume()).await?;
    assert!(busy.is_err_and(|e| e.to_string().contains("Retry later")));
    drop(blocked);
    timeout(Duration::from_secs(10), tools_direct_exec::shutdown(&f.old)).await?;
    drop(gate);
    let resumed = f.resume().await?;
    assert_ne!(resumed["runId"], f.old.run);
    f.ctx.shell.direct.stop_session(&f.old);
    assert_eq!(
        resumed["runId"],
        active(&f.ctx, &f.scope, &f.old.thread)?.run
    );
    Ok(())
}

#[tokio::test]
async fn stop_retains_all_launches_until_the_last_reservation_drops() -> TestResult {
    let f = Fixture::start("auto").await?;
    let first = CommandGuard::acquire(&f.ctx.shell, &f.old)?;
    let second = CommandGuard::acquire(&f.ctx.shell, &f.old)?;
    f.stop()?;
    assert!(CommandGuard::acquire(&f.ctx.shell, &f.old).is_err());
    drop(first);
    f.ctx.shell.direct.stop_session(&f.old);
    assert!(f.ctx.shell.direct.check_vacant(&f.old.thread).is_err());
    drop(second);
    f.ctx.shell.direct.check_vacant(&f.old.thread)?;
    Ok(())
}

#[tokio::test]
async fn verification_rechecks_session_after_waiting_for_gate() -> TestResult {
    let f = Fixture::start("auto").await?;
    let gate = f.old.gate.lock().await;
    let verify = tools_direct_exec::execute(
        &f.ctx,
        &f.scope,
        json!({"threadId":f.old.thread,"mode":"run","command":"echo verify"}),
        Some(&f.old),
    );
    tokio::pin!(verify);
    // Auto approval is synchronous. Drive verification up to its blocked gate.
    tokio::select! {
        biased;
        result = &mut verify => panic!("verification passed a locked gate: {result:?}"),
        () = std::future::ready(()) => {}
    }
    f.stop()?;
    timeout(Duration::from_secs(5), f.resume()).await??;
    let next = active(&f.ctx, &f.scope, &f.old.thread)?;
    let seq = f.ctx.shell.current_sequence();
    drop(gate);
    assert!(
        verify
            .await
            .is_err_and(|e| e.to_string().contains("session changed"))
    );
    assert!(next.commands.lock().is_empty());
    assert_eq!(f.ctx.shell.current_sequence(), seq);
    Ok(())
}

#[tokio::test]
async fn committed_edit_cannot_request_verification_on_resumed_run() -> TestResult {
    let f = Fixture::start("auto-accept-edits").await?;
    let barrier = f
        .old
        .before_verify
        .get_or_init(|| tokio::sync::Barrier::new(2));
    let edit = tools_direct_edit::tools().remove(0);
    let applied = (edit.call)(
        &f.ctx,
        &f.scope,
        json!({
            "threadId":f.old.thread,"operations":[{"op":"write","path":"edited.txt","content":"saved"}],
            "verify":{"command":"echo verify","waitMs":0}
        }),
    );
    tokio::pin!(applied);
    tokio::select! {
        result = &mut applied => panic!("edit returned before verification: {result:?}"),
        reached = timeout(Duration::from_secs(10), barrier.wait()) => { reached?; },
    }
    assert_eq!(
        std::fs::read_to_string(f.old.root.join("edited.txt"))?,
        "saved"
    );
    f.stop()?;
    f.resume().await?;
    let next = active(&f.ctx, &f.scope, &f.old.thread)?;
    assert_ne!(next.run, f.old.run);
    let seq = f.ctx.shell.current_sequence();
    let (result, _) = timeout(Duration::from_secs(5), async {
        tokio::join!(applied, barrier.wait())
    })
    .await?;
    let result = result?;
    assert_eq!(result["status"], "applied");
    assert_eq!(result["verify"]["status"], "error");
    assert!(
        result["verify"]["error"]
            .as_str()
            .is_some_and(|e| e.contains("session changed"))
    );
    assert!(next.commands.lock().is_empty());
    assert!(next.approvals.lock().is_empty());
    assert_eq!(f.ctx.shell.current_sequence(), seq);
    Ok(())
}

fn delegate(f: &Fixture, parent: &str, key: &str) -> TestResult<String> {
    let shell = &f.ctx.shell;
    let run = &shell.thread_projection(parent)?["runs"][0];
    let cmd = json!({"type":"delegated_task.request","commandId":key,"parentThreadId":parent,
        "parentRunId":run["id"],"parentNodeId":run["rootNodeId"],"task":"check",
        "modelSelection":{"instanceId":"codex","model":"test"},"runtimeMode":"approval-required",
        "interactionMode":"default","createdBy":"agent","creationSource":"mcp",
        "approvalDelegation":"user","completionWake":"never","maxRuntimeModeCeiling":"approval-required"});
    shell.dispatch_delegation(&cmd)?;
    Ok(format!("thread:delegated-task:{key}"))
}

#[tokio::test]
async fn direct_shutdown_revoke_and_stop_interrupt_the_bound_subtree() -> TestResult {
    for operation in ["shutdown", "revoke", "stop"] {
        let f = Fixture::start("auto").await?;
        let shell = &f.ctx.shell;
        configure_delegation(shell)?;
        let mut events = shell.subscribe_thread(&f.old.thread);
        let child = delegate(&f, &f.old.thread, "first")?;
        let grandchild = delegate(&f, &child, "second")?;
        let update = timeout(Duration::from_secs(5), async {
            loop {
                let event = events.recv().await?;
                if event.event.event_type == "subagent.updated" {
                    return Ok::<_, tokio::sync::broadcast::error::RecvError>(event);
                }
            }
        })
        .await??;
        assert!(tools_watch::is_wake_event(&update));
        assert_eq!(update.event.payload["childThreadId"], child);
        let reservation = CommandGuard::acquire(shell, &f.old)?;
        match operation {
            "shutdown" => shell.direct.shutdown(shell).await?,
            "revoke" => grants::revoke(f.ctx.clone(), None).await?,
            _ => {
                let stop = tools_dispatch::tools()
                    .into_iter()
                    .find(|t| t.name == "coop_stop_thread")
                    .ok_or("stop tool")?;
                (stop.call)(&f.ctx, &f.scope, json!({"threadId":f.old.thread})).await?;
            }
        }
        assert!(f.old.cancel.is_cancelled());
        for thread in [&f.old.thread, &child, &grandchild] {
            let projection = shell.thread_projection(thread)?;
            assert_eq!(
                projection["runs"][0]["status"], "interrupted",
                "{operation}: {thread}"
            );
        }
        assert!(shell.direct.check_vacant(&f.old.thread).is_err());
        drop(reservation);
        shell.direct.check_vacant(&f.old.thread)?;
    }
    Ok(())
}

fn configure_delegation(shell: &ShellStore) -> TestResult {
    shell.allow_unattached_runs();
    std::fs::write(
        shell.home_dir().join("userdata/settings.json"),
        serde_json::to_vec(&json!({
            "providerInstances":{"codex":{"driver":"codex","enabled":true,"config":{"setupMode":"managed"}}}
        }))?,
    )?;
    Ok(())
}

#[tokio::test]
async fn cancelled_after_binding_never_releases_or_leaves_a_checkout() -> TestResult {
    use crate::scheduled::worktree::git;
    let f = Fixture::start("approval-required").await?;
    let shell = &f.ctx.shell;
    configure_delegation(shell)?;
    let root = &f.old.root;
    git(root, &["init", "-b", "main"]).await?;
    git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "base",
        ],
    )
    .await?;
    let before = git(root, &["worktree", "list", "--porcelain"]).await?;
    let parent = &shell.thread_projection(&f.old.thread)?["thread"];
    let child = "thread:delegated-task:cancel-bound";
    let cmd = json!({"type":"delegated_task.request","commandId":"cancel-bound","parentThreadId":f.old.thread,
        "parentRunId":f.old.run,"parentNodeId":f.old.node,"task":"check",
        "modelSelection":{"instanceId":"codex","model":"test"},"runtimeMode":"approval-required",
        "interactionMode":"default","createdBy":"agent","creationSource":"mcp",
        "approvalDelegation":"user","completionWake":"never","maxRuntimeModeCeiling":"approval-required"});
    let check = || {
        if shell
            .thread_projection(child)
            .is_ok_and(|p| p["thread"]["worktreePath"].is_string())
        {
            f.old.cancel.cancel();
        }
        if f.old.cancel.is_cancelled() {
            Err(denied())
        } else {
            Ok(())
        }
    };
    let outcome =
        crate::delegation_worktree::dispatch(shell, parent, cmd, false, Some(&check)).await;
    assert!(outcome.is_err());
    assert!(f.old.cancel.is_cancelled(), "{outcome:?}");
    let projection = shell.thread_projection(child)?;
    assert_eq!(projection["runs"][0]["status"], "failed");
    assert!(projection["thread"]["worktreePath"].is_null());
    assert_eq!(
        git(root, &["worktree", "list", "--porcelain"]).await?,
        before
    );
    Ok(())
}
