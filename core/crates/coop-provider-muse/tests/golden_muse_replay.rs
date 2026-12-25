use std::time::Duration;

use coop_primitives::{RuntimeMode, ThreadId, TurnId};
use coop_provider_core::{
    ProviderAdapterEvent as Event, ProviderDriver, ProviderFailureClass, ProviderTurnRequest,
    ThreadDisposition, TurnTerminalSuccessStatus as Status,
};
use coop_provider_muse::{
    MuseDriver, MuseLaunchSpec, MuseProviderError, MuseSessionMachine as Session,
    MuseSessionState as State, msp_codec::{self, Outbound},
};
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn make_request(turn: &str, read_only: bool, mcp: Option<&str>) -> TestResult<ProviderTurnRequest> {
    Ok(ProviderTurnRequest {
        thread_id: ThreadId::new("thread-muse-1")?,
        turn_id: TurnId::new(turn)?,
        model: "meta-muse-1".into(),
        prompt: "inspect workspace".into(),
        cwd: Some("workspace-root".into()),
        runtime_mode: RuntimeMode::ApprovalRequired,
        interaction_mode: Default::default(),
        read_only,
        mcp_endpoint: mcp.map(str::to_owned),
        mcp_auth_token: mcp.map(|_| "bearer-secret".to_owned()),
        options: Default::default(),
    })
}

fn ack_call(
    session: &mut Session,
    call: &Outbound,
    result: Value,
) -> Result<coop_provider_muse::SessionOutput, MuseProviderError> {
    let response = json!({"jsonrpc": "2.0", "id": call.frame["id"], "result": result});
    session.handle_frame(session.host_epoch(), &response)
}

fn open_session(with_mcp: bool) -> TestResult<(Session, ProviderTurnRequest)> {
    let mut session = Session::new();
    let init = session.initialize(false)?;
    assert_eq!(
        init.frame["params"]["capabilities"]["requestedCapabilities"],
        json!(["sessionMcp"])
    );
    let granted = if with_mcp {
        json!(["sessionMcp"])
    } else {
        json!([])
    };
    let out = ack_call(
        &mut session,
        &init,
        json!({"schema": {"version": 1, "fingerprint": "rev-42"}, "grantedCapabilities": granted}),
    )?;
    assert_eq!(out.outbound, [json!({"jsonrpc": "2.0", "method": "initialized"})]);

    let req = make_request("turn-1", false, with_mcp.then_some("http://127.0.0.1:43001/mcp"))?;
    let start = session.start_session("sess-muse-1", "cmd-open", &req)?;
    assert_eq!(start.frame["params"]["providerId"], "meta");
    assert_eq!(start.frame["params"]["commandId"], "cmd-open");
    if with_mcp {
        assert_eq!(
            start.frame["params"]["config"]["mcpServers"]["coop-code"]["transport"],
            "streamableHttp"
        );
    }
    ack_call(&mut session, &start, json!({"session": {"sessionId": "sess-muse-1"}}))?;
    assert_eq!(session.state(), State::Ready);
    Ok((session, req))
}

fn start_running_turn(turn: &str) -> TestResult<Session> {
    let (mut session, _) = open_session(true)?;
    let req = make_request(turn, false, None)?;
    let start = session.start_turn(&req)?;
    assert_eq!(start.frame["params"]["commandId"], turn);
    assert_eq!(start.max_attempts, 3);
    let line = msp_codec::encode_line(&start.frame)?;
    assert_eq!(line.lines().count(), 1);
    assert_eq!(msp_codec::decode_line(&line)?, start.frame);
    let started = session.handle_frame(
        session.host_epoch(),
        &json!({"method": "turn/started", "params": {"sessionId": "sess-muse-1", "turnId": turn}}),
    )?;
    assert!(matches!(started.events.as_slice(), [Event::ProviderTurnUpdated { .. }]));
    ack_call(&mut session, &start, json!({"turnId": turn}))?;
    assert_eq!(session.state(), State::Running);
    Ok(session)
}

#[test]
fn golden_msp_v1_initialize_session_and_turn_command_id() -> TestResult {
    let ro = MuseLaunchSpec::new("muse.exe", RuntimeMode::FullAccess, true, false)?;
    assert_eq!(
        ro.args,
        ["serve", "--disable-shell", "--disable-write", "--no-session-log"]
    );
    assert_eq!(ro.shutdown_timeout, Duration::from_secs(10));
    let full = MuseLaunchSpec::new("muse.exe", RuntimeMode::FullAccess, false, true)?;
    assert_eq!(full.args, ["serve", "--trust-workspace", "--disable-sandbox"]);

    let mut bad_schema = Session::new();
    let init = bad_schema.initialize(true)?;
    assert!(ack_call(&mut bad_schema, &init, json!({"schema": {"version": 2}})).is_err());
    assert_eq!(bad_schema.state(), State::Error);

    let (mut session, req) = open_session(true)?;
    let call = session.start_turn(&req)?;
    assert_eq!(call.frame["params"]["commandId"], "turn-1");
    assert!(ack_call(&mut session, &call, json!({"turnId": "turn-other"})).is_err());
    assert_eq!(session.state(), State::Error);
    assert!(!session.can_relaunch());
    assert!(session.relaunch().is_err());

    let driver = MuseDriver::new();
    let init_ev = driver.normalize_raw_frame(&json!({
        "jsonrpc": "2.0",
        "method": "usage/changed",
        "params": {"sessionId": "sess-d", "inputTokens": 4}
    }))?;
    assert!(matches!(init_ev.as_slice(), [Event::ProviderSessionUpdated { .. }]));
    Ok(())
}

#[test]
fn golden_monotonic_item_revision_and_in_progress_deltas() -> TestResult {
    let mut session = start_running_turn("turn-rev")?;
    let epoch = session.host_epoch();

    let started = json!({
        "method": "item/started",
        "params": {
            "sessionId": "sess-muse-1",
            "item": {
                "itemId": "item-1", "turnId": "turn-rev", "kind": "assistantMessage",
                "revision": 1, "status": "inProgress", "text": "", "visibleOutput": ""
            }
        }
    });
    assert_eq!(session.handle_frame(epoch, &started)?.events.len(), 1);
    assert!(session.handle_frame(epoch, &started)?.events.is_empty());

    let bad_rev = json!({
        "method": "item/updated",
        "params": {
            "sessionId": "sess-muse-1",
            "item": {"itemId": "item-1", "turnId": "turn-rev", "kind": "assistantMessage", "revision": 0, "status": "inProgress"}
        }
    });
    assert!(session.handle_frame(epoch, &bad_rev).is_err());

    let mut session = start_running_turn("turn-rev")?;
    session.handle_frame(epoch, &started)?;
    for delta in [
        json!({"method":"item/delta","params":{"sessionId":"sess-muse-1","itemId":"item-1","delta":"Hel"}}),
        json!({"method":"item/delta","params":{"sessionId":"sess-muse-1","itemId":"item-1","delta":"lo"}}),
        json!({"method":"item/delta","params":{"sessionId":"sess-muse-1","itemId":"item-1","field":"output","delta":"out-1"}}),
        json!({"method":"item/delta","params":{"sessionId":"sess-muse-1","itemId":"item-1","field":"visibleOutput","delta":"-2"}}),
        json!({"method":"item/delta","params":{"sessionId":"sess-muse-1","itemId":"item-1","field":"summary.0","delta":"step-a"}}),
        json!({"method":"item/delta","params":{"sessionId":"sess-muse-1","itemId":"item-1","field":"summary.100","delta":"drop"}}),
    ] {
        session.handle_frame(epoch, &delta)?;
    }
    let item = session.item("item-1").ok_or("missing item-1")?;
    assert_eq!(item["text"], "Hello");
    assert_eq!(item["visibleOutput"], "out-1-2");
    assert_eq!(item["summary"], json!(["step-a"]));

    let rev2 = json!({
        "method": "item/updated",
        "params": {"sessionId": "sess-muse-1", "item": {"itemId": "item-1", "turnId": "turn-rev", "kind": "assistantMessage", "revision": 2, "status": "inProgress", "text": "Hello!"}}
    });
    let rev3 = json!({
        "method": "item/completed",
        "params": {"sessionId": "sess-muse-1", "item": {"itemId": "item-1", "turnId": "turn-rev", "kind": "assistantMessage", "revision": 3, "status": "completed", "text": "Hello!"}}
    });
    assert_eq!(session.handle_frame(epoch, &rev2)?.events.len(), 1);
    assert_eq!(session.handle_frame(epoch, &rev3)?.events.len(), 1);
    assert!(session.handle_frame(epoch, &rev2)?.events.is_empty());
    let late_delta = json!({"method":"item/delta","params":{"sessionId":"sess-muse-1","itemId":"item-1","delta":"!"}});
    assert!(session.handle_frame(epoch, &late_delta)?.events.is_empty());
    let done = session.handle_frame(
        epoch,
        &json!({"method":"turn/completed","params":{"sessionId":"sess-muse-1","turnId":"turn-rev","terminal":"completed"}}),
    )?;
    assert!(matches!(
        done.events.as_slice(),
        [Event::TurnTerminalCompleted { status: Status::Completed, .. }]
    ));
    assert_eq!(session.state(), State::Stopped);
    Ok(())
}

#[test]
fn golden_host_epoch_stale_event_fencing_and_relaunch() -> TestResult {
    let mut session = start_running_turn("turn-ep1")?;
    let done = session.handle_frame(
        0,
        &json!({"method":"turn/completed","params":{"sessionId":"sess-muse-1","turnId":"turn-ep1","terminal":"completed"}}),
    )?;
    assert_eq!(done.events.len(), 1);

    let drop_out = session.fail_host(0, "transport closed");
    assert!(drop_out.relaunch);
    assert!(session.can_relaunch());
    assert_eq!(session.host_epoch(), 1);

    for stale in [
        json!({"method":"turn/started","params":{"sessionId":"sess-muse-1","turnId":"turn-stale"}}),
        json!({"method":"item/started","params":{"sessionId":"sess-muse-1","item":{"itemId":"x","kind":"text","revision":1,"status":"inProgress"}}}),
        json!({"method":"view/gap","params":{"sessionId":"sess-muse-1"}}),
    ] {
        let fenced = session.handle_frame(0, &stale)?;
        assert!(fenced.events.is_empty());
        assert!(fenced.outbound.is_empty());
        assert_eq!(session.host_epoch(), 1);
    }

    let reinit = session.relaunch()?;
    ack_call(&mut session, &reinit, json!({"schema":{"version":1},"grantedCapabilities":[]}))?;
    let req = make_request("turn-ep2", false, None)?;
    let resume = session.resume_session("sess-muse-1", "cmd-resume", &req)?;
    assert_eq!(resume.frame["params"]["excludeItems"], true);
    ack_call(&mut session, &resume, json!({"session":{"sessionId":"sess-muse-1"}}))?;
    assert_eq!(session.state(), State::Ready);
    Ok(())
}

#[test]
fn golden_approval_and_user_input_lifecycle() -> TestResult {
    let mut session = start_running_turn("turn-int")?;
    let epoch = session.host_epoch();

    let rev_approval = session.handle_frame(
        epoch,
        &json!({"jsonrpc":"2.0","id":9,"method":"approval/request","params":{}}),
    )?;
    assert_eq!(rev_approval.outbound, [json!({"jsonrpc":"2.0","id":9,"result":{}})]);
    let rev_input = session.handle_frame(
        epoch,
        &json!({"jsonrpc":"2.0","id":10,"method":"userInput/request","params":{}}),
    )?;
    assert_eq!(rev_input.outbound, [json!({"jsonrpc":"2.0","id":10,"result":{}})]);
    let rev_unknown = session.handle_frame(
        epoch,
        &json!({"jsonrpc":"2.0","id":11,"method":"unknown/reverse","params":{}}),
    )?;
    assert_eq!(rev_unknown.outbound[0]["error"]["code"], -32601);

    let approval_frame = |method, idx, choice_id, decision| {
        json!({"method":method,"params":{
            "sessionId":"sess-muse-1","approvalId":"appr-1",
            "currentRequirementId":{"approvalId":"appr-1","sourceIndex":idx},
            "availableChoices":[
                {"decision":decision,"choiceId":choice_id,"scope":"once"},
                {"decision":"abort","choiceId":"abort-opt","scope":"once"}
            ]
        }})
    };
    session.handle_frame(epoch, &approval_frame("approval/requested", 0, "allow_old", "approved"))?;
    session.handle_frame(epoch, &approval_frame("approval/updated", 1, "allow_new", "approved"))?;
    let decide = session.decide_approval("cmd-decide", "appr-1", "accept")?;
    assert_eq!(decide.frame["params"]["choiceId"], "allow_new");
    assert_eq!(decide.frame["params"]["requirementId"], json!({"approvalId":"appr-1","sourceIndex":1}));
    let resolved = session.handle_frame(
        epoch,
        &json!({"method":"approval/resolved","params":{"sessionId":"sess-muse-1","approvalId":"appr-1"}}),
    )?;
    assert_eq!(resolved.events.len(), 1);
    assert!(session.decide_approval("cmd-dup", "appr-1", "accept").is_err());

    let child_req = json!({"method":"approval/requested","params":{
        "sessionId":"sess-muse-1","approvalId":"child-a","subagentOrigin":{"subagentId":"sub-1"},
        "currentRequirementId":{"approvalId":"child-a","sourceIndex":0},
        "availableChoices":[{"decision":"abort","choiceId":"abort","scope":"once"}]
    }});
    session.handle_frame(epoch, &child_req)?;
    let q_params = json!({"sessionId":"sess-muse-1","userInputId":"ui-1","questions":[{"id":"q1"}]});
    let q_answers = json!([{"questionId":"q1","freeText":"yes"}]);
    session.handle_frame(epoch, &json!({"method":"userInput/requested","params":q_params}))?;
    let answer = session.answer_user_input("cmd-ans", "ui-1", q_answers.clone())?;
    assert_eq!(answer.frame["params"]["answers"], q_answers);
    session.handle_frame(epoch, &json!({"method":"userInput/settled","params":q_params}))?;
    assert!(session.answer_user_input("cmd-ans2", "ui-1", q_answers).is_err());

    let interrupt = session.interrupt("cmd-stop")?;
    let cancelled = session.handle_frame(
        epoch,
        &json!({"method":"turn/completed","params":{"sessionId":"sess-muse-1","turnId":"turn-int","terminal":"cancelled"}}),
    )?;
    assert!(matches!(
        cancelled.events.as_slice(),
        [Event::TurnTerminalCompleted { status: Status::Interrupted, .. }]
    ));
    ack_call(&mut session, &interrupt, json!({}))?;
    assert!(session.decide_approval("cmd-child", "child-a", "decline").is_ok());
    Ok(())
}

#[test]
fn golden_view_gap_recovery_and_overload_retry() -> TestResult {
    let (mut session, req) = open_session(false)?;
    let gap = session.handle_frame(
        0,
        &json!({"method":"view/gap","params":{"sessionId":"sess-muse-1"}}),
    )?;
    assert!(gap.relaunch);
    assert_eq!(session.host_epoch(), 1);
    assert!(matches!(
        gap.events.as_slice(),
        [Event::ProviderSessionUpdated { provider_session, .. }] if provider_session["status"] == "error"
    ));

    let reinit = session.relaunch()?;
    ack_call(&mut session, &reinit, json!({"schema":{"version":1},"grantedCapabilities":[]}))?;
    let resume = session.resume_session("sess-muse-1", "cmd-res-gap", &req)?;
    ack_call(&mut session, &resume, json!({"session":{"sessionId":"sess-muse-1"}}))?;
    let read = session.read_session()?;
    assert_eq!(read.frame["params"]["excludeItems"], false);
    ack_call(&mut session, &read, json!({"session":{"sessionId":"sess-muse-1"}}))?;

    let mut frame = session.start_turn(&req)?.frame;
    for kind in [("overloaded", -32001i64), ("backpressured", -32031i64)] {
        let retry = session.handle_frame(
            1,
            &json!({"id":frame["id"],"error":{"code":kind.1,"data":{"kind":kind.0}}}),
        )?;
        assert_ne!(retry.outbound[0]["id"], frame["id"]);
        assert_eq!(retry.outbound[0]["params"], frame["params"]);
        frame = retry.outbound[0].clone();
    }
    let active_gap = session.handle_frame(
        1,
        &json!({"method":"view/gap","params":{"sessionId":"sess-muse-1"}}),
    )?;
    assert!(!active_gap.relaunch);
    assert!(!session.can_relaunch());
    assert!(matches!(
        active_gap.events.as_slice(),
        [Event::TurnTerminalFailed {
            failure,
            thread_disposition: ThreadDisposition::Broken,
            ..
        }] if failure.class == ProviderFailureClass::TransportError
    ));
    Ok(())
}
