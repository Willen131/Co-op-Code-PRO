use super::*;
use crate::provider_hydration::build_providers_snapshot_for_home;
use crate::provider_option_sanitizer::public;

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn provider(p: &Value, settings: &Value, parent: &Value, search: &str, native: bool) -> Value {
    let instance = text(&p["instanceId"]);
    let resolved_driver = public::catalog_driver(p, settings);
    let driver = resolved_driver.as_ref();
    let prefs = &settings["providerModelPreferences"][instance];
    let mut visible = p["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            m["slug"].is_string()
                && !prefs["hiddenModels"]
                    .as_array()
                    .is_some_and(|hidden| hidden.contains(&m["slug"]))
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
                    && (count <= 8
                        || matches!(
                            driver,
                            "codex" | "claudeAgent" | "muse" | "grok" | "antigravity"
                        )))
        };
        if include {
            models.extend(public::model(driver, m));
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
    public::note_omitted_models(&mut result, omitted, "orchestrator_capabilities");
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
            {"id":"reasoningEffort","type":"select","options":[{"id":"low"},{"id":"high"}]},
            {"id":"cyberAccessProgram","type":"select","options":[{"id":"standard"},{"id":"-bad"}],"default":"standard"},
            {"id":"effort","type":"select","options":[{"id":"low"}]},
            {"id":"apiKey","type":"select","options":[{"id":"never-return"}]}
        ]}},
        {"slug":"three","name":"Third"}
    ]});
    let settings = json!({"providerModelPreferences":{"codex":{"hiddenModels":["one"]}}});
    let result = provider(&p, &settings, &Value::Null, "codex second", false);
    assert_eq!(result["canRunChildTask"], false);
    assert_eq!(
        result["models"],
        json!([{"id":"two","label":"Second","options":[
            {"id":"reasoningEffort","values":["low","high"]},
            {"id":"cyberAccessProgram","values":["standard"],"default":"standard"}
        ]}])
    );
    assert_eq!(
        provider(&p, &settings, &Value::Null, "one", true)["models"],
        json!([])
    );
    let inherited = public::selection_options(
        &settings,
        &json!({"instanceId":"codex","options":[
            {"id":"cyberAccessProgram","value":"standard"},
            {"id":"variant","value":"high"},
            {"id":"cyberAccessProgram","value":"-bad"},
            {"id":"apiKey","value":"never-return"}
        ]}),
    );
    assert_eq!(
        inherited,
        vec![json!({"id":"cyberAccessProgram","value":"standard"})]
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
    tokio::task::spawn_blocking(move || {
        let catalog = build_providers_snapshot_for_home(shell.home_dir(), &settings);
        let providers = catalog.iter()
            .filter(|p| settings["managedPolicy"]["limits"]["providers"]["allowedDrivers"]
                .as_array().is_none_or(|drivers| drivers.contains(&p["driver"])))
            .map(|p| provider(p, &settings, &parent, &search,
                shell.supports_delegation(text(&p["instanceId"]), &Value::Null)))
            .collect::<Vec<_>>();
        let project = text(&parent["projectId"]);
        let presets = settings["agentPresets"].as_array().into_iter().flatten()
            .filter_map(|preset| crate::external_mcp::sanitize_preset(&settings, &catalog, project, preset))
            .collect::<Vec<_>>();
        let selection = &parent["modelSelection"];
        let can_delegate = providers.iter().any(|p| p["canRunChildTask"] == true);
        let mut result = json!({"parentThreadId":parent["id"],"inheritedProviderInstanceId":selection["instanceId"],
            "inheritedModel":selection["model"],"runtimeMode":mode,"interactionMode":interaction,"providers":providers,"presets":presets,
            "features":{"appOwnedSubagents":can_delegate,"asyncPolling":true,"cancellation":true,
            "batchThreadCreation":true,"threadManagement":true,"incrementalThreadRead":true,
            "scheduledTasks":true,"maxBatchThreads":20}});
        let inherited_options = public::selection_options(&settings, selection);
        if !inherited_options.is_empty() {
            result["inheritedOptions"] = Value::Array(inherited_options);
        }
        let size = result.to_string().len();
        public::budget_models(&mut result, size, "orchestrator_capabilities");
        result
    }).await.map_err(|_|invalid("Provider inventory unavailable."))
}

#[cfg(test)]
#[test]
fn internal_inventory_keeps_visible_antigravity_models_and_advises_search_when_truncated() {
    let mut models = (0..16)
        .map(|index| json!({"slug":format!("ag-{index}")}))
        .collect::<Vec<_>>();
    models.push(json!({"slug":"hidden","isCustom":true}));
    let p = json!({"instanceId":"ag-work","driver":"antigravity","models":models});
    let settings = json!({"providerModelPreferences":{"ag-work":{"hiddenModels":["hidden"]}}});
    let all = provider(&p, &settings, &Value::Null, "", true);
    assert_eq!(all["models"].as_array().map(Vec::len), Some(16));
    assert!(!all.to_string().contains("hidden"));
    let filtered = provider(&p, &settings, &Value::Null, "ag-", true);
    assert_eq!(filtered["omittedModels"], 8);
    assert!(
        filtered["searchHint"]
            .as_str()
            .is_some_and(|s| s.contains("orchestrator_capabilities"))
    );
}
