use super::*;
use coop_provider_rpc_http::{self as rpc, PiInboundOutcome, PiRpcCodec, PiUiReply};

pub(super) fn mcp_env(tools: Option<&TurnTools>, job: &Job) -> Vec<(String, String)> {
    let mcp_session = tools.map(|t| rpc::PiMcpSessionConfig {
        endpoint: t.session.endpoint.clone(),
        authorization_header: format!("Bearer {}", t.session.raw_token),
    });
    let spec = rpc::build_pi_rpc_launch(&rpc::PiRpcLaunchConfig {
        mcp_session,
        disable_extensions: job.access.read_only,
        disable_tools: job.access.read_only,
        ..Default::default()
    });
    spec.env.into_iter().collect()
}

pub(super) fn arguments(program: &Program, job: &Job) -> Result<Vec<String>> {
    let restricted = job.access.read_only;
    if program
        .args
        .iter()
        .any(|arg| arg == "--" || arg == "--api-key" || arg.starts_with("--api-key="))
    {
        return Err("unsupported Pi launch arguments");
    }
    if job
        .resume
        .as_ref()
        .is_some_and(|s| !std::path::Path::new(s).is_absolute())
    {
        return Err("invalid Pi session file");
    }
    let mut args = rpc::build_pi_rpc_launch(&rpc::PiRpcLaunchConfig {
        launch_args: program.args.clone(),
        session_path: job.resume.clone(),
        disable_extensions: restricted,
        disable_tools: restricted,
        ..Default::default()
    })
    .args;
    if model(job)? != "default" {
        args.extend(["--model".into(), model(job)?.into()]);
    }
    if let Some(level) = option(job) {
        args.extend(["--thinking".into(), level.into()]);
    }
    Ok(args)
}

async fn receive(pipe: &mut Pipe, codec: &mut PiRpcCodec) -> Result<PiInboundOutcome> {
    loop {
        let frame = pipe.next().await?;
        match codec.handle_inbound(frame) {
            PiInboundOutcome::Event(e) if e["type"] == "extension_ui_request" => {
                let id = e["id"].as_str().ok_or("invalid Pi UI request")?;
                pipe.send(rpc::build_extension_ui_response(id, &PiUiReply::Cancelled))
                    .await?;
            }
            PiInboundOutcome::DroppedNonJson => return Err("invalid Pi response"),
            other => return Ok(other),
        }
    }
}

pub(super) async fn run(pipe: &mut Pipe, job: &Job, state: &mut Turn<'_>) -> Result {
    let mut codec = PiRpcCodec::new();
    let (_, request) = codec.encode_request("get_state", Default::default());
    pipe.send(request).await?;
    let id = timeout(rpc::DEFAULT_PI_REQUEST_TIMEOUT, async {
        loop {
            if let PiInboundOutcome::Response { result, .. } = receive(pipe, &mut codec).await? {
                let data = result.map_err(|_| "Pi state unavailable")?;
                let file = data["sessionFile"]
                    .as_str()
                    .filter(|f| std::path::Path::new(f).is_absolute())
                    .ok_or("missing Pi session file")?;
                if job.resume.as_deref().is_some_and(|s| s != file) || data["isStreaming"] == true {
                    return Err("Pi session unavailable");
                }
                return Ok(file.to_owned());
            }
        }
    })
    .await
    .map_err(|_| "Pi state timeout")??;
    running(job, state, id).await?;
    if job.requested_compaction() {
        let custom = job.text.trim().strip_prefix("/compact").map(str::trim);
        let (_, request) = codec.encode_request("compact", rpc::build_pi_compact_fields(custom));
        pipe.send(request).await?;
        loop {
            if let PiInboundOutcome::Response { result, .. } = receive(pipe, &mut codec).await? {
                let data = result.map_err(|_| "Pi compaction failed")?;
                if data["summary"].as_str().is_none_or(|s| s.trim().is_empty()) {
                    return Err("Pi returned no compaction summary");
                }
                state.compaction.finish("pi", &data);
                return Ok(());
            }
        }
    }
    let (_, prompt) = codec.encode_request(
        "prompt",
        [("message".to_owned(), json!(job.text))]
            .into_iter()
            .collect(),
    );
    pipe.send(prompt).await?;
    let mut text = String::new();
    let mut last_flush: Option<std::time::Instant> = None;
    let mut settled = false;
    let mut failed = false;
    let mut assistant = false;
    while !settled || codec.pending_count() != 0 {
        match receive(pipe, &mut codec).await? {
            PiInboundOutcome::Response { result, .. } => {
                result.map_err(|_| "Pi rejected prompt")?;
            }
            PiInboundOutcome::Event(frame) => match frame["type"].as_str() {
                Some("compaction_start" | "auto_compaction_start") => {
                    state.compact_update("pi", &frame, false).await?
                }
                Some("compaction_end" | "auto_compaction_end")
                    if frame["aborted"] != true
                        && frame["result"]["summary"]
                            .as_str()
                            .is_some_and(|s| !s.trim().is_empty()) =>
                {
                    state.compact_update("pi", &frame["result"], true).await?;
                }
                Some("compaction_end" | "auto_compaction_end") => {
                    state.compact_update("pi", &frame, false).await?;
                    return Err("Pi context compaction failed");
                }
                Some("message_update")
                    if frame["assistantMessageEvent"]["type"] == "text_delta" =>
                {
                    append(
                        &mut text,
                        frame["assistantMessageEvent"]["delta"]
                            .as_str()
                            .ok_or("invalid Pi delta")?,
                    )?;
                    if last_flush.is_none_or(|t| t.elapsed() >= Duration::from_millis(80)) {
                        if state.messages.is_empty() {
                            state
                                .messages
                                .push((format!("pi:{}", job.attempt["id"]), String::new()));
                        }
                        state.messages[0].1.clone_from(&text);
                        let _ = state.partial(0).await;
                        last_flush = Some(std::time::Instant::now());
                    }
                }
                Some("message_end") if frame["message"]["role"] == "assistant" => {
                    assistant = true;
                    if let Some(total) = frame["message"]["usage"]["totalTokens"].as_u64() {
                        state.compaction.used = Some(total);
                    }
                    match frame["message"]["stopReason"].as_str() {
                        Some("aborted") => return Err("interrupted"),
                        Some("error") => failed = true,
                        _ => failed = false,
                    }
                }
                Some("agent_settled") => {
                    if frame["aborted"] == true {
                        return Err("interrupted");
                    }
                    if failed || !frame["error"].is_null() || !assistant {
                        return Err("Pi turn failed");
                    }
                    settled = true;
                }
                _ => {}
            },
            _ => return Err("invalid Pi event"),
        }
    }
    if !text.is_empty() {
        if state.messages.is_empty() {
            state
                .messages
                .push((format!("pi:{}", job.attempt["id"]), text));
        } else {
            state.messages[0].1 = text;
        }
    }
    Ok(())
}
