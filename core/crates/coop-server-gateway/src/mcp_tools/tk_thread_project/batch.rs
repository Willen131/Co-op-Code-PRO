use super::*;

pub(super) fn register(install: &impl Fn(&str, Value, &[&str]), env: &str) {
    let id = json!({"type":"string","minLength":1});
    let target = json!({"type":"object","additionalProperties":false,"properties":{
        "environmentId":{"const":env},"projectId":id,"providerInstanceId":id,"driverKind":id,
        "model":id,"options":{"anyOf":[{"type":"object","additionalProperties":{"anyOf":[id,{"type":"boolean"}]}},
        {"type":"array","items":{"type":"object","additionalProperties":false,"required":["id","value"],
            "properties":{"id":id,"value":{"anyOf":[id,{"type":"boolean"}]}}}}]}
    }});
    install(
        "create_threads",
        json!({"clientRequestId":{"type":"string","minLength":1,"maxLength":256},
        "threads":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"object","additionalProperties":false,
            "properties":{"prompt":{"type":"string","minLength":1,"maxLength":120000},
            "title":{"type":"string","minLength":1,"maxLength":512},"target":target,
            "runtimeMode":{"enum":["inherit","approval-required","auto-accept-edits","auto","full-access"]},
            "interactionMode":{"enum":["inherit","default","plan"]}}}}}),
        &["threads"],
    );
}

fn title(actor: &Value, item: &Value, i: usize) -> String {
    let Some(text) = item["title"]
        .as_str()
        .or_else(|| item["prompt"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return format!(
            "{} thread {}",
            actor["title"].as_str().unwrap_or_default(),
            i + 1
        );
    };
    if text.encode_utf16().count() <= 80 {
        return text.into();
    }
    let mut remaining = 77usize;
    let mut prefix = text
        .chars()
        .take_while(|c| {
            if let Some(left) = remaining.checked_sub(c.len_utf16()) {
                remaining = left;
                true
            } else {
                false
            }
        })
        .collect::<String>();
    prefix.push_str("...");
    prefix
}

pub(super) fn create(
    shell: &ShellStore,
    scope: &McpInvocationScope,
    actor: &Value,
    args: &Value,
) -> ResultValue {
    if scope.thread.is_none() || !actor["worktreePath"].is_null() || !actor["linkOrigin"].is_null()
    {
        return Err(denied());
    }
    let items = args["threads"]
        .as_array()
        .filter(|a| (1..=20).contains(&a.len()))
        .ok_or_else(|| invalid("Expected 1–20 threads."))?;
    let key = args["clientRequestId"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| random_hex(16));
    let project = project(shell, field(actor, "projectId")?)?;
    let settings = SettingsStore::open(shell.home_dir()).snapshot();
    let actor_instance = field(actor, "providerInstanceId")?;
    let driver = crate::workspace_roots::resolve_driver_kind(&settings, actor_instance);
    let inherited = &actor["modelSelection"];
    if field(inherited, "instanceId")? != actor_instance {
        return Err(invalid("Target unavailable in this project."));
    }
    // Resolve the entire batch before creating any threads. A bad model in a
    // later entry must not leave earlier siblings running.
    let catalog = crate::provider_option_sanitizer::instance_catalog(
        shell.home_dir(),
        &settings,
        actor_instance,
    );
    let mut selections = Vec::with_capacity(items.len());
    for item in items {
        let target = &item["target"];
        if target
            .get("environmentId")
            .is_some_and(|v| v != &scope.environment_id)
            || target
                .get("projectId")
                .is_some_and(|v| v != &actor["projectId"])
            || target
                .get("providerInstanceId")
                .is_some_and(|v| v != &actor["providerInstanceId"])
            || target.get("driverKind").is_some_and(|v| v != &driver)
        {
            return Err(invalid("Target unavailable in this project."));
        }
        let mut selection = inherited.clone();
        let target_model = target
            .get("model")
            .map(|_| field(target, "model"))
            .transpose()?;
        if target_model.is_none() {
            field(inherited, "model")?;
        }
        let explicit_options = target.get("options");
        if let Some(options) = explicit_options {
            selection["options"] = if let Some(object) = options.as_object() {
                Value::Array(
                    object
                        .iter()
                        .map(|(id, v)| json!({"id":id,"value":v}))
                        .collect(),
                )
            } else {
                options.clone()
            };
        }
        crate::provider_option_sanitizer::sanitize_selection_with_providers(
            &settings,
            std::slice::from_ref(catalog.as_ref()),
            &mut selection,
            target_model,
            explicit_options.is_some(),
            target_model.is_some(),
        )
        .map_err(|msg| invalid(&msg))?;
        selections.push(selection);
    }
    let mut threads = Vec::with_capacity(items.len());
    for (i, (item, selection)) in items.iter().zip(selections).enumerate() {
        let mut request = json!({
            "clientRequestId":sha256_hex(&json!(["create_threads",key,i]).to_string()),
            "title":title(actor,item,i)
        });
        if let Some(message) = item.get("prompt") {
            request["message"] = message.clone();
        }
        for mode in ["runtimeMode", "interactionMode"] {
            if let Some(value) = item.get(mode).filter(|v| *v != "inherit") {
                request[mode] = value.clone();
            }
        }
        let result = runs::launch_selected(
            shell, scope, actor, &request, &project, &settings, &selection,
        )?;
        let row = thread(shell, field(&result, "threadId")?)?;
        threads.push(
            json!({"threadId":row["id"],"title":row["title"],"createdBy":row["createdBy"],
            "creationSource":row["creationSource"],"providerInstanceId":row["providerInstanceId"],
            "model":row["modelSelection"]["model"],"runId":result["runId"],
            "status":result["status"].as_str().unwrap_or("idle")}),
        );
    }
    Ok(json!({"threads":threads}))
}
