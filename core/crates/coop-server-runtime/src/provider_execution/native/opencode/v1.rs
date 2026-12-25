//! OpenCode 1.x session lifecycle: MCP mount, `prompt_async` + `/event` SSE streaming, summaries.
use super::*;

pub(super) async fn v1(
    server: &Server,
    interrupt: &mut Option<Interrupt>,
    job: &Job,
    state: &mut Turn<'_>,
    slug: rpc::ParsedOpenCodeModelSlug,
) -> Result {
    let url = format!("{}/session", server.origin);
    let permissions =
        json!([{"permission":"*","pattern":"*","action":if full(job){"allow"}else{"deny"}}]);
    let session = if let Some(id) = &job.resume {
        let path = format!("{url}/{}", rpc::percent_encode_segment(id));
        let existing = read_json(server.http.get(&path).query(&[("directory", &job.cwd)])).await?;
        if existing["permission"] != permissions {
            return Err("OpenCode permissions changed; fresh context required");
        }
        existing
    } else {
        read_json(
            server
                .http
                .post(&url)
                .query(&[("directory", &job.cwd)])
                .json(&json!({"permission":permissions})),
        )
        .await?
    };
    let id = session_id(&session, job)?;
    if !full(job) && session["permission"] != permissions {
        return Err("OpenCode did not confirm restricted permissions");
    }
    running(job, state, id.clone()).await?;
    *interrupt = Some(Interrupt {
        request: server
            .http
            .post(format!("{url}/{id}/abort"))
            .query(&[("directory", &job.cwd)]),
        events: None,
    });
    let recent = || {
        read_json(
            server
                .http
                .get(format!("{url}/{id}/message"))
                .query(&[("directory", job.cwd.as_str()), ("limit", "8")]),
        )
    };
    let baseline = if job.resume.is_some() {
        recent().await.ok()
    } else {
        Some(json!([]))
    };
    if job.compact() {
        let baseline = baseline.ok_or("Cannot verify prior OpenCode summaries")?;
        let result = read_json(
            server
                .http
                .post(format!("{url}/{id}/summarize"))
                .query(&[("directory", &job.cwd)])
                .json(&json!({"providerID":slug.provider_id,"modelID":slug.model_id,"auto":false})),
        )
        .await?;
        if result != true {
            return Err("OpenCode did not confirm session summary");
        }
        let summary = new_summaries(&baseline, &recent().await?, &id)
            .pop()
            .ok_or("OpenCode did not produce a new summary")?;
        finish_compaction(state, &summary).await?;
        return Ok(());
    }
    let tools = if !job.access.read_only {
        TurnTools::open(job).await?
    } else {
        None
    };
    if let Some(tools) = &tools {
        let route = rpc::v1_routes::mcp_add(Some(&job.cwd));
        let auth = format!("Bearer {}", tools.session.raw_token);
        let mcp_body = rpc::build_opencode_v1_mcp_add_body("coop-code", &tools.session.endpoint, Some(&auth));
        let _ = send(
            server
                .http
                .request(route.method.clone(), route.url_for(&server.origin))
                .json(&mcp_body),
        )
        .await;
    }
    let body = rpc::build_opencode_v1_prompt_async_body(
        Some(&slug),
        &job.text,
        &job.resolved_attachments,
        None,
        None,
        option(job),
    );
    let ev_route = rpc::v1_routes::events(Some(&job.cwd));
    let stream = timeout(
        rpc::OPENCODE_V2_SUBSCRIPTION_TIMEOUT,
        send(
            server
                .http
                .request(ev_route.method.clone(), ev_route.url_for(&server.origin))
                .header("accept", "text/event-stream"),
        ),
    )
    .await
    .ok()
    .and_then(Result::ok);
    let mut reply = Reply::default();
    let async_route = rpc::v1_routes::prompt_async(&id, Some(&job.cwd));
    let response = if let Some(stream) = stream {
        let sent_async = send(
            server
                .http
                .request(async_route.method.clone(), async_route.url_for(&server.origin))
                .json(&body),
        )
        .await;
        if sent_async.is_ok() {
            reply::stream_v1_async(server, stream, &id, job, state, &mut reply).await?;
            recent()
                .await?
                .as_array()
                .and_then(|arr| arr.iter().rev().find(|m| m["info"]["role"] == "assistant"))
                .cloned()
                .ok_or("OpenCode did not return assistant message")?
        } else {
            let fallback = read_json(
                server
                    .http
                    .post(format!("{url}/{id}/message"))
                    .query(&[("directory", &job.cwd)])
                    .json(&body),
            );
            reply::stream_v1(stream, &id, state, &mut reply, fallback).await?
        }
    } else {
        read_json(
            server
                .http
                .post(format!("{url}/{id}/message"))
                .query(&[("directory", &job.cwd)])
                .json(&body),
        )
        .await?
    };
    let (mid, text) = v1_message(&response, &id)?;
    for part in response["parts"].as_array().into_iter().flatten() {
        if part["ignored"] != true
            && let Some(key) = part["id"].as_str()
        {
            reply.v1_activity(state, key, part, None, true).await?;
        }
    }
    if let Some(baseline) = baseline
        && let Ok(messages) = recent().await
    {
        for summary in new_summaries(&baseline, &messages, &id) {
            finish_compaction(state, &summary).await?;
        }
    }
    state.compaction.used = step_tokens(&response["info"]["tokens"]);
    if let Some(message) = state.messages.first_mut() {
        *message = (mid, text);
    } else {
        state.messages.push((mid, text));
    }
    Ok(())
}

pub(super) fn new_summaries(before: &Value, after: &Value, session: &str) -> Vec<Value> {
    let (Some(before), Some(after)) = (before.as_array(), after.as_array()) else {
        return vec![];
    };
    let mut ids: HashSet<_> = before.iter().filter_map(|m| m["info"]["id"].as_str()).collect();
    after
        .iter()
        .filter_map(|msg| {
            if msg["info"]["summary"] != true || ids.contains(msg["info"]["id"].as_str()?) {
                return None;
            }
            let (id, text) = v1_message(msg, session).ok()?;
            if text.trim().is_empty() {
                return None;
            }
            ids.insert(msg["info"]["id"].as_str()?);
            Some(json!({"id":id,"text":text,"tokens":msg["info"]["tokens"]}))
        })
        .collect()
}

pub(super) fn v1_message(response: &Value, session: &str) -> Result<(String, String)> {
    let info = &response["info"];
    if info["role"] != "assistant"
        || info["sessionID"] != session
        || !info["error"].is_null()
        || !info["time"]["completed"].is_number()
    {
        return Err("OpenCode did not complete the message");
    }
    let id = info["id"].as_str().ok_or("missing OpenCode message")?;
    let mut text = String::new();
    for part in response["parts"].as_array().ok_or("missing OpenCode parts")? {
        if part["type"] == "text" && part["ignored"] != true {
            append(&mut text, part["text"].as_str().ok_or("missing OpenCode text")?)?;
        }
    }
    Ok((id.to_owned(), text))
}
