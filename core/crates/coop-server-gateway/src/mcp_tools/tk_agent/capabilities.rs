use super::*;
use crate::provider_hydration::build_providers_snapshot_for_home;

fn option(d: &Value) -> Option<Value> {
    let id = d["id"].as_str()?;
    let values = if d["type"] == "boolean" {
        json!([false, true])
    } else {
        Value::Array(
            d["options"]
                .as_array()?
                .iter()
                .filter_map(|o| o["id"].as_str().map(|s| json!(s)))
                .collect(),
        )
    };
    let mut item = json!({"id":id,"values":values});
    if let Some(default) = d.get("default").filter(|v| v.is_string() || v.is_boolean()) {
        item["default"] = default.clone();
    }
    Some(item)
}

fn public_model(model: &Value) -> Option<Value> {
    let slug = model["slug"].as_str()?;
    let mut item = json!({"id":slug});
    if let Some(name) = model["name"]
        .as_str()
        .filter(|n| !slug.eq_ignore_ascii_case(n))
    {
        item["label"] = json!(name);
    }
    if let Some(options) = model["capabilities"]["optionDescriptors"].as_array() {
        let options = options.iter().filter_map(option).collect::<Vec<_>>();
        if !options.is_empty() {
            item["options"] = json!(options);
        }
    }
    Some(item)
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn provider(p: &Value, settings: &Value, parent: &Value, search: &str, native: bool) -> Value {
    let instance = text(&p["instanceId"]);
    let driver = text(&p["driver"]);
    let prefs = &settings["providerModelPreferences"][instance];
    let mut visible = p["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            m["slug"].is_string()
                && (m["isCustom"] == true
                    || !prefs["hiddenModels"]
                        .as_array()
                        .is_some_and(|hidden| hidden.contains(&m["slug"])))
        })
        .collect::<Vec<_>>();
    if let Some(order) = prefs["modelOrder"].as_array() {
        visible.sort_by_key(|m| {
            order
                .iter()
                .position(|s| s == &m["slug"])
                .unwrap_or(order.len())
        });
    }
    let name = format!("{} {} {}", instance, driver, text(&p["displayName"])).to_lowercase();
    let model_text = |m: &Value| {
        format!(
            "{} {} {}",
            text(&m["slug"]),
            text(&m["name"]),
            text(&m["subProvider"])
        )
        .to_lowercase()
    };
    let terms = search
        .split_whitespace()
        .filter(|term| {
            !name
                .split_whitespace()
                .chain(name.split(|c: char| !c.is_alphanumeric()))
                .any(|w| w == *term)
                && (!name.contains(term) || visible.iter().any(|m| model_text(m).contains(term)))
        })
        .collect::<Vec<_>>();
    let inherited = &parent["modelSelection"];
    let mut count = 0;
    let mut omitted = 0;
    let mut models = vec![];
    for m in visible {
        let include = if !search.is_empty() {
            if !terms.iter().all(|term| model_text(m).contains(term)) {
                continue;
            }
            count += 1;
            count <= 8
        } else {
            let current = m["isLegacy"] != true;
            if current {
                count += 1;
            }
            m["isCustom"] == true
                || (inherited["instanceId"] == instance && inherited["model"] == m["slug"])
                || settings["favorites"].as_array().is_some_and(|fs| {
                    fs.iter()
                        .any(|f| f["provider"] == instance && f["model"] == m["slug"])
                })
                || (current
                    && (count <= 8 || matches!(driver, "codex" | "claudeAgent" | "muse" | "grok")))
        };
        if include {
            models.extend(public_model(m));
        } else {
            omitted += 1;
        }
    }
    let project = text(&parent["projectId"]);
    let mut constraints = vec![];
    if p["enabled"] != true
        || settings["projectSettingsOverrides"][project]["providerInstances"][instance]["enabled"]
            == false
    {
        constraints.push("Provider disabled.");
    }
    if p["installed"] != true {
        constraints.push("Provider unavailable.");
    }
    if p["status"] == "error" || p["auth"]["status"] == "unauthenticated" {
        constraints.push("Provider needs attention.");
    }
    if !native {
        constraints.push("Native child execution is unavailable for this provider.");
    }
    let mut result = json!({"providerInstanceId":instance,"driverKind":driver,"displayName":p["displayName"],
        "models":models,"constraints":constraints,"canRunChildTask":constraints.is_empty(),
        "canRunCrossProviderChildTask":constraints.is_empty()});
    if omitted > 0 {
        result["omittedModels"] = json!(omitted);
    }
    if p["supportedRuntimeModes"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        result["runtimeModes"] = p["supportedRuntimeModes"].clone();
    }
    result
}

#[cfg(test)]
#[test]
fn catalog_honors_hidden_models_and_never_returns_runtime_credentials() {
    let p = json!({"instanceId":"codex","driver":"codex","auth":{"token":"never-return"},
    "installed":true,"enabled":true,"models":[
        {"slug":"one","name":"Hidden model"},
        {"slug":"two","name":"Second","capabilities":{"optionDescriptors":[
            {"id":"effort","type":"select","options":[{"id":"low"},{"id":"high"}]}
        ]}},
        {"slug":"three","name":"Third"}
    ]});
    let settings = json!({"providerModelPreferences":{"codex":{"hiddenModels":["one"]}}});
    let result = provider(&p, &settings, &Value::Null, "codex second", false);
    assert_eq!(result["canRunChildTask"], false);
    assert_eq!(
        result["models"],
        json!([{"id":"two","label":"Second","options":[
            {"id":"effort","values":["low","high"]}
        ]}])
    );
    assert_eq!(
        provider(&p, &settings, &Value::Null, "one", true)["models"],
        json!([])
    );
    assert!(!result.to_string().contains("never-return"));
}

pub(super) async fn list(
    services: &Services,
    scope: &McpInvocationScope,
    args: &Value,
) -> ResultValue {
    let shell = services.shell.clone().ok_or_else(denied)?;
    let settings = services
        .dispatcher
        .settings()
        .ok_or_else(denied)?
        .snapshot();
    let parent = if scope.thread.is_some() {
        services.require_live_caller_thread(scope).await?
    } else {
        Value::Null
    };
    let search = text(&args["search"]).trim().to_lowercase();
    if args.get("search").is_some() && (search.is_empty() || search.chars().count() > 200) {
        return Err(invalid("Invalid model search."));
    }
    let mode = parent["runtimeMode"]
        .as_str()
        .or_else(|| scope.client.as_ref()?.narrowed_runtime_mode.as_deref())
        .unwrap_or("approval-required")
        .to_owned();
    let interaction = parent["interactionMode"]
        .as_str()
        .or_else(|| scope.client.as_ref()?.narrowed_interaction_mode.as_deref())
        .unwrap_or("default")
        .to_owned();
    tokio::task::spawn_blocking(move||{
        let providers=build_providers_snapshot_for_home(shell.home_dir(),&settings).iter()
            .map(|p|provider(p,&settings,&parent,&search,shell.supports_delegation(text(&p["instanceId"]),&Value::Null))).collect::<Vec<_>>();
        let selection=&parent["modelSelection"];
        let can_delegate=providers.iter().any(|p|p["canRunChildTask"]==true);
        let mut result=json!({"parentThreadId":parent["id"],"inheritedProviderInstanceId":selection["instanceId"],
            "inheritedModel":selection["model"],"runtimeMode":mode,"interactionMode":interaction,"providers":providers,
            "features":{"appOwnedSubagents":can_delegate,"asyncPolling":true,"cancellation":true,
            "batchThreadCreation":true,"threadManagement":true,"incrementalThreadRead":true,
            "scheduledTasks":true,"maxBatchThreads":20}});
        if selection["options"].as_array().is_some_and(|o|!o.is_empty()) {
            result["inheritedOptions"]=selection["options"].clone();
        }
        result
    }).await.map_err(|_|invalid("Provider inventory unavailable."))
}
