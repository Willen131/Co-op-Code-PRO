//! Desktop clients report navigation for tabs they own. A server tab never accepts such reports.
use super::*;
use crate::{GatewayError, ws_rpc::WsRpcOutcome};
type Reply = Result<WsRpcOutcome, GatewayError>;
fn bad() -> GatewayError {
    GatewayError::BadRequest {
        reason: "Invalid preview state".into(),
    }
}

fn valid_profile(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        !s.trim().is_empty() && s.encode_utf16().count() <= 64 && !s.chars().any(char::is_control)
    })
}

pub(super) fn report_profiles(tabs: &Tabs, p: &Value) -> Reply {
    let mut seen = std::collections::BTreeSet::new();
    let profiles = p["profiles"]
        .as_array()
        .filter(|a| a.len() <= 24)
        .ok_or_else(bad)?;
    for profile in profiles {
        if !valid_profile(&profile["id"])
            || !seen.insert(profile["id"].as_str().ok_or_else(bad)?)
            || profile["name"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty() || s.encode_utf16().count() > 48)
            || !matches!(profile["kind"].as_str(), Some("incognito" | "persistent"))
        {
            return Err(bad());
        }
    }
    // The client reports custom profiles only. Built-in partitions always exist.
    let default = p["defaultProfileId"].as_str().ok_or_else(bad)?;
    if (!matches!(default, "default" | "incognito") && !seen.contains(default))
        || p.get("recordingFrameRate")
            .is_some_and(|v| !matches!(v.as_u64(), Some(30 | 60)))
    {
        return Err(bad());
    }
    *tabs.profiles.lock() = json!({"profiles":profiles,"defaultProfileId":p["defaultProfileId"]});
    Ok(WsRpcOutcome::UnaryVoid)
}

fn http_url(v: &Value) -> Result<String, GatewayError> {
    let s = v.as_str().filter(|s| s.len() <= 2048).ok_or_else(bad)?;
    let url = reqwest::Url::parse(s).map_err(|_| bad())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.password().is_some()
        || !url.username().is_empty()
    {
        return Err(bad());
    }
    Ok(url.to_string())
}

pub(super) fn update(
    tabs: &Tabs,
    tab: &Arc<Tab>,
    method: &str,
    p: &Value,
    caller: &AuthenticatedSession,
) -> Reply {
    let _lease = tab
        .controlled
        .clone()
        .try_acquire_owned()
        .map_err(|_| bad())?;
    let mut stored = tab.desktop.as_ref().ok_or_else(bad)?.lock();
    let mut snapshot = stored.clone();
    let kind = match method {
        "preview.open" => {
            if let Some(url) = p.get("url") {
                snapshot["navStatus"] = json!({"_tag":"Loading","url":http_url(url)?,"title":""});
            }
            if let Some(reveal) = p["reveal"].as_bool() {
                snapshot["reveal"] = json!(reveal);
            }
            "opened"
        }
        "preview.reportStatus" => {
            if tab.owner != caller.session_id {
                return Err(GatewayError::Forbidden {
                    reason: "Only the desktop tab owner can report navigation".into(),
                });
            }
            let nav = &p["navStatus"];
            let tag = nav["_tag"].as_str().ok_or_else(bad)?;
            if !matches!(tag, "Idle" | "Loading" | "Success" | "LoadFailed")
                || !p["canGoBack"].is_boolean()
                || !p["canGoForward"].is_boolean()
            {
                return Err(bad());
            }
            if tag != "Idle" {
                http_url(&nav["url"])?;
                if nav["title"]
                    .as_str()
                    .is_none_or(|s| s.encode_utf16().count() > 512)
                {
                    return Err(bad());
                }
            }
            if tag == "LoadFailed" && (!nav["code"].is_i64() || !nav["description"].is_string()) {
                return Err(bad());
            }
            for key in ["navStatus", "canGoBack", "canGoForward"] {
                snapshot[key] = p[key].clone();
            }
            if tag == "LoadFailed" {
                "failed"
            } else {
                "navigated"
            }
        }
        "preview.adjust" | "preview.resize" => "resized",
        _ => return Err(bad()),
    };
    if method == "preview.resize" || method == "preview.open" && p.get("viewport").is_some() {
        super::rpc::dimensions(&p["viewport"])?;
        snapshot["viewport"] = p["viewport"].clone();
    }
    if matches!(method, "preview.open" | "preview.adjust") {
        if let Some(scheme) = p.get("colorScheme") {
            if !matches!(scheme.as_str(), Some("light" | "dark" | "system")) {
                return Err(bad());
            }
            snapshot["colorScheme"] = scheme.clone();
        }
        if let Some(z) = p.get("zoomFactor") {
            if z.as_f64().is_none_or(|z| !(0.25..=5.).contains(&z)) {
                return Err(bad());
            }
            snapshot["zoomFactor"] = z.clone();
        }
        if p.get("clear")
            .is_some_and(|v| v != "cache" && v != "cookies")
        {
            return Err(bad());
        }
    }
    snapshot["updatedAt"] = json!(crate::auth_schema::format_unix_secs_rfc3339(unix_now_secs()));
    *stored = snapshot.clone();
    if method == "preview.open" {
        tabs.add(tab.clone()).map_err(|_| bad())?
    }
    let mut request = json!({});
    if method == "preview.adjust" {
        if p["hardReload"] == true {
            request["hardReload"] = json!(true)
        }
        if let Some(clear) = p.get("clear") {
            request["clear"] = clear.clone()
        }
    }
    tabs.emit_request(tab, kind, Some(&snapshot), request);
    Ok(if method == "preview.reportStatus" {
        WsRpcOutcome::UnaryVoid
    } else {
        WsRpcOutcome::Unary(snapshot)
    })
}

pub(super) fn open(tabs: &Tabs, thread: &str, p: &Value, caller: &AuthenticatedSession) -> Reply {
    if p.get("profileId").is_some_and(|id| !valid_profile(id)) {
        return Err(bad());
    }
    let config = tabs.profiles.lock().clone();
    let profile = p["profileId"]
        .as_str()
        .or(config["defaultProfileId"].as_str())
        .unwrap_or("default");
    update(
        tabs,
        &Tab::local(thread, &caller.session_id, profile),
        "preview.open",
        p,
        caller,
    )
}
