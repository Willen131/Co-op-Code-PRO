//! Dynamic provider instance hydration from settings.providerInstances, caches/*.json, userdata/providers/** & secrets/*.bin
//! Zero paid turns or interactive CLI spawns; preserves cached models/capabilities/versions

mod antigravity;
mod antigravity_version;
pub(crate) use antigravity_version::refresh_antigravity_version;
mod auth;
mod capabilities;
mod context_window;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use coop_server_runtime::built_in_provider_drivers;
use coop_server_runtime::provider_execution::programs::acp_models;
use serde_json::{Map, Value, json};

use crate::auth::unix_now_secs;
use crate::auth_schema::format_unix_secs_rfc3339;
use crate::provider_rpc::install;

pub use auth::managed_codex_runtime;
pub(crate) use auth::{has_managed_profile, managed_codex_runtimes, record_antigravity_auth};

fn collect_project_enabled(settings: &Value) -> HashMap<String, bool> {
    let mut project_enabled = HashMap::new();
    if let Some(overrides) = settings
        .get("projectSettingsOverrides")
        .and_then(Value::as_object)
    {
        for proj_ov in overrides.values() {
            if let Some(insts) = proj_ov.get("providerInstances").and_then(Value::as_object) {
                for (iid, cfg) in insts {
                    if cfg.get("enabled").and_then(Value::as_bool) == Some(true) {
                        project_enabled.insert(iid.clone(), true);
                    }
                }
            }
        }
    }
    project_enabled
}

fn resolve_display_name<'a>(
    instance_cfg: Option<&'a Value>,
    cache: Option<&'a Value>,
    default_name: &'a str,
) -> &'a str {
    instance_cfg
        .and_then(|c| c.get("displayName"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            cache
                .and_then(|c| {
                    c.get("displayName")
                        .or_else(|| c.pointer("/provider/displayName"))
                })
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or(default_name)
}

fn build_auth_object(auth_status: &str, cache: Option<&Value>) -> Map<String, Value> {
    let mut auth_obj = Map::new();
    auth_obj.insert(
        String::from("status"),
        Value::String(auth_status.to_owned()),
    );
    if let Some(cached_auth) = cache
        .and_then(|c| c.get("auth").or_else(|| c.pointer("/provider/auth")))
        .and_then(Value::as_object)
    {
        for (k, v) in cached_auth {
            if k != "status" {
                auth_obj.insert(k.clone(), v.clone());
            }
        }
    }
    auth_obj
}

pub fn build_providers_snapshot_for_home(home_dir: &Path, settings: &Value) -> Vec<Value> {
    refresh_snapshot(home_dir, settings, &Value::Null)
}

pub(crate) fn skill_cache(home: &Path, id: &str) -> Option<Value> {
    auth::read_instance_cache(home, id)
}

pub(crate) fn refresh_snapshot(home_dir: &Path, settings: &Value, request: &Value) -> Vec<Value> {
    let catalog = crate::provider_skills::Snapshot::new(home_dir, settings);
    let checked_at = format_unix_secs_rfc3339(unix_now_secs());
    let drivers = built_in_provider_drivers();
    let driver_index: HashMap<&str, usize> = drivers
        .iter()
        .enumerate()
        .map(|(idx, d)| (d.metadata().driver_kind, idx))
        .collect();
    let project_enabled = collect_project_enabled(settings);

    let mut ordered_ids: Vec<(String, String, Option<Value>)> = Vec::new();
    let mut seen: BTreeMap<String, bool> = BTreeMap::new();
    if let Some(configured) = settings.get("providerInstances").and_then(Value::as_object) {
        for (iid, cfg) in configured {
            let drv = cfg
                .get("driver")
                .and_then(Value::as_str)
                .unwrap_or(iid.as_str())
                .to_owned();
            seen.insert(iid.clone(), true);
            ordered_ids.push((iid.clone(), drv, Some(cfg.clone())));
        }
    }
    for drv in &drivers {
        let kind = drv.metadata().driver_kind;
        if !seen.contains_key(kind) {
            seen.insert(kind.to_owned(), true);
            ordered_ids.push((kind.to_owned(), kind.to_owned(), None));
        }
    }

    ordered_ids
        .into_iter()
        .map(|(instance_id, driver_kind, instance_cfg)| {
            let cache = auth::read_instance_cache(home_dir, &instance_id);
            let driver_opt = driver_index.get(driver_kind.as_str()).map(|&i| &drivers[i]);
            let (default_name, driver_available, fallback_models, probe_reason) =
                if let Some(drv) = driver_opt {
                    let meta = drv.metadata();
                    let probe = drv.probe_availability();
                    (meta.display_name, probe.available, probe.models, probe.reason)
                } else {
                    (driver_kind.as_str(), false, Vec::new(), None)
                };
            let display_name = resolve_display_name(instance_cfg.as_ref(), cache.as_ref(), default_name);
            let enabled = auth::resolve_instance_enabled(
                &instance_id,
                &driver_kind,
                instance_cfg.as_ref(),
                project_enabled.get(&instance_id).copied().unwrap_or(false),
            );
            let config = instance_cfg.as_ref().map_or(&Value::Null, |cfg| &cfg["config"]);
            let agy = (driver_kind == "antigravity")
                .then(|| antigravity_version::Selection::resolve(home_dir, &instance_id, config))
                .flatten();
            let legacy_agy = driver_kind == "antigravity"
                && antigravity_version::legacy(home_dir, &instance_id, config, cache.as_ref());
            let driver_available = if driver_kind == "antigravity" { agy.is_some() || legacy_agy } else { driver_available };
            let auth_probe = auth::probe_instance_auth(
                home_dir, &instance_id, &driver_kind, instance_cfg.as_ref(), cache.as_ref(), driver_available,
            );
            let status = if !enabled {
                "disabled"
            } else if auth_probe.installed && auth_probe.auth_status == "authenticated" {
                "ready"
            } else {
                "warning"
            };
            let managed = driver_kind == "codex" && instance_cfg.as_ref().is_some_and(auth::is_managed);
            let version = if managed {
                if auth_probe.installed { json!(install::VERSION) } else { Value::Null }
            } else if driver_kind == "antigravity" && !legacy_agy {
                json!(agy.as_ref().and_then(antigravity_version::Selection::cached))
            } else {
                cache
                    .as_ref()
                    .and_then(|c| c.get("version").or_else(|| c.pointer("/provider/version")))
                    .cloned()
                    .unwrap_or(Value::Null)
            };
            let mut models = auth::extract_cached_models(cache.as_ref(), &fallback_models);
            if driver_kind == "antigravity" {
                antigravity::hydrate(&mut models, cache.as_ref());
            }
            acp_models::hydrate(home_dir, &instance_id, &driver_kind, config, &mut models);
            context_window::merge_custom(config, &mut models);
            context_window::hydrate(&driver_kind, &mut models);
            let mut slash_commands = cache
                .as_ref()
                .and_then(|c| c.get("slashCommands").or_else(|| c.pointer("/provider/slashCommands")))
                .filter(|v| v.is_array())
                .cloned()
                .unwrap_or_else(|| json!([]));
            if enabled
                && auth_probe.installed
                && capabilities::advertises_compact(&driver_kind)
                && let Some(commands) = slash_commands.as_array_mut()
                && !commands.iter().any(|command| command["name"] == "compact")
            {
                commands.push(json!({"name": "compact"}));
            }
            let auth_obj = build_auth_object(auth_probe.auth_status, cache.as_ref());
            let caps = driver_opt.map(|driver| &driver.metadata().capabilities);
            let can_rollback = caps.is_some_and(|c| c.threads.can_rollback_thread && c.checkpointing.provider_can_rollback_conversation);
            let can_resume = caps.and_then(|c| c.turns.supports_native_resume).unwrap_or(false);
            let mut entry = json!({
                "continuation": {"groupKey": instance_id},
                "showInteractionModeToggle": caps.is_some_and(|c| c.planning.emits_proposed_plan),
                "reportsContextWindow": driver_opt.is_some_and(|d| d.metadata().supports_usage),
                "supportedRuntimeModes": capabilities::supported_runtime_modes(&driver_kind, &version, cache.as_ref()),
                "supportsConversationRollback": capabilities::supports_conversation_rollback(can_rollback, cache.as_ref()),
                "supportsTextGeneration": capabilities::supports_text_generation(&driver_kind, cache.as_ref()),
                "setup": capabilities::provider_setup(&driver_kind, managed, config, cache.as_ref()),
                "nativeSessions": capabilities::native_sessions(&driver_kind, can_resume, cache.as_ref()),
                "instanceId": instance_id,
                "driver": driver_kind,
                "displayName": display_name,
                "enabled": enabled,
                "installed": auth_probe.installed,
                "version": version,
                "status": status,
                "auth": Value::Object(auth_obj),
                "checkedAt": checked_at,
                "models": models,
                "slashCommands": slash_commands,
                "skills": [],
            });
            if let Some(obj) = entry.as_object_mut() {
                if let Some(configurable) = capabilities::configurable_providers(&driver_kind, cache.as_ref()) {
                    obj.insert(String::from("configurableProviders"), Value::Bool(configurable));
                }
                if let Some(rp) = auth_probe.runtime_paths {
                    obj.insert(String::from("runtimePaths"), rp);
                }
                if let Some(sub) = cache
                    .as_ref()
                    .and_then(|c| c.get("subProviders").or_else(|| c.pointer("/provider/subProviders")))
                    .filter(|v| v.is_array())
                {
                    obj.insert(String::from("subProviders"), sub.clone());
                }
                if let Some(reason) = probe_reason.filter(|r| !r.trim().is_empty()) {
                    obj.insert(String::from("message"), Value::String(reason));
                }
                capabilities::copy_optional_cache_fields(obj, cache.as_ref());
                if driver_kind == "antigravity" {
                    obj.insert("installedVersion".into(), version);
                }
            }
            catalog.hydrate(&mut entry, cache.as_ref().unwrap_or(&Value::Null), request);
            entry
        })
        .collect()
}
