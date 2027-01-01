use super::*;
use crate::{GatewayError, ws_rpc::WsRpcOutcome, ws_rpc_settings::SettingsStore};
use coop_sqlite::SqliteKernel;
use serde::Deserialize;

pub(crate) fn supports(method: &str) -> bool {
    matches!(
        method,
        "preview.stopLocalServer"
            | "preview.open"
            | "preview.list"
            | "preview.close"
            | "preview.resize"
            | "preview.adjust"
            | "preview.pickElement"
            | "preview.cancelPickElement"
            | "preview.reportStatus"
            | "preview.reportProfiles"
            | "preview.clearProfile"
            | "subscribePreviewEvents"
            | "subscribeDiscoveredLocalServers"
            | "device.list"
            | "device.simlockIdentity"
            | "device.testHost"
            | "device.detail"
            | "device.action"
            | "device.configure"
            | "device.open"
            | "device.close"
            | "subscribeDeviceState"
    )
}

fn invalid(reason: impl Into<String>) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}
fn unavailable(reason: &str) -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: reason.into(),
    }
}

pub(super) fn dimensions(value: &Value) -> Result<(u64, u64), GatewayError> {
    if value["_tag"] == "fill" {
        return Ok((1280, 800));
    }
    let (Some(w), Some(h)) = (value["width"].as_u64(), value["height"].as_u64()) else {
        return Err(invalid("Missing viewport size"));
    };
    if !matches!(value["_tag"].as_str(), Some("freeform" | "preset"))
        || !(240..=3840).contains(&w)
        || !(240..=3840).contains(&h)
        || w * h > 3840 * 2160
    {
        return Err(invalid("Invalid viewport"));
    }
    Ok((w, h))
}

pub(crate) async fn dispatch(
    settings: &Arc<SettingsStore>,
    db: &Arc<SqliteKernel>,
    method: &str,
    p: &Value,
    caller: &AuthenticatedSession,
) -> Result<WsRpcOutcome, GatewayError> {
    Box::pin(dispatch_inner(settings, db, method, p, caller)).await
}

async fn dispatch_inner(
    settings: &Arc<SettingsStore>,
    db: &Arc<SqliteKernel>,
    method: &str,
    p: &Value,
    caller: &AuthenticatedSession,
) -> Result<WsRpcOutcome, GatewayError> {
    let scope = match method {
        "preview.list" | "subscribePreviewEvents" | "device.list" | "subscribeDeviceState" => {
            "orchestration:read"
        }
        "device.configure" | "device.simlockIdentity" | "device.testHost" => "settings:write",
        "device.detail" | "subscribeDiscoveredLocalServers" => "orchestration:read",
        "preview.stopLocalServer" => "terminal:operate",
        "device.open" | "device.close" | "device.action" => "orchestration:operate",
        _ => "preview:operate",
    };
    if caller.is_mcp_client || !caller.has_scope(scope) {
        return Err(GatewayError::Forbidden {
            reason: format!("{method} requires {scope}"),
        });
    }
    if method == "device.list"
        && (p.get("retryHostId").is_some_and(|v| !v.is_null())
            || p.get("updateTool").is_some_and(|v| !v.is_null()))
        && !caller.has_scope("orchestration:operate")
    {
        return Err(GatewayError::Forbidden {
            reason: "device.list mutation requires orchestration:operate".into(),
        });
    }
    if method == "device.simlockIdentity"
        && crate::project_mutation::contains_secret(p)
        && !caller.has_scope("providers:manage")
    {
        return Err(GatewayError::Forbidden {
            reason: "device.simlockIdentity with secret reference requires providers:manage".into(),
        });
    }
    match method {
        "subscribeDiscoveredLocalServers" => return super::configured::subscribe(p).await,
        "preview.stopLocalServer" => {
            let pid = p["pid"].as_u64().filter(|n| *n > 0);
            let port = p["port"].as_u64().filter(|n| (1..=65535).contains(n));
            let (Some(pid), Some(_port)) = (pid, port) else {
                return Err(invalid("Expected a positive PID and port"));
            };
            return stop_local_server(pid);
        }
        "device.simlockIdentity" => {
            return super::hosts::identity(settings, p)
                .await
                .map(WsRpcOutcome::Unary);
        }
        "device.testHost" => return super::hosts::ssh(p).await.map(WsRpcOutcome::Unary),
        "device.detail" | "device.action" => {
            return super::hosts::android(settings, p, method == "device.action")
                .await
                .map(WsRpcOutcome::Unary);
        }
        _ => {}
    }
    let tabs = &settings.preview;
    if method == "preview.reportProfiles" {
        return super::desktop::report_profiles(tabs, p);
    }
    if method == "preview.clearProfile" {
        let id = p["profileId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("Missing profile id"))?;
        let targets = tabs.server_profile(id);
        if targets.is_empty() {
            return Err(unavailable("No active server context for this profile"));
        }
        let mut locks = Vec::with_capacity(targets.len());
        for tab in &targets {
            locks.push(
                tab.controlled
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| unavailable("Profile busy"))?,
            );
        }
        let _locks = locks;
        for tab in targets {
            tab.request("clearProfile", json!({}))
                .await
                .map_err(unavailable)?;
        }
        return Ok(WsRpcOutcome::UnaryVoid);
    }
    if method == "subscribePreviewEvents" {
        let mut events = tabs.subscribe();
        let (tx, rx) = tokio::sync::mpsc::channel(32);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _=tx.closed()=>break,
                    next=events.recv()=>match next { Ok(value)=>if tx.send(value).await.is_err(){break},Err(_)=>break }
                }
            }
        });
        return Ok(WsRpcOutcome::LiveStream {
            initial_chunks: vec![],
            rx,
            is_terminal: false,
        });
    }
    let picking = matches!(method, "preview.pickElement" | "preview.cancelPickElement");
    if picking {
        let input = coop_preview_protocol::PreviewPickElementInput::deserialize(p)
            .map_err(|_| invalid("Invalid picker parameters"))?;
        if input.tab_id.encode_utf16().count() > 128
            || [input.thread_id, input.tab_id]
                .iter()
                .any(|s| s.is_empty() || s.trim() != s.as_str() || s.chars().any(char::is_control))
        {
            return Err(invalid("Invalid picker target"));
        }
    }
    let mut thread = "";
    if !matches!(
        method,
        "device.configure" | "device.list" | "subscribeDeviceState"
    ) {
        thread = p["threadId"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| invalid("Missing thread"))?;
        let id = thread.to_owned();
        let db = db.clone();
        let exists=tokio::task::spawn_blocking(move||db.read(move|conn|Ok(conn.query_row(
           "SELECT EXISTS (SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=? AND deleted_at IS NULL)",[id],|row|row.get::<_,bool>(0))?)))
           .await.map_err(|_|unavailable("Database unavailable"))?.map_err(|_|unavailable("Database unavailable"))?;
        if !exists {
            return Err(GatewayError::NotFound {
                reason: "Thread not found".into(),
            });
        }
    }
    if method.starts_with("device.") || method == "subscribeDeviceState" {
        return super::devices::dispatch(settings, method, p, thread).await;
    }
    if method == "preview.list" {
        let mut result = tabs
            .snapshot(thread, 0, usize::MAX)
            .await
            .map_err(unavailable)?;
        if let Some(obj) = result.as_object_mut() {
            obj.remove("nextCursor");
        }
        return Ok(WsRpcOutcome::Unary(result));
    }
    if method == "preview.close" {
        if p.get("tabId").is_some() && p["tabId"].as_str().is_none_or(str::is_empty) {
            return Err(invalid("Invalid tab id"));
        }
        tabs.close_tabs(thread, p["tabId"].as_str())
            .map_err(unavailable)?;
        return Ok(WsRpcOutcome::Unary(Value::Null));
    }
    let open = method == "preview.open";
    let tab = if open {
        if p["runtime"] == "desktop" {
            return super::desktop::open(tabs, thread, p, caller);
        }
        if p.get("runtime").is_some_and(|v| v != "server")
            || p.get("profileId")
                .is_some_and(|id| id != "incognito" && id != "default")
        {
            return Err(unavailable(
                "This browser host supports isolated server tabs only",
            ));
        }
        Tab::open(thread, &caller.session_id, tabs.extensions.clone())
            .await
            .map_err(unavailable)?
    } else {
        let id = p["tabId"]
            .as_str()
            .ok_or_else(|| invalid("Missing tab id"))?;
        tabs.find(thread, id)
            .ok_or_else(|| GatewayError::NotFound {
                reason: "Tab closed".into(),
            })?
    };
    if picking {
        if tab.desktop.is_some() {
            return Err(invalid("Desktop tabs require the desktop picker"));
        }
        let _control = tab
            .interactive_control(&caller.session_id)
            .ok_or_else(|| unavailable("Preview tab is busy"))?;
        if method == "preview.cancelPickElement" {
            tab.request("cancelPickElement", Value::Null)
                .await
                .map_err(unavailable)?;
            return Ok(WsRpcOutcome::UnaryVoid);
        }
        return tab
            .request("pickElement", Value::Null)
            .await
            .map(WsRpcOutcome::Unary)
            .map_err(unavailable);
    }
    if tab.desktop.is_some() {
        return super::desktop::update(tabs, &tab, method, p, caller);
    }
    if method == "preview.reportStatus" {
        return Err(GatewayError::Forbidden {
            reason: "Server navigation is host-controlled".into(),
        });
    }
    let _control = tab
        .controlled
        .clone()
        .try_acquire_owned()
        .map_err(|_| unavailable("Preview tab is busy"))?;
    if method == "preview.resize" || p.get("viewport").is_some() {
        let (width, height) = dimensions(&p["viewport"])?;
        tab.request(
            "resize",
            json!({"width":width,"height":height,"setting":p["viewport"]}),
        )
        .await
        .map_err(unavailable)?;
    }
    if let Some(scheme) = p.get("colorScheme") {
        if !matches!(scheme.as_str(), Some("light" | "dark" | "system")) {
            return Err(invalid("Invalid color scheme"));
        }
        tab.request("appearance", json!({"colorScheme":scheme}))
            .await
            .map_err(unavailable)?;
    }
    if let Some(zoom) = p.get("zoomFactor")
        && zoom.as_f64().is_none_or(|z| !(0.25..=5.).contains(&z))
    {
        return Err(invalid("Invalid zoom"));
    }
    if p.get("clear")
        .is_some_and(|v| v != "cache" && v != "cookies")
    {
        return Err(invalid("Invalid clearing target"));
    }
    if method == "preview.adjust" || p.get("zoomFactor").is_some() {
        tab.request("adjust",json!({"zoomFactor":p["zoomFactor"],"clear":p["clear"],"hardReload":p["hardReload"]==true})).await.map_err(unavailable)?;
    }
    if open && let Some(raw) = p.get("url") {
        let url = reqwest::Url::parse(raw.as_str().unwrap_or_default())
            .map_err(|_| invalid("Invalid URL"))?;
        if raw.as_str().is_none_or(|s| s.len() > 2048)
            || !matches!(url.scheme(), "http" | "https")
            || url.password().is_some()
            || !url.username().is_empty()
        {
            return Err(invalid("Only HTTP and HTTPS are supported"));
        }
        tab.request("navigate", json!({"url":url.as_str()}))
            .await
            .map_err(unavailable)?;
    }
    let mut snapshot = tab.snapshot().await.map_err(unavailable)?;
    if open {
        if let Some(reveal) = p["reveal"].as_bool() {
            snapshot["reveal"] = json!(reveal);
        }
        tabs.add(tab.clone()).map_err(unavailable)?;
    }
    tabs.emit(
        &tab,
        if open { "opened" } else { "resized" },
        Some(&snapshot),
    );
    Ok(WsRpcOutcome::Unary(snapshot))
}

#[cfg(windows)]
fn stop_local_server(_pid: u64) -> Result<WsRpcOutcome, GatewayError> {
    // Windows cannot signal an isolated POSIX process group.
    Err(unavailable("PreviewStopLocalServerError: unsupported"))
}

#[cfg(unix)]
fn stop_local_server(pid: u64) -> Result<WsRpcOutcome, GatewayError> {
    const SIGTERM: i32 = 15;
    const ESRCH: i32 = 3;
    unsafe extern "C" {
        fn getpid() -> i32;
        fn getpgrp() -> i32;
        fn getpgid(pid: i32) -> i32;
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let pid = i32::try_from(pid).map_err(|_| invalid("Invalid PID"))?;
    // SAFETY: POSIX process-group query for a validated positive PID.
    let pgid = unsafe { getpgid(pid) };
    if pgid < 0 {
        return Err(unavailable(
            if std::io::Error::last_os_error().raw_os_error() == Some(ESRCH) {
                "PreviewStopLocalServerError: not-found"
            } else {
                "PreviewStopLocalServerError: signal-failed"
            },
        ));
    }
    // SAFETY: POSIX self PID / process-group queries have no preconditions.
    let (self_pid, self_pgrp) = unsafe { (getpid(), getpgrp()) };
    if pid == 1 || pid == self_pid || pgid <= 1 || pgid == self_pgrp {
        return Err(unavailable("PreviewStopLocalServerError: shared-group"));
    }
    // SAFETY: sends SIGTERM only to an isolated non-host POSIX process group.
    if unsafe { kill(-pgid, SIGTERM) } != 0 {
        return Err(unavailable(
            if std::io::Error::last_os_error().raw_os_error() == Some(ESRCH) {
                "PreviewStopLocalServerError: not-found"
            } else {
                "PreviewStopLocalServerError: signal-failed"
            },
        ));
    }
    Ok(WsRpcOutcome::UnaryVoid)
}
