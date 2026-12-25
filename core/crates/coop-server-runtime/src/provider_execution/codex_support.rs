//! Codex options validation, turn parameter construction, managed environment, and error classification.
use super::{Job, mcp_apps};
use crate::EventSink;
use coop_provider_codex::{TurnStartParamsInput, build_turn_start_params};
use serde_json::{Value, json};
use std::path::Path;

pub(in crate::provider_execution) fn supported_options(v: &Value) -> bool {
    v.is_null()
        || v.as_array().is_some_and(|a| {
            a.len() <= 1
                && a.iter().all(|o| {
                    o["id"] == "reasoningEffort"
                        && matches!(
                            o["value"].as_str(),
                            Some("none" | "minimal" | "low" | "medium" | "high" | "xhigh")
                        )
                })
        })
}

pub(super) fn turn_params(job: &Job, thread_id: String, sink: &EventSink) -> Value {
    let selection = job.effective_selection();
    build_turn_start_params(&TurnStartParamsInput {
        thread_id,
        input: std::iter::once(json!({"type":"text","text":job.text,"text_elements":[]}))
            .chain(
                job.images
                    .iter()
                    .map(|p| json!({"type":"localImage","path":p})),
            )
            .collect(),
        cwd: Some(job.cwd.clone()),
        model: selection["model"].as_str().map(str::to_owned),
        summary: None,
        runtime_mode: job.access.mode,
        interaction_mode: job.access.interaction,
        read_only: job.access.read_only,
        approval_policy: None,
        sandbox_policy: None,
        effort: selection["options"][0]["value"].as_str().map(str::to_owned),
        service_tier: None,
        collaboration_mode: None,
        additional_context: mcp_apps::context(sink, &job.thread),
        cyber_access_program: None,
    })
}

pub(in crate::provider_execution) fn environment(
    home: Option<&Path>,
) -> std::result::Result<Vec<(std::ffi::OsString, std::ffi::OsString)>, &'static str> {
    let Some(home) = home else { return Ok(vec![]) };
    let creds = home.join("auth.json");
    if !creds
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && !m.is_symlink() && m.len() > 0)
    {
        return Err("Managed Codex sign-in required");
    }
    let mut env: Vec<_> = [
        "PATH",
        "SystemRoot",
        "ComSpec",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "HOME",
        "LOCALAPPDATA",
        "APPDATA",
        "PATHEXT",
        "WINDIR",
        "LANG",
        "LC_ALL",
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value)))
    .collect();
    env.push(("CODEX_HOME".into(), home.as_os_str().to_owned()));
    Ok(env)
}

pub(super) fn terminal_failure(info: &Value) -> Option<(&'static str, &'static str)> {
    for code in ["usageLimitExceeded", "rateLimitExceeded"] {
        if info == code || info.get(code).is_some() {
            return Some(("usage_limit", code));
        }
    }
    if info["responseTooManyFailedAttempts"]["httpStatusCode"] == 429 {
        return Some(("usage_limit", "responseTooManyFailedAttempts"));
    }
    for code in [
        "responseStreamDisconnected",
        "responseStreamConnectionFailed",
        "httpConnectionFailed",
    ] {
        if info[code].is_object() && info[code]["httpStatusCode"].is_null() {
            return Some(("transport_error", code));
        }
    }
    None
}
