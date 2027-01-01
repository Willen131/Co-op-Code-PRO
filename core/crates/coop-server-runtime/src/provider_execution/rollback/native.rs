//! Compare the complete projected suffix with the live Codex turns before reverting it.
use super::super::codex::{read, request, send};
use super::super::exec_error::{ExecResult, ProviderExecError, redact_secrets};
use coop_process_guard::{GuardedChild, SpawnSpec};
use coop_provider_codex::{
    CODEX_CLIENT_INFO_NAME, InboundFrame, InitializeGate, JsonRpcRouter, codex_app_server_args,
};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader},
    time::timeout,
};

type Result<T> = ExecResult<T>;

async fn call(
    rpc: &JsonRpcRouter,
    w: &mut (impl AsyncWrite + Unpin),
    r: &mut BufReader<impl AsyncRead + Unpin>,
    method: &str,
    params: Value,
) -> Result<Value> {
    request(rpc, w, method, params).await?;
    loop {
        match read(rpc, r).await? {
            InboundFrame::Response {
                method: Some(m),
                result: Some(v),
                ..
            } if m == method => return Ok(v),
            InboundFrame::Notification { .. } => {}
            _ => return Err("unexpected Codex rollback response".into()),
        }
    }
}

pub(super) async fn session(
    id: &str,
    ids: &[String],
    w: &mut (impl AsyncWrite + Unpin),
    r: &mut BufReader<impl AsyncRead + Unpin>,
    before_revert: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let rpc = &JsonRpcRouter::new(8 * 1024 * 1024);
    call(
        rpc,
        w,
        r,
        "initialize",
        InitializeGate::build_initialize_params(
            CODEX_CLIENT_INFO_NAME,
            "Co-op Code",
            env!("CARGO_PKG_VERSION"),
        ),
    )
    .await?;
    send(
        w,
        rpc.encode_notification("initialized", None)
            .map_err(|_| "Codex handshake failed")?,
    )
    .await?;
    let resumed=call(rpc,w,r,"thread/resume",json!({"threadId":id,"excludeTurns":true,"sandbox":"read-only","approvalPolicy":"untrusted"})).await?;
    if resumed["thread"]["id"] != id {
        return Err("Codex resumed a different thread".into());
    }
    if resumed["thread"]["historyMode"] == "legacy" {
        return Err("legacy Codex history does not support rollback".into());
    }
    let mut seen = HashSet::new();
    let mut cursor = None::<String>;
    let mut remain = ids;
    while !remain.is_empty() {
        if !seen.insert(cursor.clone()) {
            return Err("Codex repeated history cursor".into());
        }
        let page=call(rpc,w,r,"thread/turns/list",json!({"threadId":id,"cursor":cursor,"limit":remain.len().min(100),"sortDirection":"desc","itemsView":"summary"})).await?;
        for turn in page["data"]
            .as_array()
            .ok_or("missing Codex turn history")?
        {
            let Some((expected, next)) = remain.split_first() else {
                return Err("unexpected additional Codex turn".into());
            };
            if turn["id"] != *expected {
                return Err("Codex turn history has changed".into());
            }
            remain = next;
        }
        cursor = page["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() && !remain.is_empty() {
            return Err("incomplete Codex turn history".into());
        }
    }
    let before = ids.last().ok_or("missing Codex rollback boundary")?;
    before_revert()?;
    let result = call(
        rpc,
        w,
        r,
        "thread/revert",
        json!({"threadId":id,"beforeTurnId":before}),
    )
    .await?;
    if result["thread"]["id"] != id {
        return Err("unexpected reverted thread".into());
    }
    Ok(())
}

pub(super) async fn rewind(
    exe: &Path,
    id: &str,
    ids: &[String],
    home: Option<&Path>,
    variables: &[(String, String)],
    before_revert: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut child = GuardedChild::spawn(SpawnSpec {
        program: exe.to_owned(),
        args: codex_app_server_args(&[])
            .into_iter()
            .map(Into::into)
            .collect(),
        cwd: None,
        env_clear: true,
        envs: super::super::codex::environment(home, variables, true)?,
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    })
    .map_err(|_| "Codex rollback launch failed")?;
    let mut w = child.take_stdin().ok_or("missing Codex stdin")?;
    let mut r = BufReader::new(child.take_stdout().ok_or("missing Codex stdout")?);
    let mut drain =
        super::super::native::spawn_stderr_tail(child.take_stderr().ok_or("missing Codex stderr")?);
    let result = timeout(
        Duration::from_secs(90),
        session(id, ids, &mut w, &mut r, before_revert),
    )
    .await
    .unwrap_or_else(|_| Err(ProviderExecError::from("Codex rollback timed out")));
    drop(w);
    drop(r);
    let reaped =
        tokio::task::spawn_blocking(move || child.kill_tree_and_wait(Duration::from_secs(5))).await;
    let tail = match timeout(Duration::from_millis(250), &mut drain).await {
        Ok(joined) => joined.unwrap_or_default(),
        Err(_) => {
            drain.abort();
            let _ = drain.await;
            String::new()
        }
    };
    reaped
        .map_err(|_| "Codex guard join failed")?
        .map_err(|_| "Codex guard cleanup failed")?;
    result.map_err(|err| rollback_error(err, tail, variables))
}

fn rollback_error(
    err: ProviderExecError,
    mut tail: String,
    variables: &[(String, String)],
) -> ProviderExecError {
    let ProviderExecError::Failed(mut message) = err else {
        return err;
    };
    // Sanitize labels before an unrelated short environment value can change them.
    tail = redact_secrets(&tail);
    // Providers may print the raw value without an identifiable credential prefix.
    for (_, value) in variables.iter().filter(|(_, v)| !v.is_empty()) {
        message = message.replace(value, "…");
        tail = tail.replace(value, "…");
    }
    ProviderExecError::failed(message).with_stderr(&tail)
}

#[cfg(test)]
#[test]
fn rollback_error_redacts_instance_values_and_keeps_the_cause() {
    let err = rollback_error(
        ProviderExecError::failed("failed with private-value"),
        format!(
            "{}\nprivate-value Bearer confidential invalid session",
            "x".repeat(8000)
        ),
        &[("UNUSUAL_NAME".into(), "private-value".into())],
    );
    let message = err.to_string();
    assert!(message.ends_with("Bearer [REDACTED] invalid session"));
    assert!(!message.contains("private-value"));
    assert!(!message.contains("confidential"));
}

#[cfg(all(test, windows))]
#[tokio::test]
async fn rollback_reports_redacted_diagnostics_from_a_failing_launcher()
-> crate::provider_execution::tests::TestResult {
    use crate::provider_execution::tests::Fixture;
    let dir =
        Fixture(std::env::temp_dir().join(format!("rollback-{:032x}", rand::random::<u128>())));
    std::fs::create_dir(&dir.0)?;
    let launcher = dir.0.join("failed launch.cmd");
    std::fs::write(
        &launcher,
        format!(
            "@echo off\r\n{}\r\necho %INSTANCE_KEY% token=private-code launch failed 1>&2\r\nexit /b 1\r\n",
            "echo earlier diagnostics 1>&2\r\n".repeat(512),
        ),
    )?;
    let err = rewind(
        &launcher,
        "thread",
        &["turn".into()],
        None,
        &[("INSTANCE_KEY".into(), "private-value".into())],
        || Err("unexpected file restoration".into()),
    )
    .await
    .err()
    .ok_or("failed launcher succeeded")?;
    let message = err.to_string();
    assert!(
        message.contains("token=[REDACTED] launch failed"),
        "{message}"
    );
    assert!(!message.contains("private-"));
    assert!(message.len() <= 4096);
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn pagination_must_match_the_recorded_native_suffix_before_reverting() -> Result<()> {
    let frames = br#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"native"}}}
{"id":3,"result":{"data":[{"id":"newer"}],"nextCursor":"next"}}
{"id":4,"result":{"data":[{"id":"older"}],"nextCursor":null}}
{"id":5,"result":{"thread":{"id":"native"}}}
"#;
    for (expected, ok) in [("older", true), ("unrelated", false)] {
        let mut sent = Vec::new();
        let mut applied = false;
        let outcome = session(
            "native",
            &["newer".into(), expected.into()],
            &mut sent,
            &mut BufReader::new(&frames[..]),
            || {
                applied = true;
                Ok(())
            },
        )
        .await;
        assert_eq!(outcome.is_ok(), ok);
        assert_eq!(applied, ok);
        let sent = std::str::from_utf8(&sent).map_err(|_| "invalid utf8")?;
        assert_eq!(sent.contains("thread/revert"), ok);
        assert_eq!(sent.contains(r#""beforeTurnId":"older""#), ok);
    }
    Ok(())
}
