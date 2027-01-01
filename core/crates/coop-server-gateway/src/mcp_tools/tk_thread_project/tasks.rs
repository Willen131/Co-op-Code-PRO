use super::*;
use crate::scheduled::store;

pub(super) fn register(install: &impl Fn(&str, Value, &[&str]), env: &str) {
    let id = json!({"type":"string","minLength":1});
    let env = json!({"type":"string","const":env});
    install(
        "schedule_task",
        json!({"environmentId":env,"projectId":id,"scheduledTaskId":id,
        "presetId":{"anyOf":[id,{"type":"null"}],"description":"Preset ID or name. Read-only presets start unbound unless explicitly bound to a read-only thread. Use null to clear."},
        "prompt":{"type":"string","minLength":1,"maxLength":120000},"title":{"type":"string","minLength":1,"maxLength":512},
        "schedule":{"anyOf":[{"type":"object"},id]},"enabled":{"type":"boolean"},"bindToCurrentThread":{"type":"boolean"},
        "freshSession":{"type":"boolean"},"clientRequestId":{"type":"string","minLength":1,"maxLength":256}}),
        &[],
    );
    install(
        "delete_scheduled_task",
        json!({"environmentId":env,"scheduledTaskId":id}),
        &["scheduledTaskId"],
    );
    install(
        "run_scheduled_task_now",
        json!({"environmentId":env,"taskId":id}),
        &["taskId"],
    );
}

fn summary(task: &Value) -> Value {
    let mut response = json!({"scheduledTaskId":task["id"],"title":task["title"],"prompt":task["prompt"],
        "enabled":task["enabled"],"projectId":task["projectId"],"boundThreadId":task["threadId"],
        "freshSession":task["threadMode"]=="fresh_session","schedule":task["schedule"],
        "nextRunAt":task["nextRunAt"],"lastRunStatus":task["lastRunStatus"]});
    if task["presetId"].is_string() {
        response["presetId"] = task["presetId"].clone();
    }
    if task["schedule"]["type"] == "webhook" {
        response["webhookSignature"] = json!(if task["webhook"]["hasSecret"] == true {
            "set"
        } else {
            "none"
        });
    }
    response
}

async fn base_ref(root: &str) -> String {
    let root = std::path::Path::new(root);
    let refs = refs::git(
        root,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .await
    .unwrap_or_default();
    let default = refs::git(root, &["symbolic-ref", "refs/remotes/origin/HEAD"])
        .await
        .unwrap_or_default();
    for name in [
        default.trim(),
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
        "refs/heads/main",
        "refs/heads/master",
    ] {
        if !name.is_empty() && refs.lines().any(|s| s == name) {
            return name
                .trim_start_matches("refs/remotes/")
                .trim_start_matches("refs/heads/")
                .into();
        }
    }
    "main".into()
}

pub(super) async fn call(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> ResultValue {
    let scheduled = services.dispatcher.scheduled().ok_or_else(denied)?;
    let shell = services.shell.as_ref().ok_or_else(denied)?;
    if name == "run_scheduled_task_now" {
        services.require_writes_environment(scope).await?;
        let result = scheduled
            .run_now(field(args, "taskId")?.to_owned())
            .await
            .map_err(|_| invalid("Cannot run this scheduled task."))?;
        let task = &result["task"];
        return Ok(
            json!({"taskId":task["id"],"threadId":result["threadId"],"runCount":task["runCount"],
            "lastRunStatus":task["lastRunStatus"],"lastRunError":task["lastRunError"],"nextRunAt":task["nextRunAt"]}),
        );
    }
    let actor = caller(shell, scope)?;
    let deleting = name == "delete_scheduled_task";
    let old = if deleting || args.get("scheduledTaskId").is_some() {
        let id = field(args, "scheduledTaskId")?;
        let task = shell
            .sqlite()
            .read(|db| store::find(db, id, false))
            .map_err(|_| denied())?
            .ok_or_else(|| invalid("Scheduled task not found."))?;
        within_limit(&actor, &task)?;
        if let Some(tid) = task["threadId"].as_str() {
            within_limit(&actor, &thread(shell, tid)?)?;
        }
        task
    } else {
        Value::Null
    };
    let mut input = old.clone();
    let settings = crate::provider_option_sanitizer::selection_settings(shell.home_dir());
    if !deleting {
        let creating = old.is_null();
        let requested = args.get("presetId").unwrap_or(&old["presetId"]);
        let preset = crate::scheduled::requested_preset(&settings, requested, &old["presetId"])
            .map_err(|reason| invalid(&reason))?;
        let read_only = preset.as_ref().is_some_and(|p| p.read_only);
        let project_id = old["projectId"]
            .as_str()
            .or(args["projectId"].as_str())
            .or(actor["projectId"].as_str())
            .ok_or_else(|| invalid("Missing project."))?;
        let project = project(shell, project_id)?;
        if !project["archivedAt"].is_null() {
            return Err(denied());
        }
        let bind = args["bindToCurrentThread"].as_bool();
        let bound = match bind {
            Some(true) if actor["projectId"] != project_id => {
                return Err(invalid("Cannot bind to a different project."));
            }
            Some(true) => actor["id"].clone(),
            Some(false) => Value::Null,
            None if creating && !read_only && actor["projectId"] == project_id => {
                actor["id"].clone()
            }
            None => old["threadId"].clone(),
        };
        if bind == Some(false) && args["freshSession"] == true && old["threadId"].is_string() {
            return Err(invalid("Unbind before switching to fresh sessions."));
        }
        let fresh = args["freshSession"]
            .as_bool()
            .unwrap_or(bind != Some(false) && old["threadMode"] == "fresh_session");
        if creating {
            let prompt = args["prompt"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("Missing prompt."))?;
            let title = prompt
                .lines()
                .next()
                .unwrap_or("Scheduled task")
                .trim()
                .chars()
                .take(80)
                .collect::<String>();
            let selection = actor
                .get("modelSelection")
                .or_else(|| project.get("defaultModelSelection"))
                .filter(|m| m.is_object())
                .cloned()
                .unwrap_or_else(|| {
                    json!({
                        "instanceId": "codex",
                        "model": crate::workspace_roots::default_model_for_provider("codex"),
                        "options": []
                    })
                });
            input = json!({"title":title,"enabled":true,"projectId":project_id,"modelSelection":selection,
                "runtimeMode":actor["runtimeMode"],"interactionMode":actor["interactionMode"],"createdBy":"agent","creationSource":"mcp"});
            if let Some(key) = args.get("clientRequestId") {
                let command = sha256_hex(
                    &json!([
                        scope.environment_id,
                        scope.session_key(),
                        "schedule_task",
                        key
                    ])
                    .to_string(),
                );
                input["id"] = json!(format!("scheduled-task:{command}"));
            }
        } else {
            input["requireExisting"] = json!(true);
        }
        input["presetId"] = json!(preset.as_ref().map(|p| &p.id));
        if read_only && (creating || args.get("presetId").is_some()) {
            // schedule_task derives this strategy internally. Discard a previous
            // default worktree when the caller explicitly switches to read-only.
            if !creating && old["presetId"] != input["presetId"] {
                input["workspaceStrategy"] = json!({"type":"root"});
            }
            input["runtimeMode"] = json!("inherit");
            input["interactionMode"] = json!("inherit");
            crate::agent_presets::enforce_read_only(&mut input, requested.as_str())
                .map_err(|reason| invalid(&reason))?;
        }
        for key in ["prompt", "title", "enabled", "schedule"] {
            if let Some(value) = args.get(key) {
                input[key] = value.clone();
            }
        }
        if let Some(s) = input["schedule"].as_str() {
            input["schedule"] =
                serde_json::from_str(s).map_err(|_| invalid("Invalid schedule."))?;
        }
        input["threadId"] = bound.clone();
        input["threadMode"] = if bind.is_none() && args.get("freshSession").is_none() && !creating {
            old["threadMode"].clone()
        } else {
            json!(if fresh {
                "fresh_session"
            } else if bound.is_string()
                || (!creating && bind.is_none() && old["threadMode"] != "new_thread")
            {
                "continue"
            } else {
                "new_thread"
            })
        };
        if creating || old["threadId"].is_null() != bound.is_null() {
            input["workspaceStrategy"] = if bound.is_null() && !read_only {
                json!({"type":"worktree","baseRef":base_ref(field(&project,"workspaceRoot")?).await,"startFromOrigin":true})
            } else {
                json!({"type":"root"})
            };
        }
    }
    let current = caller(shell, scope)?;
    if actor != current {
        return Err(denied());
    }
    if input["schedule"]["type"] == "webhook"
        && let Some(signature) = input["schedule"]["signature"].as_object_mut()
        && let Some(reference) = signature.remove("secretRef")
    {
        if signature.contains_key("secret") {
            return Err(invalid("Provide only one webhook secret."));
        }
        let caller = scope.thread.as_ref().ok_or_else(denied)?;
        let secret = shell
            .secret_requests
            .consume(&caller.thread_id, reference.as_str().ok_or_else(denied)?)
            .ok_or_else(|| invalid("Webhook secret reference unavailable."))?;
        signature.insert(
            "secret".into(),
            Value::String(
                String::from_utf8(secret.expose_secret().to_vec()).map_err(|_| denied())?,
            ),
        );
    }
    let db = shell.sqlite().clone();
    let result = tokio::task::spawn_blocking(move || {
        db.submit_write(move |tx| {
            if let Some(id) = input["id"].as_str() {
                let current = store::find(tx, id, false)?;
                if old.is_null()
                    && let Some(task) = current.as_ref()
                    && task["projectId"] == input["projectId"]
                    && task["runtimeMode"] == input["runtimeMode"]
                    && task["interactionMode"] == input["interactionMode"]
                    && task["presetId"] == input["presetId"]
                {
                    return Ok(summary(task));
                }
                if current.as_ref() != Some(&old) && !(old.is_null() && current.is_none()) {
                    return Err(coop_sqlite::SqliteError::WriteRejected {
                        reason: "Task changed.".into(),
                    });
                }
            }
            if deleting {
                let deleted = store::mutate(tx, "scheduledTasks.delete", &input, &settings)?;
                Ok(json!({"scheduledTaskId":deleted["id"],"deleted":true}))
            } else {
                Ok(summary(
                    &store::mutate(tx, "scheduledTasks.upsert", &input, &settings)?["task"],
                ))
            }
        })
    })
    .await
    .map_err(|_| denied())?
    .map_err(|_| invalid("Scheduled task mutation failed."))?;
    scheduled.notify_changed();
    Ok(result)
}
