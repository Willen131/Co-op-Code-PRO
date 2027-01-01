//! Reverse RPCs are only live during the owning prompt.
use super::*;
use acp::ClientRequest;
use std::collections::HashSet;

pub(super) fn matches_owner(frame: &Value, active: &str) -> bool {
    let params = &frame["params"];
    [params, &params["_meta"], frame, &frame["_meta"]]
        .iter()
        .all(|scope| {
            ["sessionId", "session_id"]
                .iter()
                .all(|key| scope.get(*key).is_none_or(|owner| owner == active))
        })
}

fn claim(frame: &Value, session: Option<&str>, seen: &mut HashSet<String>) -> bool {
    let Some(active) = session.filter(|s| !s.trim().is_empty()) else {
        return false;
    };
    let params = &frame["params"];
    // Informational prompts may omit sessionId on a dedicated agent pipe.
    // Never infer ownership for approval requests or ignore conflicting owners.
    let implicit = matches!(
        frame["method"]
            .as_str()
            .and_then(|m| ClientRequest::classify("", m)),
        Some(ClientRequest::Elicitation | ClientRequest::UserInput)
    );
    (implicit || params.get("sessionId").is_some())
        && matches_owner(frame, active)
        && acp::is_root_frame(frame)
        && !stream::is_replay(frame)
        && seen.len() < 1024
        && seen.insert(frame["id"].to_string())
}

fn valid_id(id: &Value) -> bool {
    id.is_i64()
        || id
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.len() <= 256)
}

fn question_list(params: &Value) -> Option<Value> {
    if let Some(list) = params.get("questions") {
        return list
            .as_array()
            .filter(|qs| (1..=64).contains(&qs.len()))
            .map(|_| list.clone());
    }
    match params.get("question") {
        Some(q @ Value::Object(_)) => Some(json!([q])),
        Some(Value::String(_)) => Some(json!([params])),
        None if questions::prompt(params).is_some() => Some(json!([params])),
        _ => None,
    }
}

struct GrokKey<'a> {
    text: &'a str,
    multi: bool,
}

fn grok_keys(questions: &Value) -> Option<Vec<GrokKey<'_>>> {
    let mut seen = HashSet::new();
    questions
        .as_array()?
        .iter()
        .map(|q| {
            let text = questions::prompt(q)
                .filter(|text| !text.trim().is_empty() && seen.insert(*text))?;
            Some(GrokKey {
                text,
                multi: q["multiSelect"] == true
                    || q["multiple"] == true
                    || q["allowMultiple"] == true,
            })
        })
        .collect()
}

fn question_result(keys: Option<Vec<GrokKey<'_>>>, answers: Option<questions::Answers>) -> Value {
    let Some(keys) = keys else {
        return json!({"answers":answers.map(|a| a.fields)});
    };
    let Some(answers) = answers else {
        return json!({"outcome":"cancelled"});
    };
    let mut fields = json!({});
    for (key, values) in keys.into_iter().zip(answers.ordered) {
        fields[key.text] = match values.as_slice() {
            [] => continue,
            [one] if !key.multi => json!(one),
            _ => json!(values),
        };
    }
    json!({"outcome":"accepted","answers":fields,"annotations":{}})
}

fn exit_plan_reply(id: Value, approved: bool) -> Value {
    if approved {
        acp::build_jsonrpc_response(id, json!({"outcome":"approved"}))
    } else {
        // Some CLI versions treat any successful JSON-RPC result as consent.
        acp::build_jsonrpc_error(id, -32000, "Plan not approved", None)
    }
}

pub(super) async fn respond(
    ctx: Option<&mut Prompt<'_, '_>>,
    seen: &mut HashSet<String>,
    method: &str,
    frame: &Value,
) -> Result<Value> {
    let id = &frame["id"];
    if !valid_id(id) {
        return Ok(acp::build_jsonrpc_error(
            Value::Null,
            -32600,
            "Invalid request id",
            None,
        ));
    }
    let id = id.clone();
    let params = &frame["params"];
    let driver = ctx.as_ref().map_or("", |p| p.driver);
    let Some(kind) = ClientRequest::classify(driver, method) else {
        return Ok(acp::build_jsonrpc_error(
            id,
            -32601,
            "Unsupported client operation",
            None,
        ));
    };
    let invalid = || acp::build_jsonrpc_error(id.clone(), -32602, "Invalid client request", None);
    let Some(ctx) = ctx.filter(|ctx| {
        !*ctx.job.cancel.borrow() && claim(frame, ctx.state.thread_id.as_deref(), seen)
    }) else {
        return Ok(if kind == ClientRequest::Permission {
            acp::build_jsonrpc_response(id, acp::build_permission_response(None, &[]))
        } else {
            invalid()
        });
    };
    ctx.state.end_output();
    let result = match kind {
        ClientRequest::Permission => {
            permission::respond(ctx.job, ctx.state, driver, params).await?
        }
        ClientRequest::UserInput | ClientRequest::GrokQuestion => {
            let Some(list) = question_list(params) else {
                return Ok(invalid());
            };
            let keys = if kind == ClientRequest::GrokQuestion {
                let Some(keys) = grok_keys(&list) else {
                    return Ok(invalid());
                };
                Some(keys)
            } else {
                None
            };
            let Ok(normalized) = questions::normalize_questions(&list) else {
                tracing::warn!("Invalid or sensitive ACP user input request");
                return Ok(invalid());
            };
            let answers = questions::ask_normalized(ctx.job, ctx.state, normalized).await?;
            question_result(keys, answers)
        }
        ClientRequest::GrokExitPlan if ctx.job.access.tagged_read_only => {
            return Ok(exit_plan_reply(id, false));
        }
        ClientRequest::GrokExitPlan => {
            let plan = [
                &params["planContent"],
                &params["plan"],
                &params["input"]["plan"],
                &params["message"],
            ]
            .into_iter()
            .find_map(Value::as_str)
            .unwrap_or_default();
            let prompt = format!("Exit plan mode and start implementation?\n\n{plan}");
            let approved = permission::ask(ctx.job, ctx.state, driver, &prompt).await?;
            return Ok(exit_plan_reply(id, approved));
        }
        ClientRequest::Elicitation => {
            if !elicitation::is_form(params) {
                tracing::warn!(
                    "ACP elicitation requires an informational object form without a URL"
                );
                return Ok(invalid());
            }
            match elicitation::ask(ctx.job, ctx.state, params).await? {
                Some(content) => json!({"action":"accept","content":content}),
                None => json!({"action":"cancel"}),
            }
        }
    };
    Ok(acp::build_jsonrpc_response(id, result))
}

#[cfg(test)]
#[path = "requests/tests.rs"]
mod tests;
