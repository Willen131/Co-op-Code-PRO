use super::*;
use crate::provider_execution::{
    ProviderExecution,
    tests::{TestResult, dispatch, review_fixture},
};
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{ClaimPlanOptions, CommandEnvelope};
use std::path::PathBuf;

#[test]
fn permission_diagnostics_only_include_known_kinds() {
    assert_eq!(
        option_kinds(&[
            json!({"kind":"secret-agent-payload","optionId":"token"}),
            json!({"kind":"allow_always"}),
            json!({"kind":"allow_always"}),
            json!({}),
        ]),
        ["unknown", "allow_always", "missing"]
    );
}

#[test]
fn only_unambiguous_one_time_grants_are_eligible() {
    assert_eq!(
        once(&[json!({"kind":"allow_once","optionId":"a"})]),
        Some("a")
    );
    assert_eq!(once(&[json!({"kind":"allow_always","optionId":"a"})]), None);
    assert_eq!(
        once(&[
            json!({"kind":"allow_once","optionId":"a"}),
            json!({"kind":"reject_once","optionId":"a"})
        ]),
        None
    );
    assert_eq!(
        once(&[
            json!({"kind":"allow_once","optionId":"a"}),
            json!({"kind":"allow_once","optionId":"b"})
        ]),
        None
    );
}

#[test]
fn read_only_checks_tool_and_arguments_independently_of_mcp_names() {
    for kind in ["read", "search", "think"] {
        let read = json!({"kind":kind, "rawInput":{"path":"notes.txt"},
            "content":[{"type":"content","content":{"type":"text","text":"preview"}}]});
        assert!(read_only_request(&read));
        for key in [
            "COMMAND",
            "cmd",
            "ARGS",
            "ARgv",
            "script",
            "Shell",
            "patch",
            "Diff",
            "Execute",
            "edIts",
            "CommandLine",
            "command_line",
            "Overwrite",
            "WRITE",
            "new_string",
            "old_string",
            "newString",
            "OldString",
            "content",
        ] {
            for top in [true, false] {
                let mut tool = read.clone();
                let source = if top {
                    &mut tool
                } else {
                    &mut tool["rawInput"]
                };
                source[key] = json!("payload");
                assert!(!read_only_request(&tool), "{kind} {key} top={top}");
            }
        }
    }
    for tool in [
        json!({"kind":"read","content":[{"type":"DiFf","path":"a","newText":"b"}]}),
        json!({"kind":"search","content":[{"type":"terminal","terminalId":"1"}]}),
        json!({"kind":"read","rawInput":{"input":[{"WRITE":true}]}}),
        json!({"kind":"think","rawInput":"opaque"}),
        json!({"kind":"other","title":"mcp__coop-code__read","rawInput":{"name":"read"}}),
        json!({"kind":"execute","title":"mcp__coop-code__search"}),
    ] {
        assert!(!read_only_request(&tool));
    }
}

#[test]
fn permission_ids_follow_the_advertised_scope_and_denial_kind() -> TestResult {
    let mut options = [
        json!({"kind":"allow_once","optionId":"a"}),
        json!({"kind":"allow_always","optionId":"b"}),
        json!({"kind":"reject_once","optionId":"r"}),
    ];
    let grants = Grants::offered(&options, false).ok_or("missing choices")?;
    assert_eq!(grants.selected(Some("accept")), Some("a"));
    assert_eq!(grants.selected(Some("acceptAlways")), Some("b"));
    assert_eq!(grants.selected(Some("decline")), Some("r"));
    assert_eq!(grants.selected(Some("cancel")), None);
    assert_eq!(
        Grants::offered(&options, true)
            .ok_or("missing choices")?
            .decisions(),
        ONCE
    );
    options[1]["scope"] = json!("session");
    let grants = Grants::offered(&options, false).ok_or("missing session option")?;
    assert_eq!(grants.decisions(), SESSION);
    assert_eq!(grants.selected(Some("acceptForSession")), Some("b"));
    Ok(())
}

#[test]
fn only_the_offered_scope_and_owning_reviewer_can_grant_access() -> TestResult {
    assert_eq!(
        approval_options(SESSION)?,
        [
            json!({"decision":"cancel","label":"Cancel"}),
            json!({"decision":"decline","label":"Decline"}),
            json!({"decision":"acceptForSession","label":"Always allow this session"}),
            json!({"decision":"accept","label":"Allow once"}),
        ]
    );
    let mut resolved = json!({"kind":"permission","nodeId":"approval","responseCapability":{"type":"local_approval"},
        "resolvedBy":"parent_agent","parentReview":{"parentThreadId":"owner","status":"reviewing"},
        "decision":"accept"});
    let check = |p: &Value, parent| resolved_decision(p, "approval", parent, SESSION);
    assert_eq!(check(&resolved, Some("owner")).as_deref(), Some("accept"));
    assert_eq!(check(&resolved, Some("other")), None);
    assert_eq!(check(&resolved, None), None);
    assert_eq!(
        resolved_decision(&resolved, "root", Some("owner"), ONCE),
        None
    );
    resolved["decision"] = json!("acceptForSession");
    assert_eq!(check(&resolved, Some("owner")), None);
    resolved["resolvedBy"] = json!("user");
    assert_eq!(check(&resolved, None).as_deref(), Some("acceptForSession"));
    assert_eq!(resolved_decision(&resolved, "approval", None, ONCE), None);
    Ok(())
}

fn permission_job(
    dir: &std::path::Path,
    sink: &crate::EventSink,
) -> TestResult<(ProviderExecution, Job, EffectExecutionContext)> {
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    exec.refresh_programs(
        [(
            "kiro-work".into(),
            Program {
                driver: "kiro",
                path: dir.join("unused"),
                args: vec![],
                auth_method: None,
                environment: vec![],
            },
        )]
        .into(),
    );
    let mut commit = dispatch(sink, "t", "kiro-work")?;
    for event in &mut commit.events {
        if event.event.event_type == "run.created" {
            event.event.payload["modelSelection"]["options"] =
                json!([{"id":"effort","value":"high"}]);
        }
    }
    exec.submit(&commit, dir)?;
    let store = exec.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_900_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let mut job = exec
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?
        .for_recovery(String::new());
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    job.access.mode = RuntimeMode::FullAccess;
    job.access.read_only = true;
    Ok((exec, job, ctx))
}

#[tokio::test]
async fn custom_profile_grants_only_a_single_verified_skill_read() -> TestResult {
    let (dir, sink) = review_fixture()?;
    let (_exec, mut job, ctx) = permission_job(&dir.0, &sink)?;
    let workspace = dir.0.join("workspace");
    let profile = dir.0.join("kiro-work");
    let skill = profile.join("skills/docs");
    std::fs::create_dir_all(&skill)?;
    std::fs::create_dir(&workspace)?;
    let manifest = skill.join("SKILL.md");
    std::fs::write(&manifest, "instructions")?;
    job.cwd = workspace.canonicalize()?.to_string_lossy().into_owned();
    job.access.mode = RuntimeMode::AutoAcceptEdits;
    let mut turn = Turn::new(&sink, &ctx, &job);
    turn.thread_id = Some("active".into());
    let params = json!({"sessionId":"active",
        "toolCall":{"toolCallId":"doc","title":"Read skill","kind":"read",
            "rawInput":{"arguments":[{"skillPath":manifest}]}},
        "options":[{"kind":"allow_always","optionId":"always"},
            {"kind":"allow_once","optionId":"once"},{"kind":"reject_once","optionId":"no"}]});
    for (home, decision) in [
        (None, "no"),
        (Some(profile.canonicalize()?), "once"),
        (None, "no"),
    ] {
        *turn.acp_instance_home() = home;
        assert_eq!(
            respond(&job, &mut turn, "kiro", &params).await?,
            json!({"outcome":{"outcome":"selected","optionId":decision}})
        );
        assert!(turn.pending_approval.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn policy_denials_reply_once_before_stopping_retries_and_reset_after_a_grant() -> TestResult {
    let (dir, sink) = review_fixture()?;
    let (_exec, job, ctx) = permission_job(&dir.0, &sink)?;
    let cancelled = acp::build_permission_response(None, &[]);
    let mut denied = json!({"sessionId":"active","toolCall":{"toolCallId":"tool","kind":"edit","title":"Edit file"}});
    denied["options"] = json!([
        {"optionId":"yes","kind":"allow_once"},
        {"optionId":"never","kind":"reject_always"},
        {"optionId":"no","kind":"reject_once"}
    ]);
    let rejected = json!({"outcome":{"outcome":"selected","optionId":"no"}});
    {
        let mut turn = Turn::new(&sink, &ctx, &job);
        turn.thread_id = Some("active".into());
        for (path, value) in [
            ("sessionId", json!("foreign")),
            ("toolCallId", json!("foreign")),
            ("_meta", json!({"tool_call_id":"other"})),
            (
                "toolCall",
                json!({"toolCallId":"","kind":"edit","title":"Edit"}),
            ),
            ("toolCall", json!({"toolCallId":"tool","title":""})),
            (
                "toolCall",
                json!({"toolCallId":"tool","title":"Edit","sessionId":"foreign"}),
            ),
            (
                "options",
                json!([{"optionId":"r","kind":"reject_once"},{"optionId":"r","kind":"allow_once"}]),
            ),
        ] {
            let mut malformed = denied.clone();
            malformed[path] = value;
            assert_eq!(
                respond(&job, &mut turn, "kiro", &malformed).await?,
                cancelled
            );
        }
        job.cancel.send_replace(true);
        assert_eq!(respond(&job, &mut turn, "kiro", &denied).await?, cancelled);
        job.cancel.send_replace(false);
        assert!(!turn.had_policy_denial());
        for retry in 1..=3 {
            denied["toolCall"]["toolCallId"] = json!(format!("new-{retry}"));
            assert_eq!(respond(&job, &mut turn, "kiro", &denied).await?, rejected);
            let result = turn.check_policy_denials();
            if retry < 3 {
                result?;
            } else {
                assert!(matches!(result, Err(ProviderExecError::Failed(_))));
            }
        }
    }
    {
        let mut turn = Turn::new(&sink, &ctx, &job);
        turn.thread_id = Some("active".into());
        let mut ambiguous = denied.clone();
        for options in [
            json!([{"kind":"reject_always","optionId":"never"}]),
            json!([{"kind":"reject_once","optionId":"no"},{"kind":"reject_once","optionId":"other"}]),
        ] {
            ambiguous["options"] = options;
            assert_eq!(
                respond(&job, &mut turn, "kiro", &ambiguous).await?,
                cancelled
            );
        }
        assert!(turn.had_policy_denial());
        turn.check_policy_denials()?;
    }
    {
        let mut turn = Turn::new(&sink, &ctx, &job);
        turn.thread_id = Some("active".into());
        let mut disguised = denied.clone();
        disguised["toolCall"]["kind"] = json!("read");
        disguised["toolCall"]["rawInput"] = json!({"COMMAND_LINE":"payload"});
        for _ in 0..2 {
            assert_eq!(
                respond(&job, &mut turn, "kiro", &disguised).await?,
                rejected
            );
        }
        let mut safe = disguised.clone();
        safe["toolCall"]["rawInput"] = json!({"path":"notes.txt"});
        assert_eq!(
            respond(&job, &mut turn, "kiro", &safe).await?,
            json!({"outcome":{"outcome":"selected","optionId":"yes"}})
        );
        assert_eq!(
            respond(&job, &mut turn, "kiro", &disguised).await?,
            rejected
        );
        turn.check_policy_denials()?;
    }
    Ok(())
}

#[tokio::test]
async fn acp_checks_owner_and_read_only_before_custom_choices_then_consumes_exactly_once()
-> TestResult {
    let (dir, sink) = review_fixture()?;
    let (_exec, mut job, ctx) = permission_job(&dir.0, &sink)?;
    let mut params = json!({"sessionId":"active","toolCall":{"toolCallId":"tool","kind":"edit","title":"Edit file"},
        "options":[{"optionId":" safe:A ","kind":"custom","name":"Option A"},{"optionId":"B","kind":"custom","name":"Option B"}]});
    let cancelled = acp::build_permission_response(None, &[]);
    {
        let mut turn = Turn::new(&sink, &ctx, &job);
        turn.thread_id = Some("active".into());
        assert_eq!(respond(&job, &mut turn, "kiro", &params).await?, cancelled);
        for raw in [json!({"command":"echo test"}), json!({"patch":"edit"})] {
            let mut disguised = params.clone();
            disguised["toolCall"]["kind"] = json!("read");
            disguised["toolCall"]["rawInput"] = raw;
            disguised["options"] = json!([{"kind":"allow_once","optionId":"yes"}]);
            assert_eq!(
                respond(&job, &mut turn, "kiro", &disguised).await?,
                cancelled
            );
        }
        assert!(!turn.has_meaningful_progress());
    }
    job.access.read_only = false;
    let mut turn = Turn::new(&sink, &ctx, &job);
    turn.thread_id = Some("foreign".into());
    assert_eq!(respond(&job, &mut turn, "kiro", &params).await?, cancelled);
    turn.thread_id = Some("active".into());
    params["options"][1]["optionId"] = json!(" safe:A ");
    assert_eq!(respond(&job, &mut turn, "kiro", &params).await?, cancelled);
    assert!(!turn.has_meaningful_progress());
    params["options"][1]["optionId"] = json!("B");
    turn.turn_id = Some("turn".into());
    turn.publish("running", None).await?;
    let mut rx = sink.subscribe_thread("t");
    let prompt = async {
        let reply = respond(&job, &mut turn, "kiro", &params).await?;
        assert_eq!(
            reply,
            json!({"outcome":{"outcome":"selected","optionId":" safe:A "}})
        );
        let mut named = params.clone();
        named["options"][0]["kind"] = json!("allow_once");
        named["options"][1]["kind"] = json!("allow_once");
        assert_eq!(respond(&job, &mut turn, "kiro", &named).await?, cancelled);
        assert!(turn.pending_approval.is_none());
        TestResult::Ok(())
    };
    let reply = async {
        for dismiss in [false, true] {
            let item = loop {
                let event = rx.recv().await?;
                if event.event.event_type == "turn-item.updated"
                    && event.event.payload["type"] == "user_input_request"
                    && event.event.payload["status"] == "waiting"
                {
                    assert_eq!(
                        event.event.base.provider_instance_id.as_deref(),
                        Some("kiro-work")
                    );
                    assert_eq!(event.event.base.driver.as_deref(), Some("kiro"));
                    break event.event.payload.clone();
                }
            };
            let question = &item["questions"][0];
            assert_eq!(question["allowCustomAnswer"], false);
            assert_eq!(question["options"][0]["value"], " safe:A ");
            let mut fields = json!({"requestId":item["requestId"]});
            let kind = if dismiss {
                "thread.user-input.dismiss"
            } else {
                fields["answers"] = json!({"optionId":" safe:A "});
                "runtime-request.respond"
            };
            sink.decide_and_commit(CommandEnvelope {
                command_id: kind.into(),
                thread_id: "t".into(),
                occurred_at: "2026-12-01T01:02:04.000Z".into(),
                command: OrchestrationCommand {
                    command_type: kind.into(),
                    fields: serde_json::from_value(fields)?,
                },
                existing_receipt: None,
                parent_read_only: false,
                max_runtime_mode_ceiling: None,
            })?;
        }
        TestResult::Ok(())
    };
    timeout(Duration::from_secs(15), async {
        tokio::try_join!(prompt, reply)
    })
    .await??;
    let counts: (i64,i64) = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT count(*), sum(json_extract(payload_json,'$.decision')='cancel')
         FROM orchestration_v2_effect_outbox WHERE thread_id='t' AND effect_type='runtime-request.respond'
         AND status='succeeded' AND attempt_count=1", [], |r|Ok((r.get(0)?,r.get(1)?)))?))?;
    assert_eq!(counts, (2, 1));
    Ok(())
}
