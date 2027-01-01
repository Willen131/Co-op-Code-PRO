use std::{path::PathBuf, sync::Arc};

use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};

use crate::GatewayError;
use crate::projection_sql_history::{
    BoundedQuery, HistoryQuery, load_bounded_thread_snapshot, load_thread_history_page,
};
use crate::ws_rpc_shell_store::ShellStore;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> TestResult<(Home, ShellStore)> {
    let home = Home(std::env::temp_dir().join(format!("queue-{}", crate::random_hex(12))));
    std::fs::create_dir(&home.0)?;
    let db = SqliteKernel::open(&home.0.join("test.sqlite"))?;
    let shell = ShellStore::new(Arc::new(db), home.0.clone());
    shell.allow_unattached_runs();
    shell.dispatch_command(
        &json!({"type":"thread.create","commandId":"create","threadId":"t",
        "projectId":"p","title":"Queue"}),
    )?;
    for id in ["active", "ordinary", "notify"] {
        let mode = if id == "active" {
            "start_immediately"
        } else {
            "queue_after_active"
        };
        shell.dispatch_command(&json!({"type":"message.dispatch","commandId":id,"threadId":"t",
            "messageId":id,"text":format!("body {id}"),"attachments":[],"dispatchMode":{"type":mode}}))?;
    }
    shell.sqlite().submit_write(|tx| {
        tx.execute_batch("UPDATE orchestration_v2_projection_messages
            SET payload_json=json_set(payload_json,'$.notification',json_object('source',json_object('kind','monitor')))
            WHERE message_id='notify';")?;
        Ok(())
    })?;
    Ok((home, shell))
}

fn delegate(shell: &ShellStore) -> TestResult {
    let run = &shell.thread_projection("t")?["runs"][0];
    shell.dispatch_command(&json!({"type":"delegated_task.request","commandId":"async",
        "parentThreadId":"t","parentRunId":run["id"],"parentNodeId":run["rootNodeId"],
        "task":"check","completionWake":"always","modelSelection":{"instanceId":"codex","model":"test"},
        "runtimeMode":"approval-required","interactionMode":"default","createdBy":"agent","creationSource":"mcp"}))?;
    Ok(())
}

fn queue_wake(shell: &ShellStore) -> TestResult<String> {
    delegate(shell)?;
    shell.force_stop(&json!({"threadId":"thread:delegated-task:async"}))?;
    let parent = shell.thread_projection("t")?;
    let id = parent["runs"][0]["delegatedCompletion"]["delivery"]["messageId"]
        .as_str()
        .ok_or("missing wake reservation")?;
    shell.start_reserved_wake("t", id);
    let queued = shell.thread_projection("t")?;
    let wake = queued["runs"]
        .as_array()
        .ok_or("runs")?
        .iter()
        .find(|r| r["userMessageId"] == id && r["status"] == "queued")
        .ok_or("missing queued wake")?;
    Ok(wake["id"].as_str().ok_or("wake run id")?.to_owned())
}

fn cancel(id: &str) -> Value {
    json!({"type":"queued-run.cancel","threadId":"t","runId":id,"commandId":format!("cancel-{id}")})
}

#[test]
fn bounded_queue_keeps_all_loaded_prompts_outside_the_75_item_window() -> TestResult {
    let (_home, shell) = fixture()?;
    queue_wake(&shell)?;
    shell.sqlite().submit_write(|tx| {
        tx.execute_batch("UPDATE orchestration_v2_projection_messages
            SET payload_json=json_set(payload_json,'$.attachments',json_array(json_object('id','file')),
               '$.context',json_object('source','editor')) WHERE message_id='ordinary';
            INSERT INTO orchestration_v2_projection_messages
                (message_id,thread_id,run_id,role,streaming,created_at,updated_at,payload_json)
            VALUES ('reply','t','run:active','assistant',1,'z','z',
                json_object('id','reply','threadId','t','role','assistant','text','response')),
                ('unrelated','t',NULL,'assistant',0,'a','a',json_object('id','unrelated'));
            WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<80)
            INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
            SELECT 'work'||n,'t','run:active',100+n,'reasoning','completed','a',
                json_object('id','work'||n,'threadId','t','runId','run:active','ordinal',100+n,'type','reasoning')
                FROM ids;
            INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
            VALUES ('answer','t','run:active',181,'assistant_message','streaming','z',
                json_object('id','answer','threadId','t','runId','run:active','type','assistant_message',
                    'messageId','reply','ordinal',181,'text','response'));")?;
        Ok(())
    })?;
    let full = shell.thread_projection("t")?;
    let runs = full["runs"].as_array().ok_or("runs")?;
    assert_eq!(runs.len(), 4);
    for compact in [false, true] {
        let query = BoundedQuery {
            compact_turn_items: compact,
            dedupe_bodies: compact,
            ..Default::default()
        };
        let snapshot = load_bounded_thread_snapshot(shell.sqlite(), "t", 0, &query)?;
        let p = &snapshot["projection"];
        let visible = p["visibleTurnItems"].as_array().ok_or("visible")?;
        assert_eq!(visible.len(), 75);
        assert_eq!(visible[0]["sourceItemId"], "work7");
        assert!(visible.iter().all(|r| r["item"]["type"] != "user_message"));
        assert_eq!(
            p["turnItems"].as_array().map(Vec::len),
            Some(if compact { 0 } else { 75 })
        );
        assert_eq!(
            visible[74]["item"]["text"],
            if compact { "" } else { "response" }
        );
        assert_eq!(visible[74]["item"]["textOmitted"] == true, compact);
        assert_eq!(snapshot["turnItemsOmitLocalVisible"] == true, compact);
        let messages = p["messages"].as_array().ok_or("messages")?;
        assert_eq!(messages.len(), 5);
        assert!(
            messages
                .iter()
                .any(|m| m["id"] == "reply" && m["text"] == "response")
        );
        for run in runs {
            let msg = messages
                .iter()
                .find(|m| m["id"] == run["userMessageId"])
                .ok_or("missing user message")?;
            assert_eq!(msg["runId"], run["id"]);
            assert!(
                full["messages"]
                    .as_array()
                    .ok_or("full messages")?
                    .contains(msg)
            );
        }
        assert!(
            messages
                .iter()
                .any(|m| m["delegatedCompletion"].is_object())
        );
        assert!(
            messages
                .iter()
                .any(|m| m["notification"]["source"]["kind"] == "monitor")
        );
        assert!(
            messages
                .iter()
                .any(|m| m["context"]["source"] == "editor" && m["attachments"][0]["id"] == "file")
        );
        let page = load_thread_history_page(
            shell.sqlite(),
            "t",
            0,
            &HistoryQuery {
                cursor: Some(
                    snapshot["historyCursor"]
                        .as_str()
                        .ok_or("cursor")?
                        .to_owned(),
                ),
                ..Default::default()
            },
        )?;
        let older = page["items"].as_array().ok_or("older history")?;
        assert_eq!(older.len(), 8);
        assert!(
            older
                .iter()
                .all(|r| r["item"]["inputIntent"] != "queued_turn")
        );
        assert_eq!(page["items"][0]["item"]["messageId"], "active");
        assert_eq!(page["hasMoreHistory"], false);
    }
    Ok(())
}

#[test]
fn bounded_queue_deduplicates_visible_prompts_and_scopes_hidden_ones_to_the_thread() -> TestResult {
    let (_home, shell) = fixture()?;
    shell.dispatch_command(
        &json!({"type":"queued-run.edit","threadId":"t","commandId":"edit",
        "runId":"run:ordinary","text":"revised"}),
    )?;
    shell.sqlite().submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_messages SET thread_id='other'
            WHERE message_id='notify';",
        )?;
        Ok(())
    })?;
    let snapshot = load_bounded_thread_snapshot(
        shell.sqlite(),
        "t",
        0,
        &BoundedQuery {
            compact_turn_items: true,
            dedupe_bodies: true,
            ..Default::default()
        },
    )?;
    let p = &snapshot["projection"];
    let messages = p["messages"].as_array().ok_or("messages")?;
    assert_eq!(messages.len(), 2);
    assert!(
        messages
            .iter()
            .any(|m| m["id"] == "active" && m["text"] == "body active")
    );
    assert!(
        messages
            .iter()
            .any(|m| m["id"] == "ordinary" && m["text"] == "revised")
    );
    assert_eq!(p["visibleTurnItems"].as_array().map(Vec::len), Some(1));
    assert_eq!(p["visibleTurnItems"][0]["item"]["textOmitted"], true);
    assert_eq!(snapshot["hasMoreHistory"], false);
    Ok(())
}

#[test]
fn cancel_rejects_both_automatic_deliveries_but_allows_disposal_and_user_cancel() -> TestResult {
    let (_home, shell) = fixture()?;
    let wake = queue_wake(&shell)?;
    let before = shell.current_sequence();
    for id in ["run:notify", &wake] {
        let result = shell.dispatch_command(&cancel(id));
        assert!(
            matches!(&result,Err(GatewayError::BadRequest{reason}) if reason.contains("automatic delivery cannot be changed")),
            "{result:?}"
        );
    }
    assert_eq!(shell.current_sequence(), before);
    let user = cancel("run:ordinary");
    let receipt = shell.dispatch_command(&user)?;
    assert_eq!(shell.dispatch_command(&user)?, receipt);
    shell.dispatch_command(
        &json!({"type":"delegated_task.completion-delivery.dispose","parentThreadId":"t",
        "taskId":"node:delegated-task:async","commandId":"discard-wake"}),
    )?;
    let p = shell.thread_projection("t")?;
    assert_eq!(p["runs"][1]["status"], "cancelled");
    assert_eq!(p["runs"][2]["status"], "queued");
    assert_eq!(p["runs"][3]["status"], "cancelled");
    Ok(())
}

#[test]
fn delegated_cancel_can_stop_an_ordinary_queue_on_a_read_only_child() -> TestResult {
    let (_home, shell) = fixture()?;
    delegate(&shell)?;
    let child = "thread:delegated-task:async";
    let task = "node:delegated-task:async";
    shell.dispatch_command(
        &json!({"type":"message.dispatch","commandId":"child-followup",
        "threadId":child,"messageId":"followup","text":"next","attachments":[],
        "dispatchMode":{"type":"queue_after_active"}}),
    )?;
    shell.sqlite().submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads
            SET payload_json=json_set(payload_json,'$.tags',json_array('coop:read-only'))
            WHERE thread_id=?1",
            [child],
        )?;
        tx.execute(
            "UPDATE orchestration_v2_projection_runs
            SET payload_json=json_set(payload_json,'$.delegatedTaskId',?1)
            WHERE run_id='run:child-followup'",
            [task],
        )?;
        Ok(())
    })?;
    let fields = json!({"runId":"run:child-followup","taskId":task,"parentThreadId":"t","reason":"superseded"});
    let mut forged = fields.clone();
    forged["type"] = json!("queued-run.cancel");
    forged["threadId"] = json!(child);
    forged["commandId"] = json!("task-cancel:forged");
    assert!(shell.dispatch_command(&forged).is_err());
    let command = coop_contracts::OrchestrationCommand {
        command_type: "queued-run.cancel".into(),
        fields: serde_json::from_value(fields)?,
    };
    // Exercise the writer independently of the gateway's field allowlist.
    let sink = coop_server_runtime::event_sink::EventSink::new(Arc::clone(shell.sqlite()));
    let untrusted = coop_orchestrator::CommandEnvelope {
        command_id: "task-cancel:untrusted".into(),
        thread_id: child.into(),
        command: command.clone(),
        occurred_at: "2026-12-29T00:00:00Z".into(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    };
    assert!(matches!(
        sink.decide_and_commit(untrusted),
        Err(coop_sqlite::SqliteError::WriteRejected { reason })
            if reason == "unverified delegated cancellation"
    ));
    assert!(shell.cancel_delegated_run("t", child, "task-cancel:verified".into(), command)?);
    let p = shell.thread_projection(child)?;
    assert_eq!(p["runs"][1]["status"], "cancelled");
    assert_eq!(p["runs"][1]["reason"], "superseded");
    Ok(())
}

#[test]
fn cancel_rejects_read_only_archived_and_broken_message_links() -> TestResult {
    let (_home, shell) = fixture()?;
    let command = cancel("run:ordinary");
    let seq = shell.current_sequence();
    for (sql, expected) in [
        ("UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,'$.tags',json_array('read-only'))",
          "read-only thread"),
        ("UPDATE orchestration_v2_projection_threads SET archived_at='2026-01-01T00:00:00Z',payload_json=json_set(payload_json,'$.tags',json_array())",
          "thread is archived"),
        ("UPDATE orchestration_v2_projection_threads SET archived_at=NULL;
          UPDATE orchestration_v2_projection_messages SET thread_id='other' WHERE message_id='ordinary'",
          "missing queued message"),
        ("UPDATE orchestration_v2_projection_messages SET thread_id='t',run_id='run:notify' WHERE message_id='ordinary'",
          "missing queued message"),
        ("DELETE FROM orchestration_v2_projection_messages WHERE message_id='ordinary'",
          "missing queued message"),
    ] {
        shell.sqlite().submit_write(move |tx| {
            tx.execute_batch(sql)?;
            Ok(())
        })?;
        let result = shell.dispatch_command(&command);
        assert!(matches!(&result, Err(GatewayError::BadRequest { reason }) if reason.contains(expected)),
            "{expected}: {result:?}");
        assert_eq!(shell.current_sequence(), seq);
    }
    assert_eq!(shell.thread_projection("t")?["runs"][1]["status"], "queued");
    Ok(())
}
