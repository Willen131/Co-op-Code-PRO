use super::*;
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{CommandEnvelope, OutboxStatus};
use coop_sqlite::SqliteKernel;
use std::{fs, process::Command};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn git(dir: &Path, args: &[&str]) -> std::io::Result<()> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
fn command(id: &str, restore: bool) -> CommandEnvelope {
    CommandEnvelope {
        command_id: id.into(),
        thread_id: "t".into(),
        occurred_at: "2026-12-01T00:00:00.000Z".into(),
        command: OrchestrationCommand {
            command_type: "checkpoint.rollback".into(),
            fields: json!({"scopeId":"s","checkpointId":"cp","restoreFiles":restore})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        },
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    }
}

#[tokio::test]
async fn restore_is_fenced_by_worktree_ownership_and_command_receipt()
-> Result<(), Box<dyn std::error::Error>> {
    let dir =
        Fixture(std::env::temp_dir().join(format!("rollback-{:032x}", rand::random::<u128>())));
    fs::create_dir_all(&dir.0)?;
    let root = dir.0.join("repo");
    fs::create_dir(&root)?;
    git(&root, &["init", "-b", "main"])?;
    git(&root, &["config", "user.name", "Tester"])?;
    git(&root, &["config", "user.email", "tester@example.com"])?;
    fs::write(root.join("tracked"), "original")?;
    git(&root, &["add", "tracked"])?;
    git(&root, &["commit", "-m", "initial"])?;
    git(&root, &["worktree", "add", "-b", "side", "../side"])?;
    let side = dir.0.join("side");
    let cp = coop_vcs::VcsEngine::new()
        .capture_checkpoint(&side, "s", 0)
        .await?;
    fs::write(side.join("tracked"), "later")?;
    git(&side, &["add", "tracked"])?;
    fs::write(side.join("untracked"), "temporary")?;
    let later = coop_vcs::VcsEngine::new()
        .capture_checkpoint(&side, "s", 1)
        .await?;
    let sink = EventSink::new(Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?));
    let path = side.clone();
    sink.kernel().submit_write(move|tx|{
        let thread=json!({"id":"t","projectId":"p","modelSelection":{"instanceId":"codex"},"worktreePath":path,"activeProviderThreadId":"pt"}).to_string();
        tx.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('t','p','test','codex','full-access','default','pt','now','now',NULL,NULL,?1,'codex')",[&thread])?;
        tx.execute("INSERT INTO orchestration_v2_projection_threads VALUES ('other','p','other','codex','full-access','default',NULL,'now','now',NULL,NULL,?1,'codex')",[&thread])?;
        tx.execute("INSERT INTO orchestration_v2_projection_provider_threads VALUES ('pt','t',NULL,'codex','session','idle',1,1,'now',?1,'codex','codex')",[json!({"id":"pt","status":"idle","providerInstanceId":"codex"}).to_string()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_checkpoint_scopes VALUES ('s','t',NULL,'n',NULL,'pt','thread',0,1,'now',?1)",[json!({"id":"s","cwd":path}).to_string()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_checkpoints VALUES ('cp','t','s',NULL,'n',NULL,0,0,'ready','now',?1)",[json!({"id":"cp","ref":cp.checkpoint_ref}).to_string()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_checkpoints VALUES ('later','t','s','r','n',NULL,1,1,'ready','now',?1)",[json!({"id":"later","runId":"r","nodeId":"n","ref":later.checkpoint_ref}).to_string()])?;
        tx.execute("INSERT INTO orchestration_v2_projection_runs VALUES ('r','t',1,'codex','pt','completed','now','now',?1,'codex')",[json!({"id":"r","rootNodeId":"n","providerThreadId":"pt","providerInstanceId":"codex","status":"completed"}).to_string()])?;
        Ok(())
    })?;
    let profile = programs::Program {
        driver: "codex", path: std::env::current_exe()?, args: vec![], auth_method: None,
        environment: vec![],
    };
    let service = ProviderExecution::configured(sink.clone(), None, None, Default::default(), None,
        programs::Programs::from([("work".into(), profile)]))?;
    let denied = sink
        .decide_and_commit(command("shared", true))
        .err().ok_or("shared worktree accepted")?;
    assert!(denied.to_string().contains("isolated worktree"), "{denied}");
    sink.kernel().submit_write(|tx| {
        tx.execute(
            "DELETE FROM orchestration_v2_projection_threads WHERE thread_id='other'",
            [],
        )?;
        Ok(())
    })?;
    sink.kernel().submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_threads SET provider_instance_id='work',payload_json=json_set(payload_json,'$.modelSelection.instanceId','work') WHERE thread_id='t'",[])?;
        tx.execute("UPDATE orchestration_v2_projection_provider_threads SET provider_instance_id='work',payload_json=json_set(payload_json,'$.providerInstanceId','work') WHERE thread_id='t'",[])?;
        tx.execute("UPDATE orchestration_v2_projection_runs SET provider_instance_id='work',payload_json=json_set(payload_json,'$.providerInstanceId','work') WHERE thread_id='t'",[])?;
        Ok(())
    })?;
    let changed = sink.decide_and_commit(command("changed", true))?;
    assert!(changed.events.iter().all(|row| row.event.base.provider_instance_id.as_deref() == Some("work")));
    sink.kernel().submit_write(|tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads
             SELECT 'new',project_id,title,default_provider,runtime_mode,interaction_mode,NULL,
             created_at,updated_at,NULL,NULL,payload_json,provider_instance_id
             FROM orchestration_v2_projection_threads WHERE thread_id='t'",
            [],
        )?;
        Ok(())
    })?;
    service.submit_rollback(&changed)?;
    service.pool.start();
    service.drain().await?;
    assert_eq!(
        service.pool.store().list_rows()?[0].status,
        OutboxStatus::Failed
    );
    assert_eq!(fs::read_to_string(side.join("tracked"))?, "later");
    assert!(side.join("untracked").exists());
    sink.kernel().submit_write(|tx| {
        let request: String = tx.query_row(
            "SELECT json_extract(payload_json,'$.rollbackFailure.requestId')
            FROM orchestration_v2_projection_threads WHERE thread_id='t'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(request, "changed");
        tx.execute(
            "DELETE FROM orchestration_v2_projection_threads WHERE thread_id='new'",
            [],
        )?;
        Ok(())
    })?;
    let commit = sink.decide_and_commit(command("ok", true))?;
    assert_eq!(fs::read_to_string(side.join("tracked"))?, "later");
    assert!(sink.decide_and_commit(command("second", true)).is_err());
    assert!(!sink.decide_and_commit(command("ok", true))?.committed);
    service.submit_rollback(&commit)?;
    service.drain().await?;
    let rows = service.pool.store().list_rows()?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].status, OutboxStatus::Succeeded);
    assert_eq!(fs::read_to_string(side.join("tracked"))?, "original");
    assert!(!side.join("untracked").exists());
    git(&side, &["diff", "--cached", "--exit-code"])?;
    let state:(String,String)=sink.kernel().read(|db| Ok(db.query_row("SELECT r.status,c.status FROM orchestration_v2_projection_runs r JOIN orchestration_v2_projection_checkpoints c USING(thread_id) WHERE c.checkpoint_id='later'",[],|r|Ok((r.get(0)?,r.get(1)?)))?))?;
    assert_eq!(state, ("rolled_back".into(), "stale".into()));
    assert!(
        coop_vcs::VcsEngine::new()
            .diff_checkpoints(
                &side,
                &coop_vcs::checkpoint_ref_for_scope("s", 0),
                &coop_vcs::checkpoint_ref_for_scope("s", 1)
            )
            .await
            .is_err()
    );
    fs::write(side.join("tracked"), "preserve")?;
    sink.kernel().submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_checkpoints SET status='missing',payload_json=json_set(payload_json,'$.status','missing') WHERE checkpoint_id='cp'",[])?;
        Ok(())
    })?;
    assert!(sink.decide_and_commit(command("missing", true)).is_err());
    let rewind = sink.decide_and_commit(command("rewind", false))?;
    service.submit_rollback(&rewind)?;
    service.drain().await?;
    service.shutdown().await;
    assert_eq!(
        service.pool.store().list_rows()?[2].status,
        OutboxStatus::Succeeded
    );
    assert_eq!(fs::read_to_string(side.join("tracked"))?, "preserve");
    Ok(())
}
