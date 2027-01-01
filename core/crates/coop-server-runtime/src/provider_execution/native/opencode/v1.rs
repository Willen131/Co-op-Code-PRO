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
    let ev_route = rpc::v1_routes::events(Some(&job.cwd));
    let stream = timeout(
        rpc::OPENCODE_V2_SUBSCRIPTION_TIMEOUT,
        send(
            server
                .http
                .request(ev_route.method.clone(), ev_route.url_for(&server.origin))
                .header("accept", "text/event-stream"),
        ),
    );
    let catalog = server
        .http
        .get(format!("{}/provider", server.origin))
        .query(&[("directory", &job.cwd)]);
    let (stream, limit) = tokio::join!(stream, catalog::fetch(catalog, &slug));
    let stream = stream.ok().and_then(Result::ok);
    let action = if full(job) {
        "allow"
    } else if job.access.read_only || stream.is_none() || job.compact() {
        "deny"
    } else {
        "ask"
    };
    let rules = |previous: &Value| {
        interaction::grants::session_rules(
            OpenCodeGeneration::V1,
            action,
            previous,
            job.access.read_only && stream.is_some() && !job.compact(),
        )
    };
    let mut permissions = rules(&Value::Null);
    let session = if let Some(id) = &job.resume {
        let path = format!("{url}/{}", rpc::percent_encode_segment(id));
        let existing = read_json(server.http.get(&path).query(&[("directory", &job.cwd)])).await?;
        session_id(&existing, job)?;
        permissions = rules(&existing["permission"]);
        if existing["permission"] != permissions {
            let patch_route = rpc::v1_routes::session_update(id, Some(&job.cwd));
            let updated = match read_json(
                server
                    .http
                    .request(
                        patch_route.method.clone(),
                        patch_route.url_for(&server.origin),
                    )
                    .json(&json!({"permission": permissions})),
            )
            .await
            {
                Ok(resp) if resp["permission"] == permissions => Some(resp),
                Ok(_) => {
                    let session =
                        read_json(server.http.get(&path).query(&[("directory", &job.cwd)])).await?;
                    (session["permission"] == permissions).then_some(session)
                }
                Err(err) if unsupported(&err) => None,
                Err(err) => return Err(err),
            };
            match updated {
                Some(session) => session,
                None => {
                    return Err("OpenCode permissions changed; fresh context required".into());
                }
            }
        } else {
            existing
        }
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
        return Err("OpenCode did not confirm restricted permissions".into());
    }
    running(job, state, id.clone()).await?;
    usage::opening(state, limit.or_else(|| catalog::limit(&session))).await?;
    *interrupt = Some(Interrupt {
        request: server
            .http
            .post(format!("{url}/{id}/abort"))
            .query(&[("directory", &job.cwd)]),
        events: None,
    });
    // SSE already reports intermediate messages. Bound the history read on that path.
    let history_limit = if stream.is_some() || job.compact() {
        "8"
    } else {
        "100"
    };
    let recent = || {
        read_json(
            server
                .http
                .get(format!("{url}/{id}/message"))
                .query(&[("directory", job.cwd.as_str()), ("limit", history_limit)]),
        )
    };
    let baseline = if job.resume.is_some() {
        recent().await.ok()
    } else {
        Some(json!([]))
    };
    if job.compact() {
        let baseline = baseline.ok_or("Cannot verify prior OpenCode summaries")?;
        state.compaction_started();
        let result = read_json(
            server
                .http
                .post(format!("{url}/{id}/summarize"))
                .query(&[("directory", &job.cwd)])
                .json(&json!({"providerID":slug.provider_id,"modelID":slug.model_id,"auto":false})),
        )
        .await?;
        if result != true {
            return Err("OpenCode did not confirm session summary".into());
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
        let mcp_body =
            rpc::build_opencode_v1_mcp_add_body("coop-code", &tools.session.endpoint, Some(&auth));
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
        &crate::provider_execution::plan_context::provider_prompt(job),
        &job.resolved_attachments,
        None,
        None,
        option_by_id(job, "variant"),
    );
    let mut reply = Reply::default();
    if let Some(messages) = baseline.as_ref().and_then(Value::as_array) {
        reply.prior_messages.extend(
            messages
                .iter()
                .filter_map(|m| m["info"]["id"].as_str())
                .map(str::to_owned),
        );
    }
    let mut recent_messages = None;
    let async_route = rpc::v1_routes::prompt_async(&id, Some(&job.cwd));
    let response = if let Some(stream) = stream {
        let mut raw = Value::Null;
        let request = server
            .http
            .request(
                async_route.method.clone(),
                async_route.url_for(&server.origin),
            )
            .json(&body);
        state.mark_prompt_dispatched();
        let sent_async = send_checked(request, Some(&mut raw)).await;
        if sent_async.is_ok() {
            reply::stream_v1_async(server, stream, &id, job, state, &mut reply).await?;
            recent_messages = Some(recent().await?);
            recent_messages
                .as_ref()
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter().rev().find(|m| {
                        m["info"]["role"] == "assistant"
                            && m["info"]["sessionID"] == id
                            && m["info"]["summary"] != true
                    })
                })
                .cloned()
                .ok_or("OpenCode did not return assistant message")?
        } else {
            if let Err(err) = sent_async
                && !unsupported(&err)
            {
                record_rejection(state, &raw, &err);
                return Err(err);
            }
            let request = server
                .http
                .post(format!("{url}/{id}/message"))
                .query(&[("directory", &job.cwd)])
                .json(&body);
            let mut rejection = Value::Null;
            // The unsupported async endpoint never dispatched a model request.
            state.mark_prompt_dispatched();
            let fallback =
                async { decode_json(send_checked(request, Some(&mut rejection)).await?).await };
            reply::stream_v1(server, job, stream, &id, state, &mut reply, fallback)
                .await
                .inspect_err(|err| record_rejection(state, &rejection, err))?
        }
    } else {
        let request = server
            .http
            .post(format!("{url}/{id}/message"))
            .query(&[("directory", &job.cwd)])
            .json(&body);
        state.mark_prompt_dispatched();
        decode_json(submit(state, request).await?).await?
    };
    state.end_output();
    let info = &response["info"];
    let current = info["summary"] != true
        && !info["id"]
            .as_str()
            .is_some_and(|mid| reply.prior_messages.contains(mid));
    if info["role"] == "assistant" && info["sessionID"] == id && current && !info["error"].is_null()
    {
        reply.usage.record(state, info).await?;
    }
    let mid = validate_message(&response, &id).inspect_err(|err| {
        if info["sessionID"] == id && !info["error"].is_null() {
            state.record_failure(info, err.as_reason().unwrap_or_default());
        }
    })?;
    if current {
        reply.final_parts(state, &response, mid).await?;
    }
    if let Some(baseline) = baseline {
        if recent_messages.is_none() {
            recent_messages = recent().await.ok();
        }
        if let Some(messages) = recent_messages {
            for summary in new_summaries(&baseline, &messages, &id) {
                finish_compaction(state, &summary).await?;
            }
            for item in new_assistants(&baseline, &messages, &id, mid) {
                reply.usage.capture(&mut state.compaction, item);
            }
        }
    }
    if current {
        reply.usage.final_message(&mut state.compaction, info);
    }
    state.publish_usage(true).await?;
    state.evaluate_budget(None)
}

// The recent list is ordered oldest first. Stop at this turn's final response,
// and exclude messages already present before a resumed prompt.
pub(super) fn new_assistants<'a>(
    before: &Value,
    after: &'a Value,
    session: &str,
    mid: &str,
) -> Vec<&'a Value> {
    let (Some(before), Some(after)) = (before.as_array(), after.as_array()) else {
        return vec![];
    };
    let prior: HashSet<_> = before
        .iter()
        .filter_map(|m| m["info"]["id"].as_str())
        .collect();
    let Some(last) = after
        .iter()
        .rposition(|m| m["info"]["id"] == mid && m["info"]["sessionID"] == session)
    else {
        return vec![];
    };
    after[..=last]
        .iter()
        .map(|m| &m["info"])
        .filter(|info| {
            info["sessionID"] == session
                && info["role"] == "assistant"
                && info["summary"] != true
                && info["id"].as_str().is_some_and(|id| !prior.contains(id))
        })
        .collect()
}

pub(super) fn new_summaries(before: &Value, after: &Value, session: &str) -> Vec<Value> {
    let (Some(before), Some(after)) = (before.as_array(), after.as_array()) else {
        return vec![];
    };
    let mut ids: HashSet<_> = before
        .iter()
        .filter_map(|m| m["info"]["id"].as_str())
        .collect();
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

fn validate_message<'a>(response: &'a Value, session: &str) -> Result<&'a str> {
    let info = &response["info"];
    if !info["error"].is_null() {
        let detail = extract_json_error(&info["error"])
            .unwrap_or_else(|| "OpenCode did not complete the message".to_owned());
        return Err(ProviderExecError::failed(detail));
    }
    if info["role"] != "assistant"
        || info["sessionID"] != session
        || !info["time"]["completed"].is_number()
    {
        return Err("OpenCode did not complete the message".into());
    }
    let id = info["id"].as_str().ok_or("missing OpenCode message")?;
    let parts = response["parts"]
        .as_array()
        .ok_or("missing OpenCode parts")?;
    if parts
        .iter()
        .any(|part| part["type"] == "text" && part["ignored"] != true && !part["text"].is_string())
    {
        return Err("missing OpenCode text".into());
    }
    Ok(id)
}

pub(super) fn v1_message(response: &Value, session: &str) -> Result<(String, String)> {
    let id = validate_message(response, session)?;
    let mut text = String::new();
    for part in response["parts"]
        .as_array()
        .ok_or("missing OpenCode parts")?
    {
        if part["type"] == "text" && part["ignored"] != true {
            append(
                &mut text,
                part["text"].as_str().ok_or("missing OpenCode text")?,
            )?;
        }
    }
    Ok((id.to_owned(), text))
}

fn unsupported(err: &ProviderExecError) -> bool {
    err.as_reason().is_some_and(|message| {
        message.starts_with("OpenCode HTTP 404:")
            || message.starts_with("OpenCode HTTP 405:")
            || matches!(
                message,
                "OpenCode request rejected (HTTP 404)" | "OpenCode request rejected (HTTP 405)"
            )
    })
}
