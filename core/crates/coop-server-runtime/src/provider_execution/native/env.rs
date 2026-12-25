//! Process env blacklist sanitization, bounded stderr tail capture, and native CLI argument/option helpers.
use super::*;
use tokio::io::AsyncReadExt;

const STDERR_TAIL_BYTES: usize = 8 * 1024;

pub(crate) fn sanitized_process_env(
    overrides: &[(String, String)],
    extra: &[(String, String)],
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    const BLOCKED: &[&str] = &[
        "ELECTRON_RUN_AS_NODE",
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "NODE_OPTIONS",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "BASH_ENV",
        "ENV",
    ];
    let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
        .filter(|(k, _)| {
            let name = k.to_string_lossy();
            !BLOCKED.iter().any(|b| name.eq_ignore_ascii_case(b))
        })
        .collect();
    for (k, v) in overrides.iter().chain(extra.iter()) {
        env.retain(|(ek, _)| !ek.to_string_lossy().eq_ignore_ascii_case(k));
        env.push((k.into(), v.into()));
    }
    env
}

pub(crate) fn spawn_stderr_tail(
    mut stderr: tokio::process::ChildStderr,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let mut tail = Vec::new();
        let mut buf = [0u8; 2048];
        while let Ok(n) = stderr.read(&mut buf).await {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&buf[..n]);
            if tail.len() > STDERR_TAIL_BYTES {
                let drop = tail.len() - STDERR_TAIL_BYTES;
                tail.drain(..drop);
            }
        }
        String::from_utf8_lossy(&tail).trim().to_owned()
    })
}

pub(in crate::provider_execution) fn supports_options(driver: &str, options: &Value) -> bool {
    if options.is_null() {
        return true;
    }
    let Some(options) = options.as_array() else {
        return false;
    };
    if options.is_empty() {
        return true;
    }
    let [one] = options.as_slice() else {
        return false;
    };
    let Some(value) = one["value"].as_str().filter(|v| {
        !v.is_empty() && v.len() <= 128 && !v.starts_with('-') && !v.contains(char::is_control)
    }) else {
        return false;
    };
    match (driver, one["id"].as_str()) {
        ("opencode", Some("variant")) => true,
        ("pi", Some("thinking")) => matches!(
            value,
            "off" | "minimal" | "low" | "medium" | "high" | "xhigh"
        ),
        ("fx" | "kiro" | "antigravity", Some("effort")) => true,
        ("grok", Some("reasoningEffort")) => true,
        ("kiro", Some("agent")) => true,
        _ => false,
    }
}

pub(super) fn option(job: &Job) -> Option<&str> {
    job.effective_selection()["options"][0]["value"].as_str()
}

pub(super) fn option_pair(job: &Job) -> Option<(&str, &str)> {
    let opt = &job.effective_selection()["options"][0];
    Some((opt["id"].as_str()?, opt["value"].as_str()?))
}

pub(super) fn full(job: &Job) -> bool {
    !job.access.read_only && job.access.mode == RuntimeMode::FullAccess
}

pub(super) fn arguments(program: &Program, job: &Job) -> Result<Vec<String>> {
    let args = match program.driver {
        "antigravity" => acp::ANTIGRAVITY_ACP_ARGS,
        "grok" => acp::grok_acp_spawn_args(Some(if job.access.read_only {
            RuntimeMode::ApprovalRequired
        } else {
            job.access.mode
        })),
        "kiro" => acp::KIRO_ACP_ARGS,
        "fx" => acp::FX_ACP_ARGS,
        "acpRegistry" => return Ok(program.args.clone()),
        "muse" => {
            return Ok(coop_provider_muse::launch::serve_args(
                job.access.mode,
                job.access.read_only,
                true,
            ));
        }
        "pi" => return pi::arguments(program, job),
        "cursor" => return cursor::arguments(job),
        _ => return Err("unknown provider protocol"),
    };
    Ok(args.iter().map(|s| s.to_string()).collect())
}

pub(super) fn model(job: &Job) -> Result<&str> {
    job.effective_selection()["model"]
        .as_str()
        .filter(|m| !m.starts_with('-') && !m.contains(char::is_control))
        .ok_or("invalid model")
}
