//! Environment preferences and built-in themes backed by the live gateway settings store.
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{
    ServerMode,
    auth_schema::format_unix_secs_rfc3339,
    ws_rpc_settings::{SettingsStore, build_environment_descriptor_from_parts},
};
use coop_mcp::{McpCapability, McpInvocationScope, McpThreadScope};
use serde_json::{Value, json};

use super::{ResultValue, Services, denied, invalid, schema};
mod peers;

#[cfg(test)]
mod tests;

const THEMES: [&str; 6] = ["coop-code", "coop-chat", "grove", "ocean", "ember", "iris"];
const ENV_READ: &str = "coop_environment_read";
const ENV_UPDATE: &str = "coop_environment_preferences_update";
const THEME_READ: &str = "coop_theme_read";
const THEME_SET: &str = "coop_theme_set";

fn properties(name: &str, env: &str) -> Value {
    let mut fields = match name {
        ENV_UPDATE => json!({
            "defaultThreadEnvMode":{"enum":["local","worktree",null]},
            "newWorktreesStartFromOrigin":{"type":"boolean"},
            "enableProviderUpdateChecks":{"type":"boolean"},
            "backgroundActivity":{
                "type":"object","required":["profile"],"additionalProperties":false,
                "properties":{"profile":{"enum":["balanced","performance","battery-saver"]}}
            },
            "sourceControlWritingStyle":{
                "type":"object","additionalProperties":false,
                "properties":{
                    "mode":{"enum":["repo_conventions","conventional_commits","custom"]},
                    "customInstructions":{"type":"string"},
                    "followChangeRequestTemplates":{"type":"boolean"}
                }
            }
        }),
        THEME_SET => json!({
            "themeId":{"type":"string","enum":THEMES},
            "appearance":{"type":"string","enum":["light","dark","system"]}
        }),
        _ => json!({}),
    };
    fields["environmentId"] = json!({"type":"string","const":env});
    fields
}

pub(super) fn register(services: &Arc<Services>, install: &impl Fn(&str, Value, &[&str])) {
    if services.dispatcher.settings().is_none() {
        return;
    }
    for name in [ENV_READ, ENV_UPDATE] {
        install(name, properties(name, &services.env), &[]);
    }
    if services.shell.is_some() {
        peers::register(install);
        for name in [THEME_READ, THEME_SET] {
            install(name, properties(name, &services.env), &[]);
        }
    }
}

pub(super) async fn call(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> Option<ResultValue> {
    match name {
        "coop_environment_links" | "coop_environment_link" | "coop_environment_unlink" => {
            Some(peers::call(services, scope, name, args).await)
        }
        ENV_READ | ENV_UPDATE | THEME_READ | THEME_SET => {
            Some(invoke(services, scope, name, args).await)
        }
        _ => None,
    }
}

async fn invoke(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> ResultValue {
    if scope.environment_id != services.env
        || args
            .get("environmentId")
            .is_some_and(|v| v != &services.env)
        || scope.authorize_tool_call(name).is_err()
        || scope.client.as_ref().is_some_and(|c| c.linked)
    {
        return Err(denied());
    }
    services.require_capability(scope, McpCapability::Orchestration)?;
    let settings = services.dispatcher.settings().ok_or_else(denied)?;
    let shell = services.shell.clone();
    let theme = matches!(name, THEME_READ | THEME_SET);
    if theme && shell.is_none() {
        return Err(denied());
    }
    let write = matches!(name, ENV_UPDATE | THEME_SET);
    if write {
        services.require_writes_environment(scope).await?;
    }
    let input = json!({
        "type":"object", "properties":properties(name, &services.env), "additionalProperties":false
    });
    schema::validate_tool_args(&input, args)?;
    let mut params = args.clone();
    if let Some(fields) = params.as_object_mut() {
        fields.remove("environmentId");
    }
    let thread = scope.thread.clone();
    let env = services.env.clone();
    tokio::task::spawn_blocking(move || {
        if write {
            let apply = move || update(&settings, theme, params);
            if let Some(thread) = thread {
                // Recheck after queueing, serialized with turn completion and mode changes.
                let shell = shell.ok_or_else(denied)?;
                return shell.sqlite()
                    .submit_write(move |tx| {
                        if !owns_thread(tx, &thread, true)? {
                            return Ok(Err(denied()));
                        }
                        Ok(apply())
                    })
                    .map_err(|_| denied())?;
            }
            return apply();
        }
        if let Some(thread) = thread {
            let shell = shell.as_ref().ok_or_else(denied)?;
            let owned = shell.sqlite()
                .read(|db| Ok(owns_thread(db, &thread, false)?))
                .map_err(|_| denied())?;
            if !owned {
                return Err(denied());
            }
        }
        let current = settings.snapshot();
        if theme {
            let dir = shell.ok_or_else(denied)?.home_dir().join("userdata").join("themes");
            return Ok(json!({
                "current":current["defaultTheme"].as_str().unwrap_or_default(),
                "builtIn":THEMES,"published":crate::ws_rpc_settings::themes::published(&dir),"themesDir":dir,
                "guide":"Select a built-in or published custom theme with themeId. Use coop-code to reset. An empty current means the stock theme. Appearance accepts light, dark or system. Custom themes placed in themesDir are published automatically."
            }));
        }
        // The four public identity fields are independent of transport and bind address.
        let descriptor = build_environment_descriptor_from_parts(&env, ServerMode::Web, "127.0.0.1");
        Ok(json!({
            "environmentId":env, "label":descriptor["label"], "serverVersion":descriptor["serverVersion"],
            "platform":descriptor["platform"], "preferences":preferences(&current)
        }))
    })
    .await
    .map_err(|_| invalid("Settings service unavailable."))?
}

fn owns_thread(
    db: &rusqlite::Connection,
    thread: &McpThreadScope,
    write: bool,
) -> rusqlite::Result<bool> {
    if thread.thread_id.trim().is_empty() || thread.provider_instance_id.trim().is_empty() {
        return Ok(false);
    }
    db.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM orchestration_v2_projection_threads t
           WHERE t.thread_id = ?1 AND t.deleted_at IS NULL AND t.archived_at IS NULL
             AND COALESCE(NULLIF(t.provider_instance_id, ''), NULLIF(json_extract(t.payload_json, '$.providerInstanceId'), ''), t.default_provider) = ?2
             AND (NOT ?3 OR (t.runtime_mode = 'full-access' AND t.interaction_mode = 'default'
               AND EXISTS (SELECT 1 FROM orchestration_v2_projection_runs r
                 WHERE r.thread_id = t.thread_id AND r.completed_at IS NULL
                   AND COALESCE(NULLIF(r.provider_instance_id, ''), r.provider) = ?2
                   AND r.status IN ('preparing','starting','running','waiting'))))
         )",
        rusqlite::params![thread.thread_id, thread.provider_instance_id, write],
        |row| row.get(0),
    )
}

fn update(settings: &SettingsStore, theme: bool, mut params: Value) -> ResultValue {
    if params.as_object().is_none_or(|fields| fields.is_empty()) {
        return Err(invalid("Provide at least one setting."));
    }
    let patch = if theme {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let iso = format_unix_secs_rfc3339(now.as_secs() as i64);
        let stamp = format!("{}.{:03}Z", iso.trim_end_matches('Z'), now.subsec_millis());
        let mut patch = json!({});
        if let Some(id) = params["themeId"].as_str() {
            patch["defaultTheme"] = json!(if id == "coop-code" { "" } else { id });
            patch["defaultThemeSetAt"] = json!(stamp);
        }
        if let Some(mode) = params["appearance"].as_str() {
            patch["defaultAppearance"] = json!(mode);
            patch["defaultAppearanceSetAt"] = json!(stamp);
        }
        patch
    } else {
        if let Some(style) = params
            .get_mut("sourceControlWritingStyle")
            .and_then(Value::as_object_mut)
        {
            if let Some(Value::String(text)) = style.get_mut("customInstructions") {
                *text = text.trim().to_owned();
            }
            // A legacy string would otherwise be replaced by the first partial object patch.
            if let Some(legacy) = settings.snapshot()["sourceControlWritingStyle"].as_str() {
                let text = legacy.trim();
                let mode = if text.is_empty() {
                    "repo_conventions"
                } else {
                    "custom"
                };
                style.entry("mode").or_insert(json!(mode));
                style.entry("customInstructions").or_insert(json!(text));
            }
        }
        params.take()
    };
    let updated = settings
        .apply_patch(&patch)
        .map_err(|_| invalid("Could not save settings."))?;
    if theme {
        let mut saved = json!({"published":false});
        for (key, stored) in [
            ("themeId", "defaultTheme"),
            ("appearance", "defaultAppearance"),
        ] {
            if patch.get(stored).is_some() {
                if updated[stored] != patch[stored] {
                    return Err(invalid("Saved settings differ from the requested theme."));
                }
                saved[key] = if key == "themeId" && updated[stored] == "" {
                    json!("coop-code")
                } else {
                    updated[stored].clone()
                };
            }
        }
        Ok(saved)
    } else {
        Ok(preferences(&updated))
    }
}

fn preferences(settings: &Value) -> Value {
    let style = &settings["sourceControlWritingStyle"];
    let instructions = style["customInstructions"]
        .as_str()
        .or_else(|| style.as_str())
        .unwrap_or_default()
        .trim();
    let mut chars = instructions.chars();
    let text: String = chars.by_ref().take(4000).collect();
    let default_mode = if style.is_string() && !instructions.is_empty() {
        "custom"
    } else {
        "repo_conventions"
    };
    let mut result = json!({
        "newWorktreesStartFromOrigin":settings["newWorktreesStartFromOrigin"].as_bool().unwrap_or(true),
        "enableProviderUpdateChecks":settings["enableProviderUpdateChecks"].as_bool().unwrap_or(false),
        "backgroundActivity":{"profile":settings["backgroundActivity"]["profile"].as_str().unwrap_or("balanced")},
        "sourceControlWritingStyle":{
            "mode":style["mode"].as_str().unwrap_or(default_mode),
            "customInstructions":text,"truncated":chars.next().is_some(),
            "followChangeRequestTemplates":style["followChangeRequestTemplates"].as_bool().unwrap_or(true)
        }
    });
    if let Some(mode @ ("local" | "worktree")) = settings["defaultThreadEnvMode"].as_str() {
        result["defaultThreadEnvMode"] = json!(mode);
    }
    result
}
