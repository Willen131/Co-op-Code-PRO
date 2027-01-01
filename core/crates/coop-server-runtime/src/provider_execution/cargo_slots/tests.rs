use super::*;
use crate::provider_execution::{
    ProviderExecution,
    tests::{TestResult, dispatch, fixture},
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
};

#[tokio::test]
async fn managed_jobs_share_a_bounded_pool_across_worktrees_and_recovery() -> TestResult {
    let (home, sink) = fixture()?;
    let project = home.0.join("project");
    fs::create_dir(&project)?;
    let project_key = hash(&project).ok_or("missing project key")?;
    let pool = home.0.join(CACHE).join(project_key);
    sink.kernel().submit_write(move |db| {
        db.execute(
            "INSERT INTO projection_projects (project_id,title,workspace_root,scripts_json,created_at,updated_at)
             VALUES ('project','test',?1,'[]','now','now')",
            [project.to_str()])?;
        Ok(())
    })?;
    let service = ProviderExecution::new(sink.clone(), std::env::current_exe()?)?;
    let meta = ProgramMeta {
        cargo_slots: Some(Pools::new(&home.0, &Value::Null)),
        ..Default::default()
    };
    let program = Program {
        driver: "codex",
        path: std::env::current_exe()?,
        args: vec![],
        auth_method: None,
        environment: vec![],
    };
    for (index, driver) in ["codex", "claudeAgent", "pi", "opencode", "cursor"]
        .into_iter()
        .enumerate()
    {
        let name = format!("thread-{index}");
        let cwd = home.0.join("worktrees/project").join(&name);
        fs::create_dir_all(&cwd)?;
        let commit = dispatch(&sink, &name, "codex")?;
        service.submit(&commit, &cwd)?;
        let job = service
            .jobs
            .lock()
            .values()
            .find(|j| j.thread == name)
            .cloned()
            .ok_or("missing job")?;
        sink.kernel().submit_write(move |db| {
            db.execute("UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,'$.worktreePath',?1)
                WHERE thread_id=?2", (cwd.to_str(), name))?;
            Ok(())
        })?;
        let mut local = Program {
            driver,
            ..program.clone()
        };
        let mut explicit = local.clone();
        explicit
            .environment
            .push(("cargo_target_dir".into(), "custom".into()));
        inject(&sink, &job, &mut explicit, &meta).await;
        assert_eq!(explicit.environment.len(), 1);
        assert_eq!(explicit.environment[0].1, "custom");
        let mut external = Program {
            driver: "opencode",
            ..program.clone()
        };
        let remote = ProgramMeta {
            server_url: Some("https://example.invalid".into()),
            ..meta.clone()
        };
        inject(&sink, &job, &mut external, &remote).await;
        assert!(external.environment.is_empty());
        assert!(job.launch.cargo_slot.get().is_none());
        inject(&sink, &job, &mut local, &meta).await;
        let mut retry = program.clone();
        inject(&sink, &job.for_recovery(String::new()), &mut retry, &meta).await;
        assert_eq!(retry.environment, local.environment);
        if index == SLOTS {
            assert!(local.environment.is_empty());
        } else {
            let slot = pool.join(format!("slot-{index}"));
            assert_eq!(local.environment[0].0, TARGET);
            assert_eq!(
                Path::new(&local.environment[0].1).canonicalize()?,
                slot.canonicalize()?
            );
            assert!(lease(&slot.canonicalize()?).is_err());
        }
    }
    assert_eq!(fs::read_dir(&pool)?.count(), SLOTS);
    service
        .jobs
        .lock()
        .retain(|_, job| job.thread != "thread-0");
    let slot = pool.join("slot-0").canonicalize()?;
    assert!(lease(&slot).is_ok());
    Ok(())
}

#[test]
#[cfg(unix)]
fn releasing_a_slot_does_not_wait_for_a_forked_descriptor_to_close() -> TestResult {
    let (home, _sink) = fixture()?;
    let dir = home.0.canonicalize()?.join("slot-0");
    let owner = lease(&dir)?;
    // dup and fork reference the same open file description. Holding the
    // duplicate removes the scheduling race with a concurrent child's exec.
    let inherited = owner._lock.try_clone()?;
    assert!(lease(&dir).is_err());
    drop(owner);
    let next = lease(&dir)?;
    drop(inherited);
    assert!(lease(&dir).is_err());
    drop(next);
    lease(&dir)?;
    Ok(())
}

#[test]
fn live_grandchild_does_not_hold_the_slot_open() -> TestResult {
    const STAGE: &str = "SLOT_TEST_STAGE";
    let spawn = |stage: &str| -> TestResult<Command> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args([
            "--exact",
            "provider_execution::cargo_slots::tests::live_grandchild_does_not_hold_the_slot_open",
            "--nocapture",
        ])
        .env(STAGE, stage);
        Ok(cmd)
    };
    match std::env::var(STAGE).as_deref() {
        Ok("grandchild") => {
            let path = std::env::var_os(TARGET).ok_or("missing target")?;
            assert!(lease(Path::new(&path)).is_err());
            println!("grandchild ready");
            std::io::stdout().flush()?;
            std::io::stdin().read_exact(&mut [0])?;
            return Ok(());
        }
        Ok("child") => {
            assert!(spawn("grandchild")?.status()?.success());
            return Ok(());
        }
        _ => {}
    }
    let (home, _sink) = fixture()?;
    let dir = home.0.canonicalize()?.join("slot-0");
    let lease_guard = lease(&dir)?;
    let mut child = spawn("child")?
        .env(TARGET, &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let output = BufReader::new(child.stdout.take().ok_or("missing stdout")?);
    let mut lines = output.lines();
    let ready = lines
        .by_ref()
        .any(|line| line.is_ok_and(|s| s.contains("grandchild ready")));
    drop(lease_guard);
    let reused = lease(&dir);
    child.stdin.take().ok_or("missing stdin")?.write_all(b"x")?;
    for line in lines {
        line?;
    }
    assert!(child.wait()?.success());
    assert!(ready);
    reused?;
    Ok(())
}
