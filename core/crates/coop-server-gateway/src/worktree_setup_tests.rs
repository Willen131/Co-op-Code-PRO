use super::*;
use std::{fs, net::TcpListener};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn prepared() -> TestResult<(Home, Arc<ShellStore>, String)> {
    let path = std::env::temp_dir().join(format!("setup-test-{}", crate::auth::random_hex(12)));
    fs::create_dir(&path)?;
    let home = Home(path);
    let db = Arc::new(SqliteKernel::open(&home.0.join("test.sqlite"))?);
    let root = home.0.to_string_lossy().into_owned();
    db.submit_write(move |tx| {
        tx.execute("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
                    VALUES ('p','test',?1,'[]','now','now')", [root])?;
        Ok(())
    })?;
    let shell = Arc::new(ShellStore::new(db.clone(), home.0.clone()));
    shell.dispatch_command(&json!({
        "type":"thread.create","threadId":"t","projectId":"p","commandId":"create"
    }))?;
    shell.dispatch_command(&json!({
        "type":"message.dispatch","threadId":"t","commandId":crate::auth::random_hex(12),
        "messageId":"m","text":"test","attachments":[],
        "dispatchMode":{"type":"defer_start","workspaceStrategy":{
            "type":"worktree","baseRef":"main","branch":"topic"
        }}
    }))?;
    let (initial, id) = snapshot(&db, "t")?;
    assert_eq!(initial.get("setupScript"), Some(&Value::Null));
    Ok((home, shell, id.ok_or("missing preparation")?))
}

fn cancel(shell: &Arc<ShellStore>) -> TestResult<bool> {
    let WsRpcOutcome::Unary(reply) =
        dispatch("worktreeSetup.cancel", &json!({"threadId":"t"}), shell)?
    else {
        return Err("missing cancellation result".into());
    };
    Ok(reply["cancelled"]
        .as_bool()
        .ok_or("invalid cancellation result")?)
}

#[tokio::test]
async fn cancellation_before_registration_prevents_start() -> TestResult {
    let (_home, shell, id) = prepared()?;
    assert!(cancel(&shell)?);
    assert!(SetupRun::begin(&shell, "t", &id)?.is_none());
    assert!(!cancel(&shell)?);
    Ok(())
}

const HELPER: &str = "COOP_TEST_WORKTREE_SETUP_ROLE";

#[test]
fn guarded_setup_tree_fixture() -> TestResult {
    match std::env::var(HELPER).as_deref() {
        Ok("parent") => {
            let status = coop_process_guard::silent_command(std::env::current_exe()?)
                .args(["guarded_setup_tree_fixture", "--nocapture"])
                .env(HELPER, "descendant")
                .status()?;
            assert!(status.success());
        }
        Ok("descendant") => {
            let listener = TcpListener::bind(("127.0.0.1", 0))?;
            println!("\nready={}", listener.local_addr()?);
            let _ = listener.accept()?;
        }
        _ => {}
    }
    Ok(())
}

#[tokio::test]
async fn cancel_after_exit_keeps_final_output_and_rejects_release() -> TestResult {
    let (home, shell, id) = prepared()?;
    let run = SetupRun::begin(&shell, "t", &id)?.ok_or("missing run")?;
    checked_out(&id, "worktree", false, true, true);
    #[cfg(windows)]
    let (program, args) = ("cmd.exe", vec!["/D", "/S", "/C", "echo done"]);
    #[cfg(not(windows))]
    let (program, args) = ("/bin/sh", vec!["-c", "echo done"]);
    let spec = SpawnSpec {
        program: program.into(),
        args: args.into_iter().map(Into::into).collect(),
        cwd: Some(home.0.clone()),
        env_clear: false,
        envs: Vec::new(),
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    };
    start_script(spec, Some(&run), "Install")?.await?;
    assert!(cancel(&shell)?);
    assert!(run.while_active(|| ()).is_none());
    let (value, _) = snapshot(shell.sqlite(), "t")?;
    assert_eq!(value["phase"], "cancelled");
    assert_eq!(value["setupScript"], "Install");
    assert_eq!(value["stages"][3]["tail"], json!(["done"]));
    Ok(())
}

#[tokio::test]
async fn cancel_drains_descendants_and_unpolled_scripts_before_reply() -> TestResult {
    let (home, shell, id) = prepared()?;
    let run = SetupRun::begin(&shell, "t", &id)?.ok_or("missing run")?;
    checked_out(&id, "worktree", true, false, true);
    let spec = SpawnSpec {
        program: std::env::current_exe()?,
        args: vec!["guarded_setup_tree_fixture".into(), "--nocapture".into()],
        cwd: Some(home.0.clone()),
        env_clear: false,
        envs: vec![(HELPER.into(), "parent".into())],
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    };
    let mut events = OUTPUT.subscribe();
    let task = start_script(spec.clone(), Some(&run), " Dependencies ")?;
    let handle = tokio::spawn(task.clone());
    let address = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if events.recv().await? != id {
                continue;
            }
            let (value, _) = snapshot(shell.sqlite(), "t")?;
            assert_eq!(value["setupScript"], "Dependencies");
            let tail = value["stages"][3]["tail"]
                .as_array()
                .ok_or("missing tail")?;
            if let Some(addr) = tail.iter().find_map(|s| s.as_str()?.strip_prefix("ready=")) {
                break Ok::<_, Box<dyn std::error::Error>>(addr.to_owned());
            }
        }
    })
    .await??;
    assert!(TcpListener::bind(&address).is_err());
    let pending = start_script(spec.clone(), Some(&run), "")?;
    for text in ["one", "two", "three", "four", "five"] {
        line(&id, text);
    }
    assert!(cancel(&shell)?);
    let _rebound = TcpListener::bind(address)?;
    assert_eq!(task.peek(), Some(&Err(CANCELLED)));
    assert_eq!(pending.peek(), Some(&Err(CANCELLED)));
    assert_eq!(handle.await?, Err(CANCELLED));
    assert!(matches!(
        start_script(spec, Some(&run), "late"),
        Err(CANCELLED)
    ));
    let (value, active) = snapshot(shell.sqlite(), "t")?;
    assert!(active.is_none());
    assert_eq!(value["phase"], "cancelled");
    assert_eq!(value["setupScript"], "Setup script 2");
    assert_eq!(value["stages"][3]["id"], "setup-script");
    assert_eq!(
        value["stages"][3]["tail"],
        json!(["two", "three", "four", "five"])
    );
    assert!(!cancel(&shell)?);
    Ok(())
}

#[test]
fn stage3_tail_retains_last_four_bounded_lines() -> Result<(), &'static str> {
    let id = crate::auth::random_hex(12);
    checked_out(&id, "worktree", true, false, true);
    for value in ["1", "2", "3", "4", "5"] {
        line(&id, value);
    }
    line(&id, &"x".repeat(500));
    let runs = PROGRESS.lock();
    let (_, progress) = runs
        .iter()
        .find(|(key, _)| key == &id)
        .ok_or("missing run")?;
    assert_eq!(progress.tail.len(), 4);
    assert_eq!(progress.tail.front().map(String::as_str), Some("3"));
    assert_eq!(progress.tail.back().map(String::len), Some(400));
    Ok(())
}
