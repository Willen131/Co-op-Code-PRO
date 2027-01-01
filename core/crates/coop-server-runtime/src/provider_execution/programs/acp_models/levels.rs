//! Antigravity can acknowledge a level without sending a model inventory.
//! A successful request confirms one choice, not the absence of every other choice.
use super::{MAX_CHOICES, Observation, Reasoning, target, valid_choice};
use serde_json::Value;
use std::io;

const LEVEL: &str = "thought_level";
const DRIVER: &str = "antigravity";
const DESCRIPTORS: &str = "/capabilities/optionDescriptors";

#[derive(Clone, Debug, Default)]
pub(crate) struct LevelEvidence {
    pub rejected: Vec<String>,
    pub accepted: Option<String>,
}

fn valid(level: &str) -> bool {
    valid_choice(DRIVER, LEVEL, level)
}

impl Observation {
    pub(super) fn from_levels(
        selected: &str,
        response: &Value,
        evidence: &LevelEvidence,
    ) -> Option<Self> {
        if evidence.rejected.len() > MAX_CHOICES
            || !evidence.rejected.iter().all(|s| valid(s))
            || evidence
                .accepted
                .as_ref()
                .is_some_and(|s| !valid(s) || evidence.rejected.contains(s))
        {
            return None;
        }
        if response.get("configOptions").is_some() {
            return Self::from_session(DRIVER, selected, response);
        }
        if (evidence.rejected.is_empty() && evidence.accepted.is_none())
            || !(response.is_object() || response.is_null())
        {
            return None;
        }
        Some(Self {
            slug: target::observed_slug(DRIVER, selected, response)?.to_owned(),
            options: Vec::new(),
            rejected: Vec::new(),
            partial: true,
        })
    }

    pub(super) fn valid_evidence(&self, driver: &str) -> bool {
        if driver != DRIVER {
            return !self.partial && self.rejected.is_empty();
        }
        self.rejected.len() <= MAX_CHOICES
            && self.rejected.iter().all(|level| valid(level))
            && self.options.iter().all(|o| {
                (!self.partial || o.id == LEVEL)
                    && (o.id != LEVEL || !o.choices.iter().any(|v| self.rejected.contains(v)))
            })
    }

    // Called under the cache writer lock, so two sessions observing different
    // choices for the same slug cannot overwrite one another's evidence.
    pub(super) fn merge_evidence(
        &mut self,
        previous: Option<&Self>,
        evidence: LevelEvidence,
    ) -> io::Result<()> {
        let missing_snapshot = self.partial;
        if let Some(old) = previous {
            self.rejected.clone_from(&old.rejected);
            if self.partial {
                self.partial = old.partial;
                self.options.clone_from(&old.options);
            }
        }
        self.rejected.extend(evidence.rejected);
        self.rejected.sort_unstable();
        self.rejected.dedup();
        if let Some(level) = evidence.accepted {
            self.rejected.retain(|v| *v != level);
            if let Some(option) = self.options.iter_mut().find(|o| o.id == LEVEL) {
                if !option.choices.contains(&level) {
                    option.choices.push(level.clone());
                }
                option.current = Some(level);
            } else if missing_snapshot {
                self.options.push(Reasoning {
                    id: LEVEL.to_owned(),
                    choices: vec![level.clone()],
                    current: Some(level),
                });
            }
        }
        if let Some(option) = self.options.iter_mut().find(|o| o.id == LEVEL) {
            option.choices.retain(|v| !self.rejected.contains(v));
            if option
                .current
                .as_ref()
                .is_some_and(|v| self.rejected.contains(v))
            {
                option.current = None;
            }
            if option.choices.len() > MAX_CHOICES {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        self.options.retain(|o| !o.choices.is_empty());
        if self.rejected.len() > MAX_CHOICES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    pub(super) fn apply_partial(&self, descriptors: &mut Vec<Value>) {
        descriptors.retain_mut(|d| {
            d["id"] != LEVEL || trim_choices(d, |v| !self.rejected.iter().any(|r| r == v))
        });
    }
}

fn trim_choices(descriptor: &mut Value, keep: impl Fn(&str) -> bool) -> bool {
    let Some(items) = descriptor["options"].as_array_mut() else {
        return false;
    };
    items.retain(|item| item["id"].as_str().is_some_and(&keep));
    if items.is_empty() {
        return false;
    }
    if let Some(fields) = descriptor.as_object_mut() {
        for key in ["currentValue", "default"] {
            if fields
                .get(key)
                .and_then(Value::as_str)
                .is_some_and(|v| !keep(v))
            {
                fields.remove(key);
            }
        }
    }
    true
}

pub(super) fn merge_choices(descriptor: &mut Value, confirmed: Vec<Value>) {
    let Some(items) = descriptor["options"].as_array_mut() else {
        descriptor["options"] = Value::Array(confirmed);
        return;
    };
    for item in confirmed {
        if !items.iter().any(|v| v["id"] == item["id"]) {
            items.push(item);
        }
    }
}

pub(super) fn prune_broadcast(models: &mut [Value]) {
    let Some(index) = models
        .iter()
        .position(|m| m["isDefault"] == true && m["isCustom"] != true)
        .or_else(|| models.iter().position(|m| m["isCustom"] != true))
    else {
        return;
    };
    let (left, rest) = models.split_at_mut(index);
    let Some((default, right)) = rest.split_first_mut() else {
        return;
    };
    let Some(source) = default
        .pointer(DESCRIPTORS)
        .and_then(Value::as_array)
        .and_then(|list| {
            list.iter()
                .find(|d| d["id"] == LEVEL && d["currentValue"].is_string())
        })
    else {
        return;
    };
    for model in left.iter_mut().chain(right) {
        if model["isCustom"] == true
            || model["capabilitiesProbed"] == true
            || model["slug"] == default["slug"]
        {
            continue;
        }
        let Some(descriptors) = model.pointer_mut(DESCRIPTORS).and_then(Value::as_array_mut) else {
            continue;
        };
        descriptors
            .retain_mut(|d| *d != *source || trim_choices(d, |v| !matches!(v, "xhigh" | "max")));
    }
}
