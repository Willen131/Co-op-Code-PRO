//! OpenCode approvals and user input on the shared SSE feed.
use super::*;
use rpc::OpenCodeGeneration::{V1, V2};
use rpc::OpenCodeRequest;

mod form;
pub(super) mod grants;

fn v1_request(server: &Server, route: rpc::OpenCodeV1Route) -> RequestBuilder {
    let url = route.url_for(&server.origin);
    server.http.request(route.method, url)
}

pub(super) async fn v1_interaction(
    server: &Server,
    session: &str,
    job: &Job,
    state: &mut Turn<'_>,
    event: &Value,
) -> Result {
    let kind = event["type"].as_str().unwrap_or_default();
    if !matches!(kind, "permission.asked" | "question.asked") {
        return Ok(());
    }
    let Some(req) = rpc::opencode_request(kind, &event["properties"]) else {
        return Ok(());
    };
    if req.session != session || event.get("sessionID").is_some_and(|outer| outer != session) {
        return Ok(());
    }
    respond(server, job, state, V1, kind, req).await
}

fn question_response(
    server: &Server,
    id: &str,
    dir: Option<&str>,
    answers: Option<Vec<Vec<String>>>,
) -> RequestBuilder {
    match answers {
        Some(ordered) => v1_request(server, rpc::v1_routes::question_reply(id, dir))
            .json(&json!({"answers":ordered})),
        None => v1_request(server, rpc::v1_routes::question_reject(id, dir)),
    }
}

pub(super) async fn respond(
    server: &Server,
    job: &Job,
    state: &mut Turn<'_>,
    version: OpenCodeGeneration,
    kind: &str,
    req: OpenCodeRequest<'_>,
) -> Result {
    // Include native rule updates and the HTTP acknowledgement in the wait.
    state.approval_started(req.id);
    let result = async {
        let dir = Some(job.cwd.as_str());
        let request = if kind == "permission.asked" {
            let body = decide(server, job, state, version, &req).await?;
            match version {
                V1 => v1_request(
                    server,
                    rpc::v1_routes::permission_request_reply(req.id, dir),
                ),
                V2 => server.request(rpc::extra_routes::permission_reply(req.session, req.id)),
            }
            .json(&body)
        } else if version == V1 {
            let questions = req.payload.get("questions").unwrap_or(req.payload);
            let answers = form::collect(job, state, questions).await?;
            question_response(server, req.id, dir, answers.map(|a| a.ordered))
        } else {
            let answer = form::ask(job, state, req.payload).await?;
            let (route, body) = form_response(req.session, req.id, answer);
            server.request(route).json(&body)
        };
        send(request).await.map(|_| ())
    }
    .await;
    state.approval_finished(req.id);
    result
}

fn form_response(session: &str, id: &str, answer: Option<Value>) -> (OpenCode2Route, Value) {
    match answer {
        Some(fields) => (
            rpc::extra_routes::form_reply(session, id),
            rpc::build_v2_form_reply_body(fields),
        ),
        None => (
            rpc::extra_routes::form_cancel(session, id),
            rpc::build_v2_form_cancel_body(None),
        ),
    }
}

fn permission_body(version: OpenCodeGeneration, decision: Option<&str>) -> Value {
    let reply = match decision {
        Some("accept" | "acceptForSession") => "once",
        Some("acceptAlways") => "always",
        _ => "reject",
    };
    let mut body = match version {
        V1 => json!({"reply":reply}),
        V2 => json!({"decision":reply}),
    };
    if decision == Some("decline") {
        body["message"] = json!("The user declined this request.");
    }
    body
}

struct Approval<'a> {
    prompt: String,
    action: &'a str,
    patterns: Option<&'a [Value]>,
}

fn resources(value: &Value) -> Option<&[Value]> {
    match value {
        Value::Null => Some(&[]),
        Value::String(s) if s.trim().is_empty() => Some(&[]),
        Value::String(_) => Some(std::slice::from_ref(value)),
        Value::Array(items)
            if items
                .iter()
                .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty())) =>
        {
            Some(items)
        }
        _ => None,
    }
}

fn approval(version: OpenCodeGeneration, p: &Value) -> Option<Approval<'_>> {
    let (action_key, resource_keys, saved_key) = match version {
        V1 => (
            "permission",
            ["patterns", "resources", "resource"],
            "always",
        ),
        V2 => ("action", ["resources", "resource", "patterns"], "save"),
    };
    let native_action = p[action_key].as_str().filter(|s| !s.trim().is_empty());
    let title = p["title"].as_str().filter(|s| !s.trim().is_empty());
    let action = native_action.or(title)?;
    let mut prompt = format!("OpenCode {action}");
    for key in resource_keys {
        let items = resources(&p[key])?;
        if !items.is_empty() {
            prompt.push_str(&format!(" {}", p[key]));
            break;
        }
    }
    if let Some(title) = title.filter(|s| *s != action) {
        prompt.push_str(&format!("\n{title}"));
    }
    if let Some(message) = p["message"].as_str() {
        prompt.push_str(&format!("\n{message}"));
    }
    // Never turn a display title or a concrete resource into an allow rule.
    let patterns = resources(&p[saved_key])
        .filter(|items| !items.is_empty() && items.len() <= 256 && native_action.is_some());
    if patterns.is_some() {
        let scope = match version {
            V1 => "across sessions",
            V2 => "for this project",
        };
        prompt.push_str(&format!(
            "\nProposed rules for {action} {}. Always allow saves these {scope}.",
            p[saved_key]
        ));
    }
    Some(Approval {
        prompt,
        action,
        patterns,
    })
}

// A title can contain arbitrary tool output. Only the protocol action and
// one concrete skill identifier can authorize a read-only question.
fn skill_read(version: OpenCodeGeneration, payload: &Value) -> Option<&str> {
    let (key, other) = match version {
        V1 => ("permission", "action"),
        V2 => ("action", "permission"),
    };
    if payload[key] != "skill" || !payload[other].is_null() {
        return None;
    }
    let mut target = None;
    for field in ["patterns", "resources", "resource"] {
        for item in resources(&payload[field])? {
            let name = item.as_str()?;
            if target.is_some() || !crate::provider_execution::admit::valid_skill_name(name) {
                return None;
            }
            target = Some(name);
        }
    }
    target
}

async fn decide(
    server: &Server,
    job: &Job,
    state: &mut Turn<'_>,
    version: OpenCodeGeneration,
    req: &OpenCodeRequest<'_>,
) -> Result<Value> {
    state.mark_meaningful_progress();
    if full(job) {
        return Ok(permission_body(version, Some("accept")));
    }
    if job.access.read_only {
        let Some(name) = skill_read(version, req.payload).filter(|_| !job.compact()) else {
            return Ok(permission_body(version, None));
        };
        let prompt = format!("OpenCode read skill {name}");
        let accepted = permission::ask(job, state, "opencode", &prompt).await?;
        return Ok(permission_body(version, accepted.then_some("accept")));
    }
    let Some(approval) = approval(version, req.payload) else {
        return Ok(permission_body(version, None));
    };
    let choices = if approval.patterns.is_some() {
        permission::PERSISTENT
    } else {
        permission::ONCE
    };
    let decision =
        permission::ask_decision(job, state, "opencode", &approval.prompt, choices).await?;
    if decision.as_deref() == Some("acceptForSession")
        && let Some(patterns) = approval.patterns
        && grants::update(
            server,
            version,
            &job.cwd,
            req.session,
            approval.action,
            patterns,
        )
        .await
        .is_err()
    {
        // An older server may not expose writable session permissions. The
        // current request is still approved, with no project-level fallback.
        tracing::warn!("OpenCode session rule update unavailable, allowing this request once");
    }
    Ok(permission_body(version, decision.as_deref()))
}

#[cfg(test)]
mod tests;
