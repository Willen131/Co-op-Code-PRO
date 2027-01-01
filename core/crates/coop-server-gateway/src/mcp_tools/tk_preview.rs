//! Browser operations are limited to live, capability-bearing thread sessions.
use super::{ResultValue, Services, denied, invalid, reads};
use crate::preview::{Tab, Tabs};
use coop_mcp::{McpCapability, McpError, McpInvocationScope};
use serde_json::{Value, json};
use std::sync::Arc;

mod artifacts;
#[cfg(test)]
mod tests;
use crate::preview::devices;

pub(super) fn register(services: &Arc<Services>, install: &impl Fn(&str, Value, &[&str])) {
    if services.shell.is_none() || services.dispatcher.settings().is_none() {
        return;
    }
    let text = json!({"type":"string","minLength":1});
    if services.device_hub.is_some() {
        devices::register(install);
    }
    let number = json!({"type":"number"});
    let flag = json!({"type":"boolean"});
    let timeout = json!({"type":"integer","minimum":1,"maximum":60000});
    let size = json!({"type":"integer","minimum":240,"maximum":3840});
    let url = json!({"type":"string","minLength":1,"maxLength":2048});
    let target = json!({"type":"object","properties":{"kind":{"enum":["url","environment-port"]},"url":url,"port":{"type":"integer","minimum":1,"maximum":65535},"protocol":{"enum":["http","https"]},"path":{"type":"string"}},"required":["kind"],"additionalProperties":false});
    let tool = |name: &str, mut fields: Value, required: &[&str]| {
        fields["tabId"] = text.clone();
        install(name, fields, required);
    };
    install(
        "coop_preview_list",
        json!({"cursor":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":100}}),
        &[],
    );
    tool("coop_preview_close", json!({}), &["tabId"]);
    tool("preview_status", json!({}), &[]);
    tool("preview_recording_start", json!({}), &[]);
    tool("preview_recording_stop", json!({}), &[]);
    tool(
        "preview_open",
        json!({"url":url,"target":target,"open":flag,"show":flag,"reuseExistingTab":flag}),
        &[],
    );
    tool(
        "preview_dialog",
        json!({"accept":flag,"promptText":{"type":"string"}}),
        &["accept"],
    );
    tool(
        "preview_navigate",
        json!({"url":url,"target":target,"timeoutMs":timeout,"readiness":{"enum":["load","domContentLoaded","none"]}}),
        &[],
    );
    tool(
        "preview_resize",
        json!({"mode":{"enum":["fill","freeform"]},"width":size,"height":size,"timeoutMs":timeout}),
        &["mode"],
    );
    tool(
        "preview_set_appearance",
        json!({"colorScheme":{"enum":["light","dark","system"]}}),
        &["colorScheme"],
    );
    tool(
        "preview_snapshot",
        json!({"includeImage":flag,"save":flag}),
        &[],
    );
    tool(
        "preview_evaluate",
        json!({"expression":{"type":"string","minLength":1,"maxLength":65536},"timeoutMs":timeout}),
        &["expression"],
    );
    tool(
        "preview_wait_for",
        json!({"timeoutMs":timeout,"locator":text,"selector":text,"text":text,"urlIncludes":text}),
        &[],
    );
    tool(
        "preview_act",
        json!({
            "action":{"enum":["click","type","hover","press","scroll","drag","select"]},
            "locator":text,"selector":text,"x":number,"y":number,"button":{"enum":["left","middle","right"]},
            "clickCount":{"type":"integer","minimum":1,"maximum":3},"text":{"type":"string"},"clear":flag,
            "key":text,"modifiers":{"type":"array","items":text},"deltaX":number,"deltaY":number,
            "source":text,"target":text,"values":{"type":"array","items":text},"timeoutMs":timeout
        }),
        &["action"],
    );
    install(
        "html_preview",
        json!({"html":{"type":"string","minLength":1,"maxLength":512000},"path":text,"width":{"type":"integer","minimum":240,"maximum":1600},"appearance":{"enum":["light","dark"]}}),
        &[],
    );
    install(
        "html_render",
        json!({"html":{"type":"string","minLength":1,"maxLength":16777216},"path":text,"height":{"type":"integer","minimum":80,"maximum":2000},"title":{"type":"string","minLength":1,"maxLength":200}}),
        &["title", "height"],
    );
}

pub(super) async fn call(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> Option<ResultValue> {
    Some(invoke(services, scope, name, args).await)
}

async fn invoke(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> ResultValue {
    let thread = services.require_thread_scope(scope)?;
    if thread.provider_session_id.is_empty() || scope.authorize_tool_call(name).is_err() {
        return Err(denied());
    }
    let mutating = !matches!(
        name,
        "coop_preview_list"
            | "preview_status"
            | "preview_snapshot"
            | "preview_wait_for"
            | "device_list"
            | "device_screenshot"
            | "html_preview"
    ) || args["save"] == true;
    let caller = if mutating {
        services.require_live_caller_thread(scope).await?
    } else {
        let snapshot = services.snapshot(scope).await?;
        let caller = reads::caller(&snapshot, scope)?.ok_or_else(denied)?;
        if caller["providerInstanceId"] != thread.provider_instance_id
            || !caller["deletedAt"].is_null()
            || !caller["archivedAt"].is_null()
        {
            return Err(denied());
        }
        caller.clone()
    };
    if mutating && caller["interactionMode"] == "plan" {
        return Err(denied());
    }
    let settings = services.dispatcher.settings().ok_or_else(denied)?;
    let home = services.shell.as_ref().ok_or_else(denied)?.home_dir();
    let thread_id = &thread.thread_id;
    let owner = &thread.provider_session_id;
    if name.starts_with("device_") {
        services.require_capability(scope, McpCapability::Device)?;
        let hub = services.device_hub.as_ref().ok_or_else(denied)?;
        return devices::invoke(hub, &settings, thread_id, name, args).await;
    }
    if name.starts_with("html_") {
        return artifacts::html(
            home,
            thread_id,
            owner,
            name,
            args,
            caller["runtimeMode"] == "full-access" && !scope.is_read_only_leaf(),
        )
        .await;
    }
    services.require_capability(scope, McpCapability::Preview)?;
    let config = settings.snapshot();
    let project = caller["projectId"].as_str().ok_or_else(denied)?;
    let access = config["projectSettingsOverrides"][project]["enableAgentBrowserAccess"]
        .as_bool()
        .or_else(|| config["projectAgentBrowserAccessOverrides"][project].as_bool())
        .unwrap_or(config["enableAgentBrowserAccess"] == true);
    if !access {
        return Err(denied());
    }
    let tabs = &settings.preview;
    if name == "coop_preview_list" {
        return tabs
            .snapshot(
                thread_id,
                args["cursor"].as_u64().unwrap_or_default() as usize,
                args["limit"].as_u64().unwrap_or(20) as usize,
            )
            .await
            .map_err(invalid);
    }
    let (tab, new) = resolve(tabs, thread_id, owner, name, args).await?;
    if name == "coop_preview_close" {
        tabs.close_tabs(thread_id,Some(&tab.id)).map_err(invalid)?;
        return Ok(json!({}));
    }
    let _ownership = if mutating {
        Some(
            tab.controlled
                .clone()
                .try_acquire_owned()
                .map_err(|_| denied())?,
        )
    } else {
        None
    };
    let mut result = match name {
        "preview_status" => tab.request("status", json!({})).await,
        "preview_recording_start" => tab.request("record", json!({})).await,
        "preview_recording_stop" => return artifacts::finish(home, &tab).await,
        "preview_open" | "preview_navigate" => {
            if name == "preview_navigate"
                && args.get("url").is_some() == args.get("target").is_some()
            {
                return Err(invalid("Pass exactly one of url or target"));
            }
            if args.get("target").is_some() || args.get("url").is_some() {
                let url = destination(args)?;
                tab.request(
                    "navigate",
                    json!({"url":url,"readiness":args["readiness"],"timeoutMs":args["timeoutMs"]}),
                )
                .await
            } else {
                tab.request("status", json!({})).await
            }
        }
        "preview_dialog" => tab.request("dialog", args.clone()).await,
        "preview_set_appearance" => {
            tab.request("appearance", args.clone())
                .await
                .map_err(invalid)?;
            return Ok(json!({"colorScheme":args["colorScheme"],"tabId":tab.id}));
        }
        "preview_resize" => {
            let (w, h, setting) = if args["mode"] == "fill" {
                (1280, 800, json!({"_tag":"fill"}))
            } else {
                let w = args["width"]
                    .as_u64()
                    .ok_or_else(|| invalid("Missing width"))?;
                let h = args["height"]
                    .as_u64()
                    .ok_or_else(|| invalid("Missing height"))?;
                if w * h > 3840 * 2160 {
                    return Err(invalid("Viewport too large"));
                }
                (w, h, json!({"_tag":"freeform","width":w,"height":h}))
            };
            let viewport = tab
                .request("resize", json!({"width":w,"height":h,"setting":setting}))
                .await
                .map_err(invalid)?;
            return Ok(json!({"tabId":tab.id,"setting":setting,"viewport":viewport}));
        }
        "preview_snapshot" => {
            let mut data = tab
                .request("snapshot", args.clone())
                .await
                .map_err(invalid)?;
            if args["save"] == true {
                artifacts::save(home, &mut data).await?;
            }
            if args["includeImage"] != true
                && let Some(obj) = data["screenshot"].as_object_mut()
            {
                obj.remove("data");
                obj.remove("mimeType");
            }
            return Ok(data);
        }
        "preview_act" => return tab.request("act", args.clone()).await.map_err(invalid),
        "preview_evaluate" => return tab.request("evaluate", args.clone()).await.map_err(invalid),
        "preview_wait_for" => {
            if !["text", "selector", "locator", "urlIncludes"]
                .iter()
                .any(|key| args.get(*key).is_some())
            {
                return Err(invalid("Missing wait condition"));
            }
            tab.request("wait", args.clone()).await
        }
        _ => return Err(invalid("Unknown preview operation")),
    }
    .map_err(invalid)?;
    result["tabId"] = json!(tab.id);
    if new {
        let mut snapshot = tab.snapshot().await.map_err(invalid)?;
        if let Some(show) = args["open"].as_bool().or_else(|| args["show"].as_bool()) {
            snapshot["reveal"] = json!(show);
        }
        tabs.add(tab.clone()).map_err(invalid)?;
        tabs.emit(&tab, "opened", Some(&snapshot));
    } else if matches!(name, "preview_open" | "preview_navigate") {
        tabs.emit(
            &tab,
            "navigated",
            Some(&tab.snapshot().await.map_err(invalid)?),
        );
    }
    Ok(result)
}

async fn resolve(
    tabs: &Tabs,
    thread: &str,
    owner: &str,
    name: &str,
    args: &Value,
) -> Result<(Arc<Tab>, bool), McpError> {
    let open = name == "preview_open";
    if let Some(id) = args["tabId"].as_str() {
        if args["reuseExistingTab"] == false {
            return Err(invalid("An explicit tab cannot disable reuse"));
        }
        let tab = tabs
            .find(thread, id)
            .filter(|t| t.owner == owner)
            .ok_or_else(denied)?;
        return Ok((tab, false));
    }
    if args["reuseExistingTab"] != false
        && let Some(tab) = tabs
            .list(thread)
            .into_iter()
            .rev()
            .find(|t| t.owner == owner)
    {
        return Ok((tab, false));
    }
    if !open {
        return Err(invalid("No active preview tab"));
    }
    Ok((Tab::open(thread, owner, tabs.extensions.clone()).await.map_err(invalid)?, true))
}

fn destination(args: &Value) -> Result<String, McpError> {
    let target = &args["target"];
    let err = || invalid("Invalid preview destination");
    let url = match target["kind"].as_str() {
        Some("url") => target["url"].as_str().ok_or_else(err)?.to_owned(),
        Some("environment-port") => {
            let port = target["port"]
                .as_u64()
                .filter(|p| (1..=65535).contains(p))
                .ok_or_else(err)?;
            let path = target["path"]
                .as_str()
                .unwrap_or("/")
                .trim_start_matches('/');
            let scheme = if target["protocol"] == "https" {
                "https"
            } else {
                "http"
            };
            format!("{scheme}://127.0.0.1:{port}/{path}")
        }
        _ => args["url"].as_str().ok_or_else(err)?.to_owned(),
    };
    let parsed = reqwest::Url::parse(&url).map_err(|_| err())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || url.len() > 2048
    {
        return Err(err());
    }
    Ok(parsed.to_string())
}
