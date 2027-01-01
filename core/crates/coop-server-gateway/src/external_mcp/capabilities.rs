//! Project the public provider and preset inventory
//! Only validated project roots and bounded public data
use super::*;
use crate::provider_option_sanitizer::public;

fn provider_entry(
    p: &Value,
    settings: &Value,
    project_id: &str,
    search: &str,
    native: bool,
) -> Option<Value> {
    let instance = p["instanceId"].as_str().unwrap_or_default();
    let resolved_driver = public::catalog_driver(p, settings);
    let driver = resolved_driver.as_ref();
    if !super::super::provider_selection::instance_online_for_project(p, settings, project_id) {
        return None;
    }
    let prefs = &settings["providerModelPreferences"][instance];
    let mut visible: Vec<&Value> = p["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            m["slug"].as_str().is_some_and(|slug| {
                !slug.is_empty()
                    && slug == slug.trim()
                    && !slug.starts_with('-')
                    && !slug.contains(char::is_control)
            }) && !prefs["hiddenModels"]
                .as_array()
                .is_some_and(|h| h.contains(&m["slug"]))
        })
        .collect();
    if let Some(order) = prefs["modelOrder"].as_array() {
        visible.sort_by_key(|m| {
            order
                .iter()
                .position(|s| s == &m["slug"])
                .unwrap_or(order.len())
        });
    }
    let display = p["displayName"].as_str().unwrap_or(instance);
    let name = format!("{instance} {driver} {display}").to_lowercase();
    let model_text = |m: &Value| {
        format!(
            "{} {} {}",
            m["slug"].as_str().unwrap_or_default(),
            m["name"].as_str().unwrap_or_default(),
            m["subProvider"].as_str().unwrap_or_default()
        )
        .to_lowercase()
    };
    let terms: Vec<&str> = search
        .split_whitespace()
        .filter(|term| {
            !name
                .split(|c: char| !c.is_alphanumeric())
                .any(|w| w == *term)
                && (!name.contains(term) || visible.iter().any(|m| model_text(m).contains(term)))
        })
        .collect();
    let (mut count, mut omitted, mut models) = (0usize, 0usize, Vec::new());
    // The RPC envelope has a separate, shared budget for all providers.
    let mut remaining = 28 * 1024;
    for m in visible {
        let include = if !search.is_empty() {
            if !terms.iter().all(|t| model_text(m).contains(t)) {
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
        if include
            && remaining > 0
            && let Some(row) = public::model(driver, m)
        {
            let bytes = row.to_string().len() + 1;
            if bytes <= remaining {
                remaining -= bytes;
                models.push(row);
                continue;
            }
        }
        omitted += 1;
    }
    if !search.is_empty() && count == 0 && !name.contains(search) {
        return None;
    }
    let constraints: Vec<&str> = if native {
        Vec::new()
    } else {
        vec!["Provider worker is not active."]
    };
    let mut entry = json!({"providerInstanceId": instance, "driverKind": driver, "displayName": display,
        "available": native, "models": models, "constraints": constraints});
    public::note_omitted_models(&mut entry, omitted, "coop_list_capabilities");
    if p["supportedRuntimeModes"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        entry["runtimeModes"] = p["supportedRuntimeModes"].clone();
    }
    Some(entry)
}

pub(super) fn public_selection(
    settings: &Value,
    providers: &[Value],
    project_id: &str,
    selection: &Value,
) -> Value {
    let Some(instance) = selection["instanceId"].as_str() else {
        return Value::Null;
    };
    let driver = crate::workspace_roots::resolve_driver_kind(settings, instance);
    if !super::super::provider_selection::instance_allowed_for_project(
        instance, &driver, settings, project_id,
    ) {
        return Value::Null;
    }
    // A saved project may outlive its custom instance. Keep the model label
    // for display without publishing options or allowing dispatch.
    if !providers.iter().any(|p| p["instanceId"] == instance)
        && !settings["providerInstances"][instance].is_object()
        && coop_server_runtime::provider_execution::validate_driver_options(&driver, &Value::Null)
            .is_err()
    {
        let Some(model) = selection["model"]
            .as_str()
            .map(str::trim)
            .filter(|m| !m.is_empty() && !m.starts_with('-') && !m.contains(char::is_control))
        else {
            return Value::Null;
        };
        let key = coop_primitives::model_id::fold(model);
        if settings["providerModelPreferences"][instance]["hiddenModels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|id| coop_primitives::model_id::fold(id) == key)
        {
            return Value::Null;
        }
        return json!({"instanceId":instance,"model":model,"options":[]});
    }
    let mut saved =
        json!({"instanceId":instance,"model":selection["model"],"options":selection["options"]});
    if crate::provider_option_sanitizer::sanitize_selection_with_providers(
        settings, providers, &mut saved, None, false, true,
    )
    .is_err()
    {
        return Value::Null;
    }
    saved
}

pub(crate) fn sanitize_preset(
    settings: &Value,
    providers: &[Value],
    project_id: &str,
    p: &Value,
) -> Option<Value> {
    let selection = public_selection(settings, providers, project_id, &p["modelSelection"]);
    let available = selection["instanceId"]
        .as_str()
        .zip(selection["model"].as_str())
        .is_some_and(|(instance, model)| {
            providers.iter().any(|provider| {
                provider["instanceId"] == instance
                    && super::super::provider_selection::instance_online_for_project(
                        provider, settings, project_id,
                    )
                    && super::super::provider_selection::model_available(
                        provider, settings, instance, model,
                    )
            })
        });
    // Publish skill names only. Older records can contain local paths or objects.
    let skills: Vec<_> = p["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|name| {
            name.len() <= 256
                && name.split(':').all(|part| {
                    !matches!(part, "" | "." | "..")
                        && part
                            .chars()
                            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
                })
        })
        .collect();
    Some(json!({
        "id":p["id"].as_str()?, "name":p["name"].as_str()?,
        "modelSelection":selection, "modelAvailable":available, "skills":skills,
        "readOnly":p["readOnly"].as_bool(),
        "maxContextTokens":p["maxContextTokens"].as_u64(),
        "maxTurnsFallback":p["maxTurnsFallback"].as_u64(),
        "maxToolCalls":p["maxToolCalls"].as_u64()
    }))
}

#[cfg(test)]
#[test]
fn provider_and_preset_inventory_omit_credentials() -> Result<(), McpError> {
    let config = json!({"instanceId":"custom","driver":"antigravity","enabled":true,
    "installed":true,"status":"ready","auth":{"status":"authenticated","token":"secret-value"},
    "models":[{"slug":"sample","apiKey":"secret-value","capabilities":{
        "optionDescriptors":[{"id":"thought_level","options":[{"id":"high"}]}]
    }}]});
    let public = provider_entry(&config, &json!({}), "", "", true)
        .ok_or_else(|| error("missing provider"))?;
    assert_eq!(public["models"][0]["options"][0]["values"], json!(["high"]));
    let preset = sanitize_preset(
        &json!({"providerInstances":{"custom":{"driver":"antigravity"}}}),
        &[],
        "",
        &json!({"id":"preset","name":"review","instructions":"secret-value",
        "skills":["plugin:review","File-check","../secret-value",{"path":"secret-value"},"C:/secret-value"],
        "modelSelection":{"instanceId":"custom","model":"sample","options":[
            {"id":"apiKey","value":"secret-value"},{"id":"thought_level","value":"high"}]}}),
    );
    let output = json!([public, preset]);
    assert_eq!(output[1]["skills"], json!(["plugin:review", "File-check"]));
    assert_eq!(output[1]["modelAvailable"], false);
    assert_eq!(
        output[1]["modelSelection"]["options"][0]["id"],
        "thought_level"
    );
    assert!(!output.to_string().contains("secret-value"));
    Ok(())
}

#[cfg(test)]
#[test]
fn capabilities_and_public_selection_validate_driver_options() -> Result<(), McpError> {
    let codex = json!({"instanceId":"codex","driver":"codex","enabled":true,
    "installed":true,"status":"ready","auth":{"status":"authenticated"},
    "models":[{"slug":"gpt-5.4","capabilities":{"optionDescriptors":[
        {"id":"cyberAccessProgram","type":"select","options":[{"id":"standard"},{"id":"-bad"}],"default":"standard"},
        {"id":"reasoningEffort","type":"select","options":[{"id":"high"},{"id":"invalid"}],"default":"invalid"},
        {"id":"effort","type":"select","options":[{"id":"high"}]},
        {"id":"apiKey","type":"select","options":[{"id":"secret-value"}]}
    ]}}]});
    let entry = provider_entry(&codex, &json!({}), "", "", true)
        .ok_or_else(|| error("missing codex provider"))?;
    assert_eq!(
        entry["models"][0]["options"],
        json!([
            {"id":"cyberAccessProgram","values":["standard"],"default":"standard"},
            {"id":"reasoningEffort","values":["high"]}
        ])
    );
    let claude = json!({"instanceId":"claudeAgent","driver":"claudeAgent","enabled":true,
    "installed":true,"status":"ready","auth":{"status":"authenticated"},
    "models":[{"slug":"claude-sonnet-4-6","capabilities":{"optionDescriptors":[
        {"id":"effort","type":"select","options":[{"id":"high"},{"id":"ultrathink"}],
            "promptInjectedValues":["ultrathink"],"default":"ultrathink"},
        {"id":"cyberAccessProgram","type":"select","options":[{"id":"standard"}]}
    ]}}]});
    let claude_entry = provider_entry(&claude, &json!({}), "", "", true)
        .ok_or_else(|| error("missing claude provider"))?;
    assert_eq!(
        claude_entry["models"][0]["options"],
        json!([{"id":"effort","values":["high"]}])
    );
    let settings = json!({"providerInstances":{"custom":{"driver":"codex"}}});
    let selection = json!({"instanceId":"custom","model":"gpt-5.4","options":[
        {"id":"cyberAccessProgram","value":"standard"},
        {"id":"variant","value":"high"},
        {"id":"agent","value":"reviewer"},
        {"id":"cyberAccessProgram","value":"-bad"},
        {"id":"cyberAccessProgram","value":true},
        {"id":"apiKey","value":"secret-value"}
    ]});
    let sel = public_selection(&settings, &[], "", &selection);
    assert_eq!(
        sel["options"],
        json!([{"id":"cyberAccessProgram","value":"standard"}])
    );
    assert_eq!(
        public_selection(&json!({}), &[], "", &selection)["options"],
        json!([])
    );
    for restrictions in [
        json!({"managedPolicy":{"limits":{"providers":{"allowedDrivers":["codex"]}}}}),
        json!({"providerInstances":{"custom":{"enabled":false}}}),
        json!({"providerModelPreferences":{"custom":{"hiddenModels":["GPT_5_4"]}}}),
    ] {
        assert!(public_selection(&restrictions, &[], "", &selection).is_null());
    }
    for (driver, expected) in [
        (
            "opencode",
            json!([{"id":"variant","value":"high"},{"id":"agent","value":"reviewer"}]),
        ),
        ("kiro", json!([{"id":"agent","value":"reviewer"}])),
    ] {
        let settings = json!({"providerInstances":{"custom":{"driver":driver}}});
        let options = public_selection(&settings, &[], "", &selection);
        assert_eq!(options["options"], expected);
    }
    assert!(
        !json!([entry, claude_entry, sel])
            .to_string()
            .contains("secret-value")
    );
    Ok(())
}

pub(super) async fn list_capabilities(
    ctx: &ExternalMcpContext,
    scope: &McpInvocationScope,
    args: Value,
) -> ResultValue {
    let search = opt_str(&args, "search", 200)?
        .unwrap_or_default()
        .to_lowercase();
    let project_id = opt_str(&args, "projectId", 128)?
        .unwrap_or_default()
        .to_owned();
    let settings = settings_snapshot(ctx);
    let (shell, allowed_roots, env_id) = (
        Arc::clone(&ctx.shell),
        project_roots(ctx).to_vec(),
        ctx.env_id.clone(),
    );
    let registration = registration_roots(ctx).unwrap_or_default();
    let runtime_mode = scope
        .client
        .as_ref()
        .and_then(|c| c.narrowed_runtime_mode.clone())
        .unwrap_or_else(|| ctx.config.default_runtime_mode.clone());
    let interaction_mode = scope
        .client
        .as_ref()
        .and_then(|c| c.narrowed_interaction_mode.clone())
        .unwrap_or_else(|| "default".into());
    let can_operate = can_operate(scope);
    tokio::task::spawn_blocking(move || {
        let snap = build_projects_snapshot_from_sqlite(shell.sqlite()).map_err(gateway_err)?;
        let catalog = build_providers_snapshot_for_home(shell.home_dir(), &settings);
        let projects: Vec<Value> = snap["projects"].as_array().into_iter().flatten()
            .filter(|p| p["archivedAt"].is_null())
            .filter_map(|p| {
                let path = validate_workspace_path(shell.home_dir(), &allowed_roots, p["workspaceRoot"].as_str()?, false).ok()?;
                let mut summary = project_summary(p,&path);
                summary["defaultModelSelection"] = public_selection(&settings, &catalog, p["id"].as_str()?, &p["defaultModelSelection"]);
                Some(summary)
            })
            .collect();
        if !project_id.is_empty() && !projects.iter().any(|p| p["projectId"].as_str() == Some(&project_id)) {
            return Err(forbidden("Project is not accessible."));
        }
        let providers: Vec<Value> = catalog.iter()
            .filter_map(|p| provider_entry(p, &settings, &project_id, &search, shell.supports_delegation(p["instanceId"].as_str().unwrap_or_default(), &Value::Null)))
            .collect();
        let presets: Vec<Value> = settings["agentPresets"].as_array().into_iter().flatten()
            .filter_map(|p| sanitize_preset(&settings, &catalog, &project_id, p)).collect();
        let roots: Vec<String> = registration.iter().filter(|p|p.is_absolute()).filter_map(|r| r.canonicalize().ok()).map(|r| strip_verbatim(&r).display().to_string()).collect();
        Ok(json!({"environmentId": env_id, "runtimeMode": runtime_mode, "interactionMode": interaction_mode,
            "canOperate": can_operate, "allowedRoots": roots, "providers": providers, "presets": presets, "projects": projects}))
    }).await.map_err(|_| error("Capability inventory unavailable."))?
}

#[cfg(test)]
mod inventory_tests {
    use super::*;

    fn ag(models: Vec<Value>) -> Value {
        json!({"instanceId":"work","driver":"antigravity","enabled":true,
               "installed":true,"status":"ready","auth":{"status":"authenticated"},"models":models})
    }

    #[test]
    fn antigravity_inventory_and_recommendations_respect_project_visibility() -> Result<(), McpError>
    {
        let mut settings = json!({
            "providerInstances":{"work":{"driver":"antigravity"}},
            "providerModelPreferences":{"work":{"hiddenModels":["hidden-4"]}},
            "projectSettingsOverrides":{"disabled":{"providerInstances":{"work":{"enabled":false}}}}
        });
        let mut models: Vec<_> = (0..19)
            .map(|i| json!({"slug":format!("gemini-{i}")}))
            .collect();
        models.push(json!({"slug":"hidden-4", "aliases":["retired"]}));
        let providers = [ag(models)];
        let inventory = |settings: &Value, search: &str| {
            provider_entry(&providers[0], settings, "p", search, true)
        };
        let full = inventory(&settings, "").ok_or_else(|| error("missing catalog"))?;
        assert_eq!(full["models"].as_array().map(Vec::len), Some(19));
        assert!(full.get("omittedModels").is_none() && full.get("searchHint").is_none());
        assert!(!full.to_string().contains("hidden"));
        assert!(inventory(&settings, "retired").is_none());
        let partial = inventory(&settings, "gemini").ok_or_else(|| error("missing search"))?;
        assert_eq!(partial["omittedModels"], 11);
        assert!(
            partial["searchHint"]
                .as_str()
                .is_some_and(|s| s.contains("search"))
        );
        let selection = |settings: &Value, project: &str, model: &str| {
            public_selection(
                settings,
                &providers,
                project,
                &json!({"instanceId":"work","model":model}),
            )
        };
        assert_eq!(selection(&settings, "p", "Gemini.18")["model"], "gemini-18");
        for query in ["hidden-4", "Hidden_4", "retired", "missing"] {
            assert!(selection(&settings, "p", query).is_null());
        }
        assert!(selection(&settings, "disabled", "gemini-18").is_null());
        settings["managedPolicy"] = json!({"limits":{"providers":{"allowedDrivers":["codex"]}}});
        assert!(inventory(&settings, "").is_none());
        assert!(selection(&settings, "p", "gemini-18").is_null());
        Ok(())
    }

    #[test]
    fn large_catalogs_share_the_wire_budget_and_keep_accurate_search_hints() -> Result<(), McpError>
    {
        let entry = |models| {
            provider_entry(&ag(models), &json!({}), "", "", true)
                .ok_or_else(|| error("missing inventory"))
        };
        let empty = entry(Vec::new())?;
        assert_eq!(empty["models"], json!([]));
        assert!(empty.get("omittedModels").is_none() && empty.get("searchHint").is_none());
        let mut models = vec![json!({"slug":"giant","name":"\"".repeat(50_000)})];
        models.extend(
            (0..2048)
                .map(|i| json!({"slug":format!("model-{i}"),"name":"\u{754c}\"\\\r\n".repeat(8)})),
        );
        let large = entry(models)?;
        let mut another = large.clone();
        another["providerInstanceId"] = json!("second");
        let result = crate::external_mcp::render(json!({"providers":[large,another,empty]}))?;
        let body = json!({"jsonrpc":"2.0","id":"\u{0001}".repeat(128),"result":result});
        assert!(serde_json::to_vec(&body)?.len() < 31 * 1024);
        let providers = &body["result"]["structuredContent"]["providers"];
        for index in 0..2 {
            let provider = &providers[index];
            let len = provider["models"]
                .as_array()
                .ok_or_else(|| error("missing models"))?
                .len();
            assert!(len > 8);
            assert_eq!(provider["omittedModels"], 2049 - len);
            assert!(
                provider["searchHint"]
                    .as_str()
                    .is_some_and(|s| s.contains("coop_list_capabilities"))
            );
        }
        assert_eq!(providers[2]["models"], json!([]));
        assert!(providers[2].get("searchHint").is_none());
        Ok(())
    }
}
