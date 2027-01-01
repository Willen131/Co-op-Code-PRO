use std::{path::PathBuf, process::Command, sync::Arc};

use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_server_runtime::{EventSink, delegation_limit_message};
use coop_sqlite::{SqliteError, SqliteKernel};
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn command(id: &str, kind: &str, fields: Value) -> TestResult<CommandEnvelope> {
    Ok(CommandEnvelope {
        command_id: id.into(),
        thread_id: "parent".into(),
        command: OrchestrationCommand {
            command_type: kind.into(),
            fields: serde_json::from_value(fields)?,
        },
        occurred_at: "2026-12-01T00:00:00Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })
}

#[test]
fn active_children_obey_the_per_thread_limit() -> TestResult {
    // Each process reads its own configuration without mutating the test runner's environment.
    const EXPECTED: &str = "COOP_TEST_EXPECTED_DELEGATION_LIMIT";
    const SETTING: &str = "COOP_MAX_ACTIVE_DELEGATED_TASKS_PER_THREAD";
    let Ok(expected) = std::env::var(EXPECTED) else {
        for (setting, expected) in [(None, "16"), (Some("12"), "12")] {
            let mut child = Command::new(std::env::current_exe()?);
            child
                .args(["--exact", "active_children_obey_the_per_thread_limit"])
                .env(EXPECTED, expected)
                .env_remove(SETTING);
            if let Some(value) = setting {
                child.env(SETTING, value);
            }
            assert!(child.status()?.success(), "expected limit {expected}");
        }
        return Ok(());
    };
    let limit: usize = expected.parse()?;
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&root)?;
    let dir = root.join(format!("delegation-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&dir)?;
    let fixture = Fixture(dir);
    let kernel = Arc::new(SqliteKernel::open(&fixture.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(command(
        "init",
        "thread.create",
        json!({
            "projectId":"project","title":"parent","providerInstanceId":"codex",
            "runtimeMode":"full-access","interactionMode":"default"
        }),
    )?)?;
    let model = json!({"instanceId":"codex","model":"gpt-5.4"});
    sink.decide_and_commit(command(
        "start",
        "message.dispatch",
        json!({
            "messageId":"hello","text":"delegate","attachments":[],
            "modelSelection":model,"dispatchMode":{"type":"start_immediately"}
        }),
    )?)?;
    let request = |id: &str| {
        command(
            id,
            "delegated_task.request",
            json!({
                "parentRunId":"run:start","parentNodeId":"node:start","task":"check",
                "modelSelection":model,"runtimeMode":"full-access","interactionMode":"default"
            }),
        )
    };
    for n in 0..limit {
        let result = sink.decide_and_commit(request(&format!("child{n}"))?)?;
        assert!(result.committed);
    }
    let message = format!(
        "Limit of {limit} active delegated tasks. Wait for completion or cancel a task first."
    );
    let check = |id: &str| kernel.read(|db| delegation_limit_message(db, id));
    assert_eq!(check("other")?, None);
    assert_eq!(check("parent")?.as_deref(), Some(message.as_str()));
    assert_eq!(
        sink.decide_and_commit(request("overflow")?),
        Err(SqliteError::WriteRejected {
            reason: message.clone()
        })
    );
    sink.decide_and_commit(command(
        "stop",
        "subagent.stop",
        json!({"runId":"run:start","subagentId":"node:delegated-task:child0"}),
    )?)?;
    assert_eq!(check("parent")?, None);
    assert!(sink.decide_and_commit(request("replacement")?)?.committed);
    assert_eq!(check("parent")?, Some(message));
    Ok(())
}
