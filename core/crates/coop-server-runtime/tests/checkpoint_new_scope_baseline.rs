//! Real Git integration tests for new-scope checkpoint baselines on worktree switch,
//! rollback preservation of prior runs, and housekeeping stale-capture guards.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use coop_contracts::{EventBase, OrchestrationCommand, OrchestrationDomainEvent};
use coop_orchestrator::{CommandEnvelope, OutboxDecision, OutboxEffectType, OutboxStatus};
use coop_server_runtime::provider_execution::programs::{Program, Programs};
use coop_server_runtime::{CommitCommandInput, EventSink, OutboxStore, ProviderExecution};
use coop_sqlite::SqliteKernel;
use coop_vcs::{VcsEngine, checkpoint_ref_for_scope};
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> TestResult<Self> {
        let path = std::env::temp_dir().join(format!(
            "coop-cp-scope-{prefix}-{:032x}",
            rand::random::<u128>()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) -> TestResult {
    let output = Command::new("git").current_dir(dir).args(args).output()?;
    if !output.status.success() {
        return Err(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}

fn env_cmd(id: &str, tid: &str, ty: &str, fields: Value, at: &str) -> CommandEnvelope {
    CommandEnvelope {
        command_id: id.into(),
        thread_id: tid.into(),
        command: OrchestrationCommand {
            command_type: ty.into(),
            fields: fields.as_object().cloned().unwrap_or_default(),
        },
        occurred_at: at.into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    }
}

const MOCK_CODEX_SRC: &str = r##"
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};

fn emit(out: &mut io::Stdout, s: &str) {
    let _ = writeln!(out, "{s}");
    let _ = out.flush();
}

fn json_str(line: &str, key: &str) -> Option<String> {
    let rest = line.split(&format!("\"{key}\":\"")).nth(1)?;
    let (mut out, mut esc) = (String::new(), false);
    for ch in rest.chars() {
        if esc {
            out.push(ch);
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn main() {
    let stdin = io::stdin();
    let mut out = io::stdout();
    let cwd = std::env::current_dir().unwrap_or_default();
    let tag = cwd.file_name().and_then(|n| n.to_str()).unwrap_or("wt1");
    let mut tid = String::new();
    for line in stdin.lock().lines().flatten() {
        if line.contains("\"initialize\"") {
            emit(&mut out, r#"{"id":1,"result":{}}"#);
        } else if line.contains("\"thread/start\"") {
            tid = format!("codex-{tag}");
            emit(&mut out, &format!(r#"{{"id":2,"result":{{"thread":{{"id":"{tid}"}}}}}}"#));
        } else if line.contains("\"thread/resume\"") {
            tid = json_str(&line, "threadId").unwrap_or_else(|| format!("codex-{tag}"));
            emit(&mut out, &format!(r#"{{"id":2,"result":{{"thread":{{"id":"{tid}"}}}}}}"#));
        } else if line.contains("\"turn/start\"") {
            let turn_id = if tag == "wt2" { "turn-2" } else { "turn-1" };
            let _ = fs::write(cwd.join("tracked.txt"), format!("{tag}-edited"));
            let _ = fs::write(cwd.join(format!("{tag}_new.txt")), format!("{tag}-untracked"));
            emit(&mut out, &format!(r#"{{"id":3,"result":{{"turn":{{"id":"{turn_id}"}}}}}}"#));
            emit(&mut out, &format!(r#"{{"method":"item/completed","params":{{"threadId":"{tid}","turnId":"{turn_id}","item":{{"id":"m-{turn_id}","type":"agentMessage","text":"done-{turn_id}"}}}}}}"#));
            emit(&mut out, &format!(r#"{{"method":"turn/completed","params":{{"threadId":"{tid}","turn":{{"id":"{turn_id}","status":"completed"}}}}}}"#));
        } else if line.contains("\"thread/turns/list\"") {
            emit(&mut out, r#"{"id":3,"result":{"data":[{"id":"turn-2"}],"nextCursor":null}}"#);
        } else if line.contains("\"thread/revert\"") {
            let before = json_str(&line, "beforeTurnId").unwrap_or_default();
            if let Ok(path) = std::env::var("COOP_MOCK_LOG")
                && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path)
            {
                let _ = writeln!(f, "revert:{tid}:{before}");
            }
            emit(&mut out, &format!(r#"{{"id":4,"result":{{"thread":{{"id":"{tid}"}}}}}}"#));
        }
    }
}
"##;

fn compile_mock_codex(dir: &Path) -> TestResult<PathBuf> {
    let src = dir.join("mock_codex.rs");
    let bin = dir.join(format!("codex{}", std::env::consts::EXE_SUFFIX));
    fs::write(&src, MOCK_CODEX_SRC)?;
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let out = Command::new(rustc)
        .current_dir(dir)
        .args(["--edition", "2024"])
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()?;
    if !out.status.success() {
        return Err(format!(
            "rustc mock_codex failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(bin)
}

#[tokio::test]
async fn second_turn_worktree_switch_captures_new_scope_baseline_and_rolls_back_cleanly() -> TestResult {
    let dir = TempDir::new("wt-switch")?;
    let repo = dir.0.join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["config", "user.name", "Tester"])?;
    git(&repo, &["config", "user.email", "tester@example.com"])?;
    fs::write(repo.join("tracked.txt"), "original")?;
    git(&repo, &["add", "tracked.txt"])?;
    git(&repo, &["commit", "-m", "initial"])?;
    git(&repo, &["worktree", "add", "-b", "branch-1", "../wt1"])?;
    git(&repo, &["worktree", "add", "-b", "branch-2", "../wt2"])?;
    let wt1 = dir.0.join("wt1");
    let wt2 = dir.0.join("wt2");
    let log = dir.0.join("codex-rewind.log");
    let codex_bin = compile_mock_codex(&dir.0)?;

    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let repo_root = repo.to_string_lossy().into_owned();
    kernel.submit_write(move |tx| {
        tx.execute(
            "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
             VALUES('p1','test',?1,'[]','2026-12-01T00:00:00.000Z','2026-12-01T00:00:00.000Z')",
            [repo_root],
        )?;
        Ok(())
    })?;
    let programs = Programs::from([(
        "codex".into(),
        Program {
            driver: "codex",
            path: codex_bin.clone(),
            args: vec![],
            auth_method: None,
            environment: vec![("COOP_MOCK_LOG".into(), log.to_string_lossy().into_owned())],
        },
    )]);
    let service = ProviderExecution::start_configured(
        sink.clone(),
        Some(codex_bin),
        None,
        Default::default(),
        None,
        programs,
    )?;

    let model = json!({"instanceId":"codex","model":"gpt-5.4","options":[]});
    sink.decide_and_commit(env_cmd(
        "c-create",
        "t-wt",
        "thread.create",
        json!({
            "projectId":"p1","title":"worktree-switch","providerInstanceId":"codex",
            "modelSelection":model,"runtimeMode":"full-access","interactionMode":"default",
            "worktreePath":wt1,"branch":"branch-1"
        }),
        "2026-12-01T00:00:00.000Z",
    ))?;

    // The first baseline precedes all app runs, so its appRunOrdinal is null.
    let t1 = sink.decide_and_commit(env_cmd(
        "c-t1",
        "t-wt",
        "message.dispatch",
        json!({"messageId":"m1","text":"turn 1","attachments":[],"modelSelection":model,"dispatchMode":{"type":"start_immediately"}}),
        "2026-12-01T00:00:01.000Z",
    ))?;
    service.submit(&t1, &wt1)?;
    service.drain().await?;
    assert_eq!(fs::read_to_string(wt1.join("tracked.txt"))?, "wt1-edited");
    assert_eq!(fs::read_to_string(wt1.join("wt1_new.txt"))?, "wt1-untracked");
    let wt1_str = wt1.to_string_lossy().into_owned();
    let scope1: String = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT scope_id FROM orchestration_v2_projection_checkpoint_scopes
             WHERE thread_id='t-wt' AND kind='root_run' AND json_extract(payload_json,'$.cwd')=?1",
            [wt1_str.as_str()],
            |r| r.get(0),
        )?)
    })?;

    let baseline: String = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT payload_json FROM orchestration_v2_projection_checkpoints
             WHERE scope_id=?1 AND ordinal_within_scope=0 AND app_run_ordinal IS NULL",
            [&scope1],
            |r| r.get(0),
        )?)
    })?;
    let baseline: serde_json::Value = serde_json::from_str(&baseline)?;
    assert_eq!(baseline.get("appRunOrdinal"), Some(&serde_json::Value::Null));
    assert_eq!(baseline["files"], json!([]));
    assert_eq!(baseline["ref"], checkpoint_ref_for_scope(&scope1, 0));

    // Switch the thread to isolated worktree wt2 before Turn 2.
    sink.decide_and_commit(env_cmd(
        "c-switch",
        "t-wt",
        "thread.metadata.update",
        json!({"worktreePath":wt2,"branch":"branch-2"}),
        "2026-12-01T00:00:02.000Z",
    ))?;

    // Turn 2 enters a new scope for wt2; prepare must capture scope2:0 (appRunOrdinal=1) pre-write.
    let t2 = sink.decide_and_commit(env_cmd(
        "c-t2",
        "t-wt",
        "message.dispatch",
        json!({"messageId":"m2","text":"turn 2","attachments":[],"modelSelection":model,"dispatchMode":{"type":"start_immediately"}}),
        "2026-12-01T00:00:03.000Z",
    ))?;
    service.submit(&t2, &wt2)?;
    service.drain().await?;
    assert_eq!(fs::read_to_string(wt2.join("tracked.txt"))?, "wt2-edited");
    assert_eq!(fs::read_to_string(wt2.join("wt2_new.txt"))?, "wt2-untracked");

    let wt2_str = wt2.to_string_lossy().into_owned();
    let scope2: String = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT scope_id FROM orchestration_v2_projection_checkpoint_scopes
             WHERE thread_id='t-wt' AND kind='root_run' AND json_extract(payload_json,'$.cwd')=?1",
            [wt2_str.as_str()],
            |r| r.get(0),
        )?)
    })?;
    assert_ne!(scope2, scope1);

    let baseline_id = format!("checkpoint:{scope2}:0");
    let baseline: (i64, i64, Option<String>, String) = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT ordinal_within_scope, app_run_ordinal, run_id, status
             FROM orchestration_v2_projection_checkpoints
             WHERE thread_id='t-wt' AND checkpoint_id=?1",
            [baseline_id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?)
    })?;
    assert_eq!(baseline, (0, 1, None, "ready".into()));

    let vcs = VcsEngine::new();
    let diff = vcs
        .diff_checkpoints(
            &wt2,
            &checkpoint_ref_for_scope(&scope2, 0),
            &checkpoint_ref_for_scope(&scope2, 2),
        )
        .await?;
    assert!(diff.files.iter().any(|f| f.path == "tracked.txt"));
    assert!(diff.files.iter().any(|f| f.path == "wt2_new.txt"));

    // Roll back to wt2's 0-ordinal baseline: wt2 restores pre-Turn-2 state while Turn 1 is preserved.
    let rb = sink.decide_and_commit(env_cmd(
        "c-rb",
        "t-wt",
        "checkpoint.rollback",
        json!({"scopeId":scope2,"checkpointId":baseline_id,"restoreFiles":true}),
        "2026-12-01T00:00:04.000Z",
    ))?;
    service.submit_rollback(&rb)?;
    service.drain().await?;
    service.shutdown().await;

    let rb_rows: Vec<OutboxStatus> = OutboxStore::new(Arc::clone(&kernel))
        .list_rows()?
        .into_iter()
        .filter(|r| r.effect_type == OutboxEffectType::ProviderThreadRollback)
        .map(|r| r.status)
        .collect();
    assert_eq!(rb_rows, vec![OutboxStatus::Succeeded]);
    assert_eq!(fs::read_to_string(wt2.join("tracked.txt"))?, "original");
    assert!(!wt2.join("wt2_new.txt").exists());
    git(&wt2, &["diff", "--cached", "--exit-code"])?;
    assert_eq!(fs::read_to_string(wt1.join("tracked.txt"))?, "wt1-edited");
    assert_eq!(fs::read_to_string(wt1.join("wt1_new.txt"))?, "wt1-untracked");

    let run_states: Vec<(i64, String)> = kernel.read(|db| {
        let mut stmt = db.prepare(
            "SELECT ordinal, status FROM orchestration_v2_projection_runs
             WHERE thread_id='t-wt' ORDER BY ordinal",
        )?;
        Ok(stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?)
    })?;
    assert_eq!(
        run_states,
        vec![(1, "completed".into()), (2, "rolled_back".into())]
    );
    let last_run_ordinal: Option<i64> = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT pt.last_run_ordinal FROM orchestration_v2_projection_threads t
             JOIN orchestration_v2_projection_provider_threads pt
               ON pt.thread_id=t.thread_id AND pt.provider_thread_id=t.active_provider_thread_id
             WHERE t.thread_id='t-wt'",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(last_run_ordinal, Some(1));

    let scope2_statuses: Vec<(i64, i64, String)> = kernel.read(|db| {
        let mut stmt = db.prepare(
            "SELECT ordinal_within_scope, app_run_ordinal, status
             FROM orchestration_v2_projection_checkpoints
             WHERE thread_id='t-wt' AND scope_id=?1 ORDER BY ordinal_within_scope",
        )?;
        Ok(stmt
            .query_map([scope2.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?)
    })?;
    assert_eq!(
        scope2_statuses,
        vec![(0, 1, "ready".into()), (2, 2, "stale".into())]
    );
    assert!(
        vcs.diff_checkpoints(
            &wt2,
            &checkpoint_ref_for_scope(&scope2, 0),
            &checkpoint_ref_for_scope(&scope2, 2),
        )
        .await
        .is_err()
    );
    assert_eq!(fs::read_to_string(&log)?.trim(), "revert:codex-wt2:turn-2");
    Ok(())
}

#[tokio::test]
async fn housekeeping_checkpoint_capture_skips_when_newer_turn_started() -> TestResult {
    let dir = TempDir::new("stale-guard")?;
    let repo = dir.0.join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["config", "user.name", "Tester"])?;
    git(&repo, &["config", "user.email", "tester@example.com"])?;
    fs::write(repo.join("tracked.txt"), "base")?;
    git(&repo, &["add", "tracked.txt"])?;
    git(&repo, &["commit", "-m", "initial"])?;

    let kernel = Arc::new(SqliteKernel::open(&dir.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let model = json!({"instanceId":"codex","model":"gpt-5.4","options":[]});
    sink.decide_and_commit(env_cmd(
        "c-g-create",
        "t-guard",
        "thread.create",
        json!({"projectId":"p1","title":"guard","providerInstanceId":"codex","modelSelection":model,"runtimeMode":"full-access","interactionMode":"default"}),
        "2026-12-01T00:00:00.000Z",
    ))?;
    sink.decide_and_commit(env_cmd(
        "c-g-r1",
        "t-guard",
        "message.dispatch",
        json!({"messageId":"m1","text":"turn 1","attachments":[],"modelSelection":model,"dispatchMode":{"type":"start_immediately"}}),
        "2026-12-01T00:00:01.000Z",
    ))?;
    kernel.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs
             SET status='completed', completed_at='2026-12-01T00:00:02.000Z',
                 payload_json=json_set(payload_json,'$.status','completed','$.completedAt','2026-12-01T00:00:02.000Z')
             WHERE run_id='run:c-g-r1'",
            [],
        )?;
        tx.execute(
            "UPDATE orchestration_v2_effect_outbox SET status='succeeded'
             WHERE thread_id='t-guard' AND effect_type='provider-turn.start'",
            [],
        )?;
        Ok(())
    })?;
    // Turn 2 is already starting on the primary lane before Turn 1's housekeeping capture runs.
    sink.decide_and_commit(env_cmd(
        "c-g-r2",
        "t-guard",
        "message.dispatch",
        json!({"messageId":"m2","text":"turn 2","attachments":[],"modelSelection":model,"dispatchMode":{"type":"start_immediately"}}),
        "2026-12-01T00:00:03.000Z",
    ))?;
    fs::write(repo.join("dirty_from_turn2.txt"), "turn2")?;

    let service = ProviderExecution::start_configured(
        sink.clone(),
        None,
        None,
        Default::default(),
        None,
        Programs::new(),
    )?;
    let now = "2026-12-01T00:00:04.000Z";
    sink.commit_command(CommitCommandInput {
        command_id: "c-g-cap".into(),
        command_type: "provider.event".into(),
        actor_kind: "provider".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: "t-guard".into(),
        occurred_at: now.into(),
        events: vec![OrchestrationDomainEvent {
            base: EventBase {
                id: "evt:checkpoint-scope.created:scope-guard".into(),
                thread_id: "t-guard".into(),
                run_id: Some("run:c-g-r1".into()),
                node_id: Some("node:c-g-r1".into()),
                driver: Some("codex".into()),
                provider_instance_id: Some("codex".into()),
                raw_event_id: None,
                occurred_at: now.into(),
            },
            event_type: "checkpoint-scope.created".into(),
            payload: json!({
                "id":"scope-guard","threadId":"t-guard","nodeId":"node:c-g-r1","runId":"run:c-g-r1",
                "providerThreadId":"provider-thread:c-g-r1","parentScopeId":null,"kind":"root_run",
                "ordinalWithinParent":0,"advancesAppRunCount":true,"cwd":repo,"createdAt":now
            }),
        }],
        effects: vec![OutboxDecision {
            effect_id: "capture:scope-guard:1".into(),
            thread_id: "t-guard".into(),
            effect_type: OutboxEffectType::CheckpointCapture,
            payload: json!({"type":"checkpoint.capture","scopeId":"scope-guard","runId":"run:c-g-r1","ordinal":1}),
        }],
        cancel_outbox: None,
        barrier_threads: vec![],
    })
    .await?;

    service.drain().await?;
    service.shutdown().await;

    let cap_statuses: Vec<OutboxStatus> = OutboxStore::new(Arc::clone(&kernel))
        .list_rows()?
        .into_iter()
        .filter(|r| r.effect_type == OutboxEffectType::CheckpointCapture)
        .map(|r| r.status)
        .collect();
    assert_eq!(cap_statuses, vec![OutboxStatus::Succeeded]);
    let cp_count: i64 = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT count(*) FROM orchestration_v2_projection_checkpoints
             WHERE thread_id='t-guard' AND scope_id='scope-guard' AND ordinal_within_scope=1",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(cp_count, 0);
    assert!(
        VcsEngine::new()
            .diff_checkpoints(
                &repo,
                &checkpoint_ref_for_scope("scope-guard", 1),
                &checkpoint_ref_for_scope("scope-guard", 1),
            )
            .await
            .is_err()
    );
    Ok(())
}
