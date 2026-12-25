//! Compare the complete projected suffix with the live Codex turns before reverting it.
use super::super::codex::{read, request, send};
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

type Result<T> = std::result::Result<T, &'static str>;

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
            _ => return Err("unexpected Codex rollback response"),
        }
    }
}

async fn session(
    id: &str,
    ids: &[String],
    w: &mut (impl AsyncWrite + Unpin),
    r: &mut BufReader<impl AsyncRead + Unpin>,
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
        return Err("Codex resumed a different thread");
    }
    let mut seen = HashSet::new();
    let mut cursor = None::<String>;
    let mut remain = ids;
    while !remain.is_empty() {
        if !seen.insert(cursor.clone()) {
            return Err("Codex repeated history cursor");
        }
        let page=call(rpc,w,r,"thread/turns/list",json!({"threadId":id,"cursor":cursor,"limit":remain.len().min(100),"sortDirection":"desc","itemsView":"summary"})).await?;
        for turn in page["data"]
            .as_array()
            .ok_or("missing Codex turn history")?
        {
            let Some((expected, next)) = remain.split_first() else {
                return Err("unexpected additional Codex turn");
            };
            if turn["id"] != *expected {
                return Err("Codex turn history has changed");
            }
            remain = next;
        }
        cursor = page["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() && !remain.is_empty() {
            return Err("incomplete Codex turn history");
        }
    }
    let before = ids.last().ok_or("missing Codex rollback boundary")?;
    let result = call(
        rpc,
        w,
        r,
        "thread/revert",
        json!({"threadId":id,"beforeTurnId":before}),
    )
    .await?;
    if result["thread"]["id"] != id {
        return Err("unexpected reverted thread");
    }
    Ok(())
}

pub(super) async fn rewind(exe: &Path, id: &str, ids: &[String],home:Option<&Path>, variables: &[(String, String)]) -> Result<()> {
    let mut child = GuardedChild::spawn(SpawnSpec {
        program: exe.to_owned(),
        args: codex_app_server_args(&[])
            .into_iter()
            .map(Into::into)
            .collect(),
        cwd: None,
        env_clear: home.is_some(),
        envs: super::super::codex::environment(home)?.into_iter()
            .chain(variables.iter().map(|(k,v)| (k.into(),v.into()))).collect(),
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    })
    .map_err(|_| "Codex rollback launch failed")?;
    let mut w = child.take_stdin().ok_or("missing Codex stdin")?;
    let mut r = BufReader::new(child.take_stdout().ok_or("missing Codex stdout")?);
    let mut stderr = child.take_stderr().ok_or("missing Codex stderr")?;
    let drain = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
    });
    let result = timeout(Duration::from_secs(90), session(id, ids, &mut w, &mut r))
        .await
        .unwrap_or(Err("Codex rollback timed out"));
    drop(w);
    let reaped =
        tokio::task::spawn_blocking(move || child.kill_tree_and_wait(Duration::from_secs(5))).await;
    drain.abort();
    reaped
        .map_err(|_| "Codex guard join failed")?
        .map_err(|_| "Codex guard cleanup failed")?;
    result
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
        let outcome = session(
            "native",
            &["newer".into(), expected.into()],
            &mut sent,
            &mut BufReader::new(&frames[..]),
        )
        .await;
        assert_eq!(outcome.is_ok(), ok);
        let sent = std::str::from_utf8(&sent).map_err(|_| "invalid utf8")?;
        assert_eq!(sent.contains("thread/revert"), ok);
        assert_eq!(sent.contains(r#""beforeTurnId":"older""#), ok);
    }
    Ok(())
}
