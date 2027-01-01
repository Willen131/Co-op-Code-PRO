use super::*;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Home {
    fn new() -> TestResult<Self> {
        let temp = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.tmp");
        std::fs::create_dir_all(&temp)?;
        let path = temp.join(format!("ws-provider-{}", random_hex(12)));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn parent(&self) -> TestResult<Arc<ShellStore>> {
        let db = SqliteKernel::open(&self.0.join("test.sqlite"))?;
        let shell = Arc::new(ShellStore::new(Arc::new(db), self.0.clone()));
        shell.allow_unattached_runs();
        shell.mutate_project(&json!({
            "type":"project.create","projectId":"p","workspaceRoot":self.0
        }))?;
        shell.dispatch_command(&json!({
            "type":"thread.create","commandId":"create","projectId":"p",
            "threadId":"parent","title":"Parent"
        }))?;
        send(&shell, "parent", "initial")?;
        Ok(shell)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn send(shell: &ShellStore, thread: &str, id: &str) -> TestResult {
    shell.dispatch_command(&json!({
        "type":"message.dispatch","commandId":id,"threadId":thread,"messageId":id,
        "text":"Check this","attachments":[],"dispatchMode":{"type":"start_immediately"}
    }))?;
    Ok(())
}

fn delegate(shell: &ShellStore, id: &str, wake: &str) -> TestResult {
    let parent = shell.thread_projection("parent")?;
    let run = &parent["runs"][0];
    shell.dispatch_command(&json!({
        "type":"delegated_task.request","commandId":id,"parentThreadId":"parent",
        "parentRunId":run["id"],"parentNodeId":run["rootNodeId"],
        "task":"Check this","completionWake":wake,
        "modelSelection":{"instanceId":"codex","model":"test"},
        "runtimeMode":"approval-required","interactionMode":"default",
        "createdBy":"agent","creationSource":"mcp"
    }))?;
    Ok(())
}

#[test]
fn parent_stop_spares_an_independent_turn_on_a_former_delegate() -> TestResult {
    let home = Home::new()?;
    // Enter without driving the runtime. Real jobs are admitted synchronously,
    // but no worker can claim them or launch an external provider.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let _entered = runtime.enter();
    let shell = home.parent()?;
    let former = "thread:delegated-task:former";
    let active = "thread:delegated-task:active";
    delegate(&shell, "former", "never")?;
    shell.force_stop(&json!({"threadId":former}))?;
    assert_eq!(
        shell.thread_projection("parent")?["subagents"][0]["status"],
        "interrupted"
    );

    let binary = home
        .0
        .join(if cfg!(windows) { "codex.exe" } else { "codex" });
    std::fs::File::create(&binary)?;
    shell.start_configured_with_meta(
        Some(binary),
        None,
        Some(home.0.clone()),
        None,
        Default::default(),
        Default::default(),
    )?;
    send(&shell, former, "independent")?;
    delegate(&shell, "active", "never")?;
    let executor = shell.executor().ok_or("missing provider executor")?;
    let child = shell.thread_projection(active)?;
    let delegated = child["runs"][0]["id"]
        .as_str()
        .ok_or("missing delegated run")?;
    assert!(executor.live_driver(former, "run:independent").is_some());
    assert!(executor.live_driver(active, delegated).is_some());

    shell.force_stop(&json!({"threadId":"parent"}))?;
    assert!(executor.live_driver(active, delegated).is_none());
    assert_eq!(
        shell.thread_projection(active)?["runs"][0]["status"],
        "interrupted"
    );
    assert!(executor.live_driver(former, "run:independent").is_some());
    let payload = shell.sqlite().read(|db| {
        Ok(db.query_row(
            "SELECT payload_json FROM orchestration_v2_effect_outbox
             WHERE thread_id='parent' AND effect_type='delegated-tasks.stop'",
            [],
            |row| row.get::<_, String>(0),
        )?)
    })?;
    assert_eq!(
        serde_json::from_str::<Value>(&payload)?["targets"],
        json!([{"child":active,"task":child["runs"][0]["delegatedTaskId"],"run":delegated}])
    );
    Ok(())
}

#[test]
fn failed_delegate_start_queues_the_reserved_wake_exactly_once() -> TestResult {
    let home = Home::new()?;
    let shell = home.parent()?;
    shell.fail_unattached_start.store(true, Ordering::Release);
    delegate(&shell, "failed", "always")?;
    let parent = shell.thread_projection("parent")?;
    let task = &parent["subagents"][0];
    assert_eq!(task["status"], "failed");
    assert_eq!(task["completionDelivery"]["state"], "claimed");
    let run = &parent["runs"][0];
    let delivery = &run["delegatedCompletion"]["delivery"];
    let id = delivery["messageId"]
        .as_str()
        .ok_or("missing reservation")?;
    assert_eq!(parent["runs"][1]["userMessageId"], id);
    assert_eq!(parent["runs"][1]["status"], "queued");
    let wake = parent["messages"]
        .as_array()
        .ok_or("missing messages")?
        .iter()
        .find(|message| message["id"] == id)
        .ok_or("missing wake message")?;
    assert_eq!(
        wake["delegatedCompletion"],
        json!({
            "parentRunId":run["id"],"generation":delivery["generation"],"taskIds":[task["id"]]
        })
    );

    shell.start_reserved_wake("parent", id);
    let replay = shell.thread_projection("parent")?;
    assert_eq!(
        replay["messages"]
            .as_array()
            .ok_or("missing messages")?
            .len(),
        2
    );
    assert_eq!(replay["runs"].as_array().ok_or("missing runs")?.len(), 2);
    Ok(())
}
