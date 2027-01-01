//! Exercise Muse wire and lifecycle invariants without a live host.
//! Drive timeout boundaries through explicit instants.

use super::{
    MuseDriver, MuseLaunchSpec, MuseSessionMachine as Session, MuseSessionState as State,
    msp_codec::{self, Outbound},
};
use coop_primitives::{RuntimeMode, ThreadId, TurnId};
use coop_provider_core::{
    ProviderAdapterEvent as Event, ProviderDriver, ProviderTurnRequest, TurnTerminalSuccessStatus,
};
use serde_json::{Value, json};
use std::time::Duration;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn request() -> Result<ProviderTurnRequest> {
    Ok(ProviderTurnRequest {
        thread_id: ThreadId::new("thread")?,
        turn_id: TurnId::new("t")?,
        model: "test".into(),
        prompt: "line\nnext".into(),
        cwd: Some("root".into()),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: Default::default(),
        read_only: false,
        mcp_endpoint: None,
        mcp_auth_token: None,
        options: Default::default(),
    })
}

fn ack(session: &mut Session, call: &Outbound, result: Value) -> Result {
    let response = json!({"id":call.frame["id"],"result":result});
    session.handle_frame(session.host_epoch(), &response)?;
    Ok(())
}

fn opened() -> Result<Session> {
    let mut session = Session::new();
    let init = session.initialize(false)?;
    let output = session.handle_frame(
        0,
        &json!({"id":init.frame["id"],
        "result":{"schema":{"version":1,"fingerprint":"future"},"grantedCapabilities":[]}}),
    )?;
    assert_eq!(
        output.outbound,
        [json!({"jsonrpc":"2.0","method":"initialized"})]
    );
    let mut req = request()?;
    req.mcp_endpoint = Some("test".into());
    assert!(session.start_session("s", "open", &req).is_err());
    req.mcp_endpoint = None;
    let open = session.start_session("s", "open", &req)?;
    assert_eq!(open.frame["params"]["approvalMode"], "allowAll");
    assert_eq!(open.max_attempts, 1);
    assert!(session.start_turn(&req).is_err());
    ack(&mut session, &open, json!({"session":{"sessionId":"s"}}))?;
    Ok(session)
}

fn running() -> Result<Session> {
    let mut session = opened()?;
    let start = session.start_turn(&request()?)?;
    assert_eq!(start.frame["params"]["commandId"], "t");
    assert_eq!(start.frame["params"]["ifBusy"], "queue");
    assert_eq!(session.state(), State::Waiting);
    let line = msp_codec::encode_line(&start.frame)?;
    assert_eq!(line.lines().count(), 1);
    assert_eq!(msp_codec::decode_line(&line)?, start.frame);
    session.handle_frame(
        0,
        &json!({"method":"turn/started","params":{"sessionId":"s","turnId":"t"}}),
    )?;
    ack(&mut session, &start, json!({"turnId":"t"}))?;
    assert_eq!(session.state(), State::Running);
    Ok(session)
}

#[test]
fn read_only_launch_and_handshake_override_full_access() -> Result {
    let launch = MuseLaunchSpec::new("fixture.exe", RuntimeMode::FullAccess, true, false)?;
    assert_eq!(
        launch.args,
        [
            "serve",
            "--disable-shell",
            "--disable-write",
            "--no-session-log"
        ]
    );
    assert_eq!(launch.shutdown_timeout, Duration::from_secs(10));
    let command = launch.command();
    assert!(
        command
            .get_envs()
            .any(|(key, val)| key == "META_API_KEY" && val.is_none())
    );
    assert!(
        command
            .get_envs()
            .any(|(key, val)| key == "MUSE_NO_AUTO_UPDATE" && val == Some("1".as_ref()))
    );
    let mut session = Session::new();
    let init = session.initialize(true)?;
    assert_eq!(init.timeout, Duration::from_secs(20));
    assert_eq!(
        init.frame["params"]["capabilities"]["requestedCapabilities"],
        json!([])
    );
    assert!(ack(&mut session, &init, json!({"schema":{"version":"1"}})).is_err());
    assert_eq!(session.state(), State::Error);
    Ok(())
}

#[test]
fn reverse_requests_are_not_notifications() -> Result {
    let mut session = opened()?;
    for method in ["userInput/request", "approval/request", "unknown"] {
        let output = session.handle_frame(0, &json!({"id":"x","method":method}))?;
        assert!(output.events.is_empty());
        assert_eq!(output.outbound[0]["id"], "x");
        if method == "unknown" {
            assert_eq!(output.outbound[0]["error"]["code"], -32601);
        } else {
            assert_eq!(output.outbound[0]["result"], json!({}));
        }
    }
    Ok(())
}

#[test]
fn snapshots_reject_old_revisions_and_deltas_match_only_in_progress_items() -> Result {
    let mut session = running()?;
    let snapshot = |revision, status| {
        json!({"method":"item/updated","params":{"sessionId":"s",
        "item":{"itemId":"i","kind":"agentMessage","revision":revision,"status":status,"text":"a"}}})
    };
    let delta = |field| json!({"method":"item/delta","params":{"sessionId":"s","itemId":"i","delta":"b","field":field}});
    assert!(session.handle_frame(0, &delta("text"))?.events.is_empty());
    session.handle_frame(0, &snapshot(2, "inProgress"))?;
    for field in ["text", "visibleOutput", "output", "summary.99", "summary.0"] {
        session.handle_frame(0, &delta(field))?;
    }
    for old in [
        snapshot(2, "completed"),
        snapshot(1, "completed"),
        delta("summary.100"),
        delta("summary.-1"),
    ] {
        assert!(session.handle_frame(0, &old)?.events.is_empty());
    }
    let item = session.item("i").ok_or("missing item")?;
    assert_eq!(item["text"], "ab");
    assert_eq!(item["visibleOutput"], "bb");
    assert_eq!(item["summary"][99], "b");
    assert_eq!(item["summary"][0], "b");
    session.handle_frame(0, &snapshot(3, "completed"))?;
    assert!(session.handle_frame(0, &delta("text"))?.events.is_empty());
    Ok(())
}

#[test]
fn idle_gap_relaunch_fences_late_responses_and_timers() -> Result {
    let mut session = opened()?;
    let read = session.read_session()?;
    assert!(read.frame["params"].get("commandId").is_none());
    let deadline = session.next_deadline().ok_or("missing deadline")?;
    let gap = json!({"method":"view/gap","params":{"sessionId":"s"}});
    assert!(session.handle_frame(0, &gap)?.relaunch);
    let init = session.relaunch()?;
    assert_eq!(session.host_epoch(), 1);
    session.expire(0, deadline);
    session.handle_frame(
        0,
        &json!({"id":init.frame["id"],"result":{"schema":{"version":2}}}),
    )?;
    session.fail_host(0, "late exit");
    ack(&mut session, &init, json!({"schema":{"version":1}}))?;
    let resume = session.resume_session("s", "resume", &request()?)?;
    assert_eq!(resume.frame["params"]["excludeItems"], true);
    ack(&mut session, &resume, json!({"session":{"sessionId":"s"}}))?;
    assert_eq!(session.state(), State::Ready);
    Ok(())
}

#[test]
fn overload_retries_preserve_payload_and_original_deadline() -> Result {
    let mut session = opened()?;
    let mut frame = session.start_turn(&request()?)?.frame;
    let deadline = session.next_deadline().ok_or("missing deadline")?;
    for _ in 0..2 {
        let retry = session.handle_frame(
            0,
            &json!({"id":frame["id"],
            "error":{"code":-32001,"data":{"kind":"overloaded"}}}),
        )?;
        assert_ne!(retry.outbound[0]["id"], frame["id"]);
        assert_eq!(retry.outbound[0]["params"], frame["params"]);
        frame = retry.outbound[0].clone();
        assert_eq!(session.next_deadline(), Some(deadline));
    }
    let timeout = session.expire(0, deadline);
    assert!(!timeout.relaunch);
    assert!(matches!(
        timeout.events.as_slice(),
        [Event::TurnTerminalFailed { .. }]
    ));
    assert!(session.relaunch().is_err());
    assert_eq!(session.state(), State::Error);
    Ok(())
}

#[test]
fn turn_identity_and_interrupt_status_are_owned() -> Result {
    let mut session = opened()?;
    let call = session.start_turn(&request()?)?;
    assert!(ack(&mut session, &call, json!({"turnId":"wrong"})).is_err());
    assert_eq!(session.state(), State::Error);
    let mut session = running()?;
    let steer = session.steer("steer", json!([{"type":"text","text":"again"}]))?;
    assert_eq!(steer.frame["params"]["expectedTurnId"], "t");
    ack(&mut session, &steer, json!({"turnId":"t"}))?;
    let interrupt = session.interrupt("stop")?;
    let complete = |id| json!({"method":"turn/completed","params":{"sessionId":"s","turnId":id,"terminal":"cancelled"}});
    assert!(
        session
            .handle_frame(0, &complete("other"))?
            .events
            .is_empty()
    );
    let done = session.handle_frame(0, &complete("t"))?;
    assert!(matches!(
        done.events.as_slice(),
        [Event::TurnTerminalCompleted {
            status: TurnTerminalSuccessStatus::Interrupted,
            ..
        }]
    ));
    ack(&mut session, &interrupt, json!({}))?;
    assert_eq!(session.state(), State::Stopped);
    Ok(())
}

#[test]
fn only_offered_scopes_can_be_granted_and_dismissal_cancels_input() -> Result {
    let mut session = running()?;
    session.handle_frame(0, &json!({"method":"approval/requested","params":{
        "sessionId":"s","turnId":"t","approvalId":"a",
        "currentRequirementId":{"approvalId":"a","sourceIndex":2},
        "availableChoices":[
            {"decision":"approvedPolicyAmendment","choiceId":"persistent","scope":"localPersistent"},
            {"decision":"approvedForSession","choiceId":"session","scope":"session"},
            {"decision":"denied","choiceId":"no","scope":"once"},
            {"decision":"abort","choiceId":"abort","scope":"once"}
        ]}}))?;
    assert!(session.approval_choice("a", "accept").is_none());
    assert!(session.approval_choice("a", "acceptAlways").is_none());
    for (decision, id) in [
        ("acceptForSession", "session"),
        ("decline", "no"),
        ("cancel", "abort"),
    ] {
        let call = session.decide_approval(decision, "a", decision)?;
        assert_eq!(call.frame["params"]["choiceId"], id);
        assert_eq!(call.frame["params"]["requirementId"]["sourceIndex"], 2);
    }
    session.read_only = true;
    assert!(
        session
            .decide_approval("forbidden", "a", "acceptForSession")
            .is_err()
    );
    assert!(session.approval_choice("a", "decline").is_some());
    let params = json!({"sessionId":"s","userInputId":"q","questions":[{"id":"x"}]});
    session.handle_frame(0, &json!({"method":"userInput/requested","params":params}))?;
    assert!(session.answer_user_input("bad", "q", json!([])).is_err());
    let cancel = session.cancel_user_input("cancel-question", "q")?;
    assert_eq!(cancel.frame["method"], "userInput/cancel");
    assert_eq!(cancel.frame["params"]["userInputId"], "q");
    assert!(cancel.frame["params"].get("answers").is_none());
    session.handle_frame(0, &json!({"method":"userInput/settled","params":params}))?;
    assert!(session.cancel_user_input("stale", "q").is_err());
    Ok(())
}

#[test]
fn approval_update_replaces_choices_and_settlement_closes_question() -> Result {
    let mut session = running()?;
    let approval = |method, index, choice| {
        json!({"method":method,"params":{"sessionId":"s","approvalId":"a",
        "currentRequirementId":{"approvalId":"a","sourceIndex":index},
        "availableChoices":[{"decision":"abort","choiceId":choice,"scope":"once"}]}})
    };
    session.handle_frame(0, &approval("approval/requested", 0, "old"))?;
    session.handle_frame(0, &approval("approval/updated", 1, "new"))?;
    assert!(session.decide_approval("decide", "a", "accept").is_err());
    let decide = session.decide_approval("decide", "a", "decline")?;
    assert_eq!(decide.frame["params"]["choiceId"], "new");
    assert_eq!(
        decide.frame["params"]["requirementId"],
        json!({"approvalId":"a","sourceIndex":1})
    );
    session.handle_frame(
        0,
        &json!({"method":"approval/resolved","params":{"sessionId":"s","approvalId":"a"}}),
    )?;
    assert!(session.decide_approval("again", "a", "decline").is_err());
    let params = json!({"sessionId":"s","userInputId":"q","questions":[{"id":"a"}]});
    let answers = json!([{"questionId":"a","freeText":"ok"}]);
    session.handle_frame(0, &json!({"method":"userInput/requested","params":params}))?;
    let answer = session.answer_user_input("reply", "q", answers.clone())?;
    assert_eq!(answer.frame["params"]["answers"], answers);
    session.handle_frame(0, &json!({"method":"userInput/settled","params":params}))?;
    assert!(session.answer_user_input("repeat", "q", answers).is_err());
    Ok(())
}

#[test]
fn replay_uses_notification_state_without_outbound_commands() -> Result {
    let driver = MuseDriver::new();
    let started = json!({"method":"turn/started","params":{"sessionId":"s","turnId":"t"}});
    let items = driver.normalize_raw_frame(&started)?;
    assert!(matches!(
        items.as_slice(),
        [Event::ProviderTurnUpdated { .. }]
    ));
    let gap = json!({"method":"view/gap","params":{"sessionId":"s"}});
    let failure = driver.normalize_raw_frame(&gap)?;
    assert!(matches!(
        failure.as_slice(),
        [Event::TurnTerminalFailed { .. }]
    ));
    assert!(driver.normalize_raw_frame(&started)?.is_empty());
    Ok(())
}

#[test]
fn replay_accepts_new_handshake_only_after_idle_gap() -> Result {
    let driver = MuseDriver::new();
    let handshake = |epoch| json!({"hostEpoch":epoch,"id":1,"result":{"schema":{"version":1}}});
    driver.normalize_raw_frame(&handshake(0))?;
    driver.normalize_raw_frame(
        &json!({"hostEpoch":0,"id":2,"result":{"session":{"sessionId":"s"}}}),
    )?;
    driver.normalize_raw_frame(
        &json!({"hostEpoch":0,"method":"view/gap","params":{"sessionId":"s"}}),
    )?;
    driver.normalize_raw_frame(&handshake(0))?;
    let started = |epoch| json!({"hostEpoch":epoch,"method":"turn/started","params":{"sessionId":"s","turnId":"t"}});
    assert!(driver.normalize_raw_frame(&started(1))?.is_empty());
    driver.normalize_raw_frame(&handshake(1))?;
    assert!(driver.normalize_raw_frame(&started(0))?.is_empty());
    assert_eq!(driver.normalize_raw_frame(&started(1))?.len(), 1);
    Ok(())
}

#[test]
fn accepted_compaction_can_finish_on_a_prior_turn_item() -> Result {
    let mut session = opened()?;
    let compact = session.compact("c")?;
    ack(&mut session, &compact, json!({"status":"accepted"}))?;
    let events = session.handle_frame(0,&json!({"method":"item/completed","params":{
        "sessionId":"s","item":{"itemId":"i","kind":"compaction","turnId":"old","revision":1,"status":"completed"}
    }}))?.events;
    assert!(
        matches!(events.last(),Some(Event::TurnTerminalCompleted {provider_turn_id,..}) if provider_turn_id.as_str()=="c")
    );
    assert_eq!(session.state(), State::Stopped);
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_batch_fallback_protects_the_command_line() -> Result {
    let launch = MuseLaunchSpec::new(
        r"C:\fake & test\muse.CMD",
        RuntimeMode::FullAccess,
        false,
        false,
    )?;
    assert_eq!(
        launch.args,
        [
            "/d",
            "/c",
            "@",
            r"C:\fake & test\muse.CMD",
            "serve",
            "--trust-workspace",
            "--disable-sandbox"
        ]
    );
    let normal = MuseLaunchSpec::new(
        r"C:\fake&test\muse.bat",
        RuntimeMode::ApprovalRequired,
        false,
        false,
    )?;
    assert_eq!(
        normal.args,
        [
            "/d",
            "/c",
            r"C:\fake^&test\muse.bat",
            "serve",
            "--trust-workspace"
        ]
    );
    assert!(
        MuseLaunchSpec::new(r"C:\fake%VAR%\muse.cmd", RuntimeMode::Auto, false, false).is_err()
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_shim_resolves_tilde_dp0_backslash_entries() -> Result {
    let base = std::env::temp_dir().join(format!("coop-muse-shim-{}", std::process::id()));
    let dist = base.join("dist");
    std::fs::create_dir_all(&dist)?;
    let cli = dist.join("cli.mjs");
    let shim = base.join("muse.cmd");
    std::fs::write(&cli, "// fixture\n")?;
    std::fs::write(
        &shim,
        "@echo off\r\n\"%~dp0\\node.exe\" \"%~dp0\\dist\\cli.mjs\" %*\r\n",
    )?;
    let res = MuseLaunchSpec::new(&shim, RuntimeMode::Auto, false, false);
    let _ = std::fs::remove_dir_all(&base);
    let launch = res?;
    assert_eq!(launch.program, std::path::PathBuf::from("node"));
    assert_eq!(
        launch.args.first().map(String::as_str),
        Some(cli.to_string_lossy().as_ref())
    );
    Ok(())
}

#[test]
fn malformed_frame_during_active_turn_retains_terminal_failure() -> Result {
    let mut session = running()?;
    let err = session.handle_frame(
        0,
        &json!({"method": "turn/completed", "params": {"sessionId": "s", "turnId": "t"}}),
    );
    assert!(matches!(
        err,
        Err(crate::MuseProviderError::MalformedFrame { .. })
    ));
    assert_eq!(session.state(), State::Error);
    let failure = session
        .take_pending_failure()
        .ok_or("missing pending failure")?;
    assert!(!failure.relaunch);
    assert!(matches!(
        failure.events.as_slice(),
        [Event::TurnTerminalFailed { .. }]
    ));
    assert!(session.take_pending_failure().is_none());
    Ok(())
}

#[test]
fn start_turn_encodes_resolved_images_as_msp_image_blocks() -> Result {
    use coop_provider_core::ResolvedAttachment;
    let tmp = std::env::temp_dir().join(format!("coop-muse-img-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let img_path = tmp.join("chart.png");
    let txt_path = tmp.join("notes.txt");
    std::fs::write(&img_path, b"PNG!")?;
    std::fs::write(&txt_path, b"hello")?;

    let mut session = opened()?;
    let mut req = request()?;
    req.set_resolved_attachments(&[
        ResolvedAttachment {
            id: "img-1".into(),
            kind: "image".into(),
            name: "chart.png".into(),
            mime_type: "image/png".into(),
            path: img_path,
            extracted_text_path: None,
            source: None,
        },
        ResolvedAttachment {
            id: "txt-1".into(),
            kind: "file".into(),
            name: "notes.txt".into(),
            mime_type: "text/plain".into(),
            path: txt_path,
            extracted_text_path: None,
            source: None,
        },
    ]);
    let call = session.start_turn(&req)?;
    let input = call.frame["params"]["input"]
        .as_array()
        .ok_or("missing input array")?;
    assert_eq!(input.len(), 2);
    assert_eq!(input[0], json!({"type": "text", "text": "line\nnext"}));
    assert_eq!(
        input[1],
        json!({"type": "image", "base64Data": "UE5HIQ==", "mediaType": "image/png"})
    );
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

#[test]
fn completion_rejects_retry_for_permission_failure() -> Result {
    let mut session = running()?;
    let output = session.handle_frame(
        0,
        &json!({
            "method":"turn/completed",
            "params":{"sessionId":"s","turnId":"t","terminal":"failed",
                      "error":{"message":"denied","status":403,"retryable":true}}
        }),
    )?;
    assert!(
        matches!(output.events.as_slice(),[Event::TurnTerminalFailed{failure,..}]
        if failure.class==coop_provider_core::ProviderFailureClass::PermissionError
        && failure.retryable==Some(false))
    );
    Ok(())
}
