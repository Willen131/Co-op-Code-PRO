use super::*;
use crate::{CommitCommandResult, EventSink};
use coop_contracts::OrchestrationCommand;
use coop_sqlite::SqliteKernel;
use std::{fs, path::PathBuf, sync::Arc};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Home(PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> TestResult<(Home, EventSink)> {
    let home =
        Home(std::env::temp_dir().join(format!("coop-preset-{:032x}", rand::random::<u128>())));
    fs::create_dir(&home.0)?;
    let db = SqliteKernel::open(&home.0.join("isolated.sqlite"))?;
    Ok((home, EventSink::new(Arc::new(db))))
}

fn send(sink: &EventSink, id: &str, ty: &str, fields: Value) -> TestResult<CommitCommandResult> {
    Ok(sink.decide_and_commit(CommandEnvelope {
        command_id: id.to_owned(),
        thread_id: "p".to_owned(),
        command: OrchestrationCommand {
            command_type: ty.to_owned(),
            fields: serde_json::from_value(fields)?,
        },
        occurred_at: "2026-12-01T00:00:00Z".to_owned(),
        existing_receipt: None,
        max_runtime_mode_ceiling: None,
        parent_read_only: false,
    })?)
}

fn event<'a>(commit: &'a CommitCommandResult, kind: &str) -> TestResult<&'a Value> {
    commit
        .events
        .iter()
        .find(|ev| ev.event.event_type == kind)
        .map(|ev| &ev.event.payload)
        .ok_or_else(|| format!("missing {kind}").into())
}

fn start() -> Value {
    json!({"projectId":"proj","title":"parent","providerInstanceId":"codex",
        "runtimeMode":"full-access","interactionMode":"default",
        "modelSelection":{"instanceId":"codex","model":"main"},
        "initialMessage":{"messageId":"origin","text":"initial","attachments":[],
            "dispatchMode":{"type":"start_immediately"}}})
}

#[test]
fn direct_followup_cannot_silently_discard_a_trusted_preset() -> TestResult {
    let (_home, sink) = fixture()?;
    let mut thread = start();
    thread["initialMessage"]["runId"] = json!("direct-run:test");
    send(&sink, "start", "thread.create", thread)?;
    let ordinary = json!({"messageId":"follow","text":"continue","attachments":[],
        "dispatchMode":{"type":"queue_after_active"}});
    for (key, value) in [
        ("presetId", json!("audit")),
        ("presetReadOnly", json!(false)),
        ("presetBudget", json!({"maxToolCalls":1})),
        ("presetPrewarmToolGroups", json!(["browser"])),
        ("presetRuntimeModeCeiling", json!("approval-required")),
        ("presetInteractionModeCeiling", json!("plan")),
    ] {
        let mut msg = ordinary.clone();
        msg[key] = value;
        let reason = send(&sink, key, "message.dispatch", msg)
            .err()
            .ok_or("discarded a preset")?
            .to_string();
        assert!(
            reason.contains("Direct sessions cannot apply a preset"),
            "{reason}"
        );
    }
    let follow = send(&sink, "ordinary", "message.dispatch", ordinary)?;
    assert_eq!(
        event(&follow, "message.updated")?["runId"],
        "direct-run:test"
    );
    Ok(())
}

fn delegate() -> Value {
    json!({"parentRunId":"run:start","parentNodeId":"node:start","task":"inspect",
        "runtimeMode":"approval-required","interactionMode":"default","approvalDelegation":"parent",
        "modelSelection":{"instanceId":"codex","model":"main"},
        "presetId":"audit","presetBudget":{"maxToolCalls":3},
        "presetPrewarmToolGroups":["browser"]})
}

#[test]
fn read_only_parent_and_read_only_preset_both_confine_delegation() -> TestResult {
    for inherited in [true, false] {
        let (_home, sink) = fixture()?;
        let mut parent = start();
        let mut tags = json!([
            "team",
            "coop:preset:old",
            "coop:relay-root:a",
            "coop:max-tools:3",
            "coop:tool-budget-wrap",
            "coop:quota-fallback",
            "coop:quota-fallback:2",
            "coop:model-fallback-notice:1",
            "coop:delegated-attachment:a",
            "coop:vision-offloaded-msg:1",
            "coop:silent-on-pass"
        ]);
        if inherited {
            tags.as_array_mut()
                .ok_or("missing tags")?
                .push(json!("read-only"));
        }
        parent["tags"] = tags;
        send(&sink, "start", "thread.create", parent)?;
        let mut fields = delegate();
        fields["presetReadOnly"] = json!(!inherited);
        fields["workspaceStrategy"] = json!({"type":"worktree"});
        let commit = send(&sink, "audit", "delegated_task.request", fields)?;
        let child = event(&commit, "thread.created")?;
        let mut expected = vec!["team"];
        if inherited {
            expected.push("read-only");
        }
        expected.extend(["coop:preset:audit", "coop:read-only"]);
        assert_eq!(child["tags"], json!(expected));
        assert_eq!(child["title"], "inspect");
        assert_eq!(child["runtimeMode"], "approval-required");
        assert_eq!(child["interactionMode"], "plan");
        assert_eq!(
            event(&commit, "subagent.updated")?["approvalDelegation"],
            "user"
        );
        let run = event(&commit, "run.created")?;
        assert_eq!(run["status"], "starting");
        assert_eq!(run["presetId"], "audit");
        assert_eq!(run["presetBudget"]["maxToolCalls"], 3);
        assert_eq!(run["presetReadOnly"], true);
        assert!(run.get("presetPrewarmToolGroups").is_none());
        assert_eq!(
            event(&commit, "message.updated")?["text"],
            format!("{READ_ONLY_SUBAGENT_BRIEFING_GUARD}\n\ninspect")
        );
    }
    Ok(())
}

#[test]
fn plan_delegation_requires_user_approval_and_explicit_read_only_full_access_fails() -> TestResult {
    let (_home, sink) = fixture()?;
    send(&sink, "start", "thread.create", start())?;
    let mut fields = delegate();
    fields["interactionMode"] = json!("plan");
    let commit = send(&sink, "plan", "delegated_task.request", fields.clone())?;
    assert_eq!(
        event(&commit, "subagent.updated")?["approvalDelegation"],
        "user"
    );
    fields["presetReadOnly"] = json!(true);
    fields["runtimeMode"] = json!("full-access");
    let err = send(&sink, "invalid", "delegated_task.request", fields)
        .err()
        .ok_or("accepted full access")?;
    assert!(
        err.to_string()
            .contains(&format_readonly_full_access_rejection(Some("audit")))
    );
    Ok(())
}

#[test]
fn scheduled_followup_checks_modes_at_commit_and_keeps_limits_without_a_preset() -> TestResult {
    let (_home, sink) = fixture()?;
    let mut thread = start();
    thread["runtimeMode"] = json!("approval-required");
    send(&sink, "start", "thread.create", thread)?;
    let msg = json!({
        "messageId": "scheduled", "text": "Check changes", "attachments": [],
        "scheduledTaskId": "nightly", "createdBy": "system", "creationSource": "server",
        "dispatchMode": {"type":"queue_after_active"},
        "presetRuntimeModeCeiling": "approval-required", "presetInteractionModeCeiling": "default"
    });
    for (field, value) in [
        ("presetRuntimeModeCeiling", json!("auto")),
        ("presetInteractionModeCeiling", json!("plan")),
        ("presetRuntimeModeCeiling", Value::Null),
    ] {
        let mut stale = msg.clone();
        stale[field] = value;
        let error = send(&sink, "submit", "message.dispatch", stale)
            .err()
            .ok_or("stale task was accepted")?;
        assert!(
            error
                .to_string()
                .contains("destination thread permission mode changed")
        );
    }
    let commit = send(&sink, "submit", "message.dispatch", msg)?;
    let queued = event(&commit, "run.created")?;
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["presetRuntimeModeCeiling"], "approval-required");
    assert_eq!(queued["presetInteractionModeCeiling"], "default");
    assert!(queued.get("presetId").is_none());
    Ok(())
}

#[test]
fn bound_presets_never_promote_a_writable_thread_or_stick_to_later_runs() -> TestResult {
    let (_home, sink) = fixture()?;
    let mut thread = start();
    thread["presetId"] = json!("start");
    thread["presetBudget"] = json!({"maxToolCalls":7});
    thread["presetPrewarmToolGroups"] = json!(["browser"]);
    let launch = send(&sink, "start", "thread.create", thread)?;
    let created = event(&launch, "thread.created")?;
    assert_eq!(created["tags"], json!(["coop:preset:start"]));
    assert!(created.get("presetBudget").is_none());
    let run = event(&launch, "run.created")?;
    assert_eq!(run["presetBudget"]["maxToolCalls"], 7);
    assert_eq!(run["presetPrewarmToolGroups"], json!(["browser"]));
    assert_eq!(run["presetRuntimeModeCeiling"], "full-access");
    assert_eq!(run["presetInteractionModeCeiling"], "default");
    let mut msg = json!({"messageId":"bound","text":"continue","attachments":[],
        "dispatchMode":{"type":"queue_after_active"},"presetReadOnly":true,
        "presetId":"other","presetBudget":{"maxToolCalls":2}});
    assert!(send(&sink, "reject", "message.dispatch", msg.clone()).is_err());
    msg["presetReadOnly"] = json!(false);
    msg["presetRuntimeModeCeiling"] = json!("auto");
    msg["presetInteractionModeCeiling"] = json!("plan");
    let follow = send(&sink, "bound", "message.dispatch", msg)?;
    let run = event(&follow, "run.created")?;
    assert_eq!(run["presetId"], "other");
    assert_eq!(run["presetRuntimeModeCeiling"], "auto");
    assert_eq!(run["presetInteractionModeCeiling"], "plan");
    assert_eq!(run["presetBudget"]["maxToolCalls"], 2);
    let next = send(
        &sink,
        "next",
        "message.dispatch",
        json!({
            "messageId":"next","text":"ordinary","attachments":[],
            "dispatchMode":{"type":"queue_after_active"}
        }),
    )?;
    let run = event(&next, "run.created")?;
    for field in [
        "presetId",
        "presetBudget",
        "presetPrewarmToolGroups",
        "presetRuntimeModeCeiling",
        "presetInteractionModeCeiling",
    ] {
        assert!(run.get(field).is_none(), "{field}");
    }
    Ok(())
}

#[test]
fn trusted_read_only_followup_keeps_the_bound_sandbox() -> TestResult {
    let (_home, sink) = fixture()?;
    let mut thread = start();
    thread["runtimeMode"] = json!("approval-required");
    thread["presetId"] = json!("audit");
    thread["presetReadOnly"] = json!(true);
    let launch = send(&sink, "start", "thread.create", thread)?;
    let created = event(&launch, "thread.created")?;
    assert_eq!(
        created["tags"],
        json!(["coop:preset:audit", "coop:read-only"])
    );
    assert_eq!(created["interactionMode"], "plan");
    let msg = json!({"messageId":"follow","text":"follow up","attachments":[],
        "dispatchMode":{"type":"queue_after_active"}});
    assert!(send(&sink, "denied", "message.dispatch", msg.clone()).is_err());
    let mut trusted = msg;
    trusted["presetId"] = json!("audit");
    trusted["presetReadOnly"] = json!(true);
    trusted["presetBudget"] = json!({"maxToolCalls":2});
    let follow = send(&sink, "follow", "message.dispatch", trusted)?;
    let run = event(&follow, "run.created")?;
    assert_eq!(run["presetReadOnly"], true);
    assert_eq!(run["presetBudget"]["maxToolCalls"], 2);
    assert_eq!(
        event(&follow, "message.updated")?["text"],
        format!("{READ_ONLY_SUBAGENT_BRIEFING_GUARD}\n\nfollow up")
    );
    for (id, tag) in [
        ("unlock", "coop:read-only"),
        ("overwrite", "coop:preset:other"),
    ] {
        assert!(
            send(
                &sink,
                id,
                "thread.tag.set",
                json!({"tag":tag,"tagged":id=="overwrite"})
            )
            .is_err()
        );
    }
    Ok(())
}
