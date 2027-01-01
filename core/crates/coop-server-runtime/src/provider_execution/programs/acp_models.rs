//! Per-instance ACP reasoning choices observed during a real session.
//! The provider's original inventory is read-only. Never project one model's choices onto another.
use super::ProgramMeta;
mod levels;
mod target;
pub(crate) use levels::LevelEvidence;
pub(crate) use target::matches_target;
#[cfg(test)]
mod tests;
use crate::provider_execution::validate_driver_option;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

// Bound both parsing work and disk usage. Eviction drops only learned overrides.
const MAX_MODELS: usize = 128;
const MAX_CHOICES: usize = 64;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_SLUG_BYTES: usize = 512;

#[derive(Debug, Clone)]
pub struct Cache {
    path: PathBuf,
    driver: String,
    command: String,
    pub(crate) changes: Option<tokio::sync::watch::Sender<()>>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Observation {
    slug: String,
    options: Vec<Reasoning>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rejected: Vec<String>,
    #[serde(default)]
    partial: bool,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Reasoning {
    id: String,
    choices: Vec<String>,
    current: Option<String>,
}

fn option_id<'a>(driver: &str, key: &'a str) -> Option<&'a str> {
    match (driver, key) {
        ("antigravity", "thought_level" | "effort")
        | ("grok", "reasoningEffort")
        | ("fx", "effort") => Some(key),
        ("kiro", coop_provider_acp::KIRO_EFFORT_CONFIG_ID) => Some("effort"),
        _ => None,
    }
}

fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s != "default"
        && s.len() <= MAX_SLUG_BYTES
        && s.trim() == s
        && !s.contains(char::is_control)
}

fn valid_choice(driver: &str, id: &str, choice: &str) -> bool {
    choice.trim() == choice && validate_driver_option(driver, id, &json!(choice))
}

impl Observation {
    fn from_session(driver: &str, selected: &str, response: &Value) -> Option<Self> {
        let configs = response["configOptions"].as_array()?;
        let slug = target::observed_slug(driver, selected, response)?;
        let mut options = Vec::new();
        for config in configs {
            let Some(id) = option_id(driver, config["id"].as_str()?) else {
                continue;
            };
            let mut choices = Vec::new();
            for item in config["options"].as_array()? {
                // ACP supports grouped select options as well as a flat list.
                for entry in item["options"]
                    .as_array()
                    .map_or(std::slice::from_ref(item), Vec::as_slice)
                {
                    let value = entry["value"].as_str().or_else(|| entry["id"].as_str())?;
                    if choices.len() >= MAX_CHOICES || !valid_choice(driver, id, value) {
                        return None;
                    }
                    if !choices.iter().any(|v| v == value) {
                        choices.push(value.to_owned());
                    }
                }
            }
            if options.iter().any(|opt: &Reasoning| opt.id == id) {
                return None;
            }
            if choices.is_empty() {
                continue;
            }
            let current = config["currentValue"]
                .as_str()
                .filter(|v| choices.iter().any(|c| c == *v))
                .map(str::to_owned);
            options.push(Reasoning {
                id: id.to_owned(),
                choices,
                current,
            });
        }
        // ACP configOptions always replaces the full set, including an empty set.
        Some(Self {
            slug: slug.to_owned(),
            options,
            rejected: Vec::new(),
            partial: false,
        })
    }
}

fn plain(path: &Path, directory: bool) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return false;
            }
        }
        if directory {
            metadata.is_dir()
        } else {
            metadata.is_file()
        }
    })
}

fn reasoning(driver: &str, descriptor: &Value) -> bool {
    descriptor["role"] == "reasoning"
        || descriptor["id"].as_str().is_some_and(|id| {
            option_id(driver, id).is_some()
                || (driver == "kiro" && id == "effort")
                || (driver == "acpRegistry"
                    && matches!(id, "effort" | "reasoningEffort" | "thought_level"))
        })
}

/// Unverified legacy rows may contain a copy of the default model's reasoning options.
/// Never infer support from that copy or change the user's explicit custom descriptors.
pub fn hydrate(home: &Path, instance: &str, driver: &str, config: &Value, models: &mut [Value]) {
    if models.is_empty()
        || !matches!(
            driver,
            "antigravity" | "kiro" | "grok" | "fx" | "acpRegistry"
        )
    {
        return;
    }
    if driver == "antigravity" {
        levels::prune_broadcast(models);
    }
    if driver != "acpRegistry"
        && plain(&home.join("acp-models"), true)
        && let Some(file) = cache_path(home, instance, driver, config)
        && plain(&file, false)
        && let Some(path) = super::resolve_program(driver, config, Some(home), false)
        && let Some(cache) = Cache::new(home, instance, driver, config, &path)
    {
        cache.apply(models);
    }
    for model in models {
        if model["isCustom"] != true
            && model["capabilitiesProbed"] == false
            && let Some(descriptors) = model
                .pointer_mut("/capabilities/optionDescriptors")
                .and_then(Value::as_array_mut)
        {
            descriptors.retain(|d| !reasoning(driver, d));
        }
    }
}

fn cache_path(home: &Path, instance: &str, driver: &str, config: &Value) -> Option<PathBuf> {
    let identity =
        serde_json::to_vec(&(driver, instance, &config["homePath"], &config["setupMode"])).ok()?;
    let name = format!("{:x}.json", Sha256::digest(identity));
    Some(home.join("acp-models").join(name))
}

impl Cache {
    pub(crate) fn new(
        home: &Path,
        instance: &str,
        driver: &str,
        config: &Value,
        path: &Path,
    ) -> Option<Self> {
        if !matches!(driver, "antigravity" | "kiro" | "grok" | "fx") {
            return None;
        }
        // Changing the executable or profile invalidates observations. Never use an agent
        // supplied string directly as a path component, nor store its environment.
        let metadata = path.metadata().ok();
        let command = serde_json::to_vec(&(
            path,
            metadata.as_ref().map(fs::Metadata::len),
            metadata.and_then(|m| m.modified().ok()),
        ))
        .ok()?;
        Some(Self {
            path: cache_path(home, instance, driver, config)?,
            command: format!("{:x}", Sha256::digest(command)),
            driver: driver.to_owned(),
            changes: None,
        })
    }

    fn load(&self) -> Option<Vec<Observation>> {
        if !plain(self.path.parent()?, true) || !plain(&self.path, false) {
            return None;
        }
        let mut data = Vec::new();
        fs::File::open(&self.path)
            .ok()?
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut data)
            .ok()?;
        if data.len() > MAX_BYTES {
            return None;
        }
        let (command, entries): (String, Vec<Observation>) = serde_json::from_slice(&data).ok()?;
        if command != self.command
            || entries.len() > MAX_MODELS
            || !entries.iter().all(|e| {
                valid_slug(&e.slug)
                    && e.options.len() <= 2
                    && e.options.iter().all(|o| {
                        (option_id(&self.driver, &o.id) == Some(o.id.as_str())
                            || (self.driver == "kiro" && o.id == "effort"))
                            && (1..=MAX_CHOICES).contains(&o.choices.len())
                            && o.choices
                                .iter()
                                .all(|v| valid_choice(&self.driver, &o.id, v))
                            && o.current.as_ref().is_none_or(|v| o.choices.contains(v))
                    })
                    && e.valid_evidence(&self.driver)
            })
        {
            return None;
        }
        Some(entries)
    }

    fn apply(&self, models: &mut [Value]) {
        let Some(entries) = self.load() else { return };
        let observed: HashMap<_, _> = entries.iter().map(|e| (e.slug.as_str(), e)).collect();
        for model in models {
            if model["isCustom"] == true {
                continue;
            }
            let Some(entry) = model["slug"].as_str().and_then(|slug| observed.get(slug)) else {
                continue;
            };
            if !model["capabilities"].is_object() {
                model["capabilities"] = json!({});
            }
            let mut descriptors = match model["capabilities"]["optionDescriptors"].take() {
                Value::Array(items) => items,
                _ => Vec::new(),
            };
            if entry.partial {
                entry.apply_partial(&mut descriptors);
            } else {
                descriptors.retain(|d| {
                    !reasoning(&self.driver, d) || entry.options.iter().any(|o| d["id"] == o.id)
                });
            }
            for option in &entry.options {
                let idx = descriptors.iter().position(|d| d["id"] == option.id);
                let mut descriptor = idx.map_or_else(
                    || json!({"id":option.id, "label":option.id}),
                    |i| descriptors.remove(i),
                );
                let mut previous: HashMap<_, _> = option
                    .choices
                    .iter()
                    .map(|id| (id.as_str(), None))
                    .collect();
                for choice in descriptor["options"].as_array().into_iter().flatten() {
                    if let Some(id) = choice["id"].as_str()
                        && let Some(slot) = previous.get_mut(id)
                    {
                        *slot = Some(choice);
                    }
                }
                let items: Vec<_> = option
                    .choices
                    .iter()
                    .map(|value| {
                        previous
                            .remove(value.as_str())
                            .flatten()
                            .cloned()
                            .unwrap_or_else(|| json!({"id":value,"label":value}))
                    })
                    .collect();
                descriptor["type"] = json!("select");
                descriptor["role"] = json!("reasoning");
                if entry.partial {
                    levels::merge_choices(&mut descriptor, items);
                } else {
                    descriptor["options"] = Value::Array(items);
                }
                if let Some(current) = &option.current {
                    descriptor["currentValue"] = json!(current);
                } else if let Some(fields) = descriptor.as_object_mut() {
                    fields.remove("currentValue");
                }
                descriptors.insert(idx.unwrap_or(descriptors.len()), descriptor);
            }
            model["capabilities"]["optionDescriptors"] = Value::Array(descriptors);
            model["capabilitiesProbed"] = Value::Bool(true);
        }
    }

    fn save(&self, mut observation: Observation, evidence: LevelEvidence) -> io::Result<bool> {
        // All sessions for a server home share one writer. Readers only see renamed snapshots.
        static WRITER: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        let _guard = WRITER.lock();
        let dir = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        match fs::create_dir(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        if !plain(dir, true) || (self.path.try_exists()? && !plain(&self.path, false)) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut entries = self.load().unwrap_or_default();
        let index = entries.iter().position(|e| e.slug == observation.slug);
        observation.merge_evidence(index.map(|i| &entries[i]), evidence)?;
        if let Some(index) = index {
            if entries[index] == observation {
                return Ok(false);
            }
            entries.remove(index);
        }
        entries.insert(0, observation);
        entries.truncate(MAX_MODELS);
        // Store the command fingerprint in the file so CLI upgrades replace one bounded slot.
        let mut data = vec![b'['];
        serde_json::to_writer(&mut data, &self.command)?;
        data.extend_from_slice(b",[");
        let first = data.len();
        for entry in entries {
            let start = data.len();
            if start > first {
                data.push(b',');
            }
            serde_json::to_writer(&mut data, &entry)?;
            if data.len() + 2 > MAX_BYTES {
                data.truncate(start);
                break;
            }
        }
        data.extend_from_slice(b"]]");
        let tmp = self.path.with_extension("pending");
        if plain(&tmp, false) {
            fs::remove_file(&tmp)?;
        }
        let mut file = fs::File::create_new(&tmp)?;
        let result = file.write_all(&data).and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| fs::rename(&tmp, &self.path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result.map(|()| true)
    }
}

/// The caller must supply a confirmed target session, never a pre-switch snapshot.
pub(crate) async fn observe(
    meta: Option<&ProgramMeta>,
    driver: &str,
    selected: &str,
    response: &Value,
) -> bool {
    let Some(observation) = Observation::from_session(driver, selected, response) else {
        return false;
    };
    persist(meta, driver, observation, LevelEvidence::default()).await
}

/// A confirmed model switch proves the tier even when the ACK omitted configOptions.
/// Keep only this family's advertised choices, keyed by the catalog slug.
pub(crate) async fn observe_inline(
    meta: Option<&ProgramMeta>,
    slug: &str,
    tier: &str,
    choices: Vec<&str>,
) -> bool {
    if !valid_slug(slug) || !choices.contains(&tier) {
        return false;
    }
    let option = Reasoning {
        id: "thought_level".into(),
        choices: choices.into_iter().map(str::to_owned).collect(),
        current: Some(tier.to_owned()),
    };
    let observation = Observation {
        slug: slug.to_owned(),
        options: vec![option],
        rejected: Vec::new(),
        partial: false,
    };
    let evidence = LevelEvidence {
        accepted: Some(tier.to_owned()),
        rejected: vec![],
    };
    persist(meta, "antigravity", observation, evidence).await
}

pub(crate) async fn observe_levels(
    meta: Option<&ProgramMeta>,
    selected: &str,
    response: &Value,
    evidence: &LevelEvidence,
) -> bool {
    let Some(observation) = Observation::from_levels(selected, response, evidence) else {
        return false;
    };
    persist(meta, "antigravity", observation, evidence.clone()).await
}

async fn persist(
    meta: Option<&ProgramMeta>,
    driver: &str,
    observation: Observation,
    evidence: LevelEvidence,
) -> bool {
    let Some(cache) = meta
        .and_then(|m| m.acp_cache.as_ref())
        .filter(|c| c.driver == driver)
    else {
        return false;
    };
    let cache = cache.clone();
    let write = tokio::task::spawn_blocking(move || {
        let changed = cache.save(observation, evidence)?;
        // The originating turn can be cancelled while the blocking write is in flight.
        if changed && let Some(changes) = cache.changes {
            changes.send_replace(());
        }
        Ok::<_, io::Error>(changed)
    });
    match write.await {
        Ok(Ok(changed)) => return changed,
        Ok(Err(err)) => {
            tracing::warn!(driver, kind = ?err.kind(), "could not update ACP model observations")
        }
        Err(_) => tracing::warn!(driver, "ACP model observation writer stopped"),
    }
    false
}
