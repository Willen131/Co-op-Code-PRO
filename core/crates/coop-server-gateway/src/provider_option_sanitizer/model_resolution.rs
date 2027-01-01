//! Resolve only within the selected instance. Fuzzy matches are diagnostics, never substitutions.
use super::{diagnostic_id, model_descriptors};
use coop_primitives::model_id::{fold, split_acp_tier};
use serde_json::Value;
use std::collections::HashSet;

fn slug(row: &Value) -> Option<&str> {
    row["slug"]
        .as_str()
        .or_else(|| row["id"].as_str())
        .or_else(|| row.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty() && !id.starts_with('-') && !id.contains(char::is_control))
}

fn labels(row: &Value) -> impl Iterator<Item = &str> {
    [slug(row), row["id"].as_str(), row["name"].as_str()]
        .into_iter()
        .flatten()
        .chain(
            row["aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        )
}

struct Catalog<'a> {
    settings: &'a Value,
    providers: &'a [Value],
    instance: &'a str,
    driver: &'a str,
    runtime: &'a [Value],
    hidden: HashSet<&'a str>,
}

impl Catalog<'_> {
    fn entries(&self) -> impl Iterator<Item = (&str, &Value)> {
        let config = &self.settings["providerInstances"][self.instance]["config"];
        self.runtime
            .iter()
            .chain(config["customModels"].as_array().into_iter().flatten())
            .filter_map(|row| Some((slug(row)?, row)))
    }

    fn matched(&self, requested: &str, explicit: bool) -> Result<Option<String>, String> {
        if self.hidden.contains(requested) {
            return self.unavailable(requested, explicit).map(Some);
        }
        if requested == "default"
            || (self.driver == "antigravity" && requested == "antigravity-default")
        {
            return Ok(Some(requested.to_owned()));
        }
        let folded = fold(requested);
        let mut hidden_match = false;
        for rank in 0..3 {
            let mut hits = self.entries().filter_map(|(id, row)| {
                let matched = match rank {
                    0 => id == requested || row["id"] == requested,
                    1 => labels(row).any(|label| label.eq_ignore_ascii_case(requested)),
                    _ => !folded.is_empty() && labels(row).any(|label| fold(label) == folded),
                };
                if !matched {
                    return None;
                }
                if self.hidden.contains(id) {
                    hidden_match = true;
                    return None;
                }
                Some(id)
            });
            if let Some(first) = hits.next() {
                if !hits.any(|id| id != first) {
                    return Ok(Some(first.to_owned()));
                }
                return if explicit {
                    Err(self.suggestions(requested, "Ambiguous", Some((rank, &folded))))
                } else {
                    Ok(Some(requested.to_owned()))
                };
            }
            if hidden_match {
                return self.unavailable(requested, explicit).map(Some);
            }
        }
        Ok(None)
    }

    fn resolve<'r>(
        &self,
        requested: &'r str,
        explicit: bool,
    ) -> Result<(String, Option<&'r str>), String> {
        if let Some(slug) = self.matched(requested, explicit)? {
            return Ok((slug, None));
        }
        // A custom model or alias may itself end in "-high". Only split an
        // unmatched ID whose base belongs to this provider instance.
        if self.driver == "antigravity"
            && let Some((base, level)) = split_acp_tier(requested)
            && !matches!(base, "default" | "antigravity-default")
            && let Some(slug) = self.matched(base, explicit)?
        {
            if self.hidden.contains(format!("{slug}-{level}").as_str()) {
                return self.unavailable(requested, explicit).map(|id| (id, None));
            }
            return Ok((slug, Some(level)));
        }
        // Other drivers can route uncatalogued IDs through gateways and custom backends.
        // Custom-only and sentinel-only lists do not prove an ACP discovery took place.
        let closed = self.driver == "antigravity"
            && self.runtime.iter().any(|row| {
                row["isCustom"] != true
                    && slug(row).is_some_and(|s| !matches!(s, "default" | "antigravity-default"))
            });
        if explicit && closed {
            return Err(self.suggestions(requested, "Unknown", None));
        }
        Ok((requested.to_owned(), None))
    }

    fn unavailable(&self, requested: &str, explicit: bool) -> Result<String, String> {
        if !explicit {
            return Ok(requested.to_owned());
        }
        Err(format!(
            "Model is not available for {}. Use orchestrator_capabilities to inspect available models and options.",
            diagnostic_id(self.instance)
        ))
    }

    fn suggestions(&self, query: &str, reason: &str, collision: Option<(u8, &str)>) -> String {
        let key = fold(&diagnostic_id(query));
        let tokens = tokens(query);
        let mut best = Vec::with_capacity(4);
        for (id, row) in self.entries() {
            if self.hidden.contains(id)
                || matches!(id, "default" | "antigravity-default")
                || best.iter().any(|(_, saved)| *saved == id)
            {
                continue;
            }
            if let Some((rank, folded)) = collision {
                let matches = match rank {
                    0 => id == query || row["id"] == query,
                    1 => labels(row).any(|name| name.eq_ignore_ascii_case(query)),
                    _ => labels(row).any(|name| fold(name) == folded),
                };
                if !matches {
                    continue;
                }
            }
            let score = similarity(&tokens, &key, id);
            best.push((std::cmp::Reverse(score), id));
            best.sort_unstable();
            best.truncate(3);
        }
        let choices = best
            .into_iter()
            .map(|(_, id)| {
                let mut label = format!("'{}'", diagnostic_id(id));
                if let Some(descriptors) =
                    model_descriptors(self.settings, self.providers, self.instance, id)
                {
                    let options = descriptors.allowed(self.driver);
                    if options != "none" {
                        label.push_str(&format!(" (options: {options})"));
                    }
                }
                label
            })
            .collect::<Vec<_>>();
        let mut message = format!(
            "{reason} model '{}' for {}.",
            diagnostic_id(query),
            diagnostic_id(self.instance)
        );
        if !choices.is_empty() {
            message.push_str(&format!(" Did you mean: {}?", choices.join(", ")));
        }
        message.push_str(" Use orchestrator_capabilities to inspect available models and options.");
        message
    }
}

fn tokens(raw: &str) -> HashSet<String> {
    diagnostic_id(raw)
        .split(['-', '_', '.', ' '])
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

fn similarity(query: &HashSet<String>, key: &str, id: &str) -> usize {
    let parts = tokens(id);
    let common = query.intersection(&parts).count();
    let overlap = 500 * common / (query.len() + parts.len()).max(1);
    let candidate = fold(&diagnostic_id(id));
    let mut row: Vec<usize> = (0..=key.len()).collect();
    for (i, a) in candidate.bytes().enumerate() {
        let mut diagonal = i;
        row[0] = i + 1;
        for (j, b) in key.bytes().enumerate() {
            let prev = row[j + 1];
            row[j + 1] = (row[j].min(prev) + 1).min(diagonal + usize::from(a != b));
            diagonal = prev;
        }
    }
    overlap + 750 - 750 * row[key.len()] / key.len().max(candidate.len()).max(1)
}

pub(super) fn resolve<'r>(
    settings: &Value,
    providers: &[Value],
    instance: &str,
    driver: &str,
    requested: &'r str,
    explicit: bool,
) -> Result<(String, Option<&'r str>), String> {
    if settings["managedPolicy"]["limits"]["providers"]["allowedDrivers"]
        .as_array()
        .is_some_and(|allowed| !allowed.iter().any(|item| item == driver))
    {
        return Err("Provider is disabled by managed policy.".to_owned());
    }
    let runtime = providers
        .iter()
        .find(|row| row["instanceId"] == instance)
        .and_then(|row| row["models"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let hidden = settings["providerModelPreferences"][instance]["hiddenModels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    Catalog {
        settings,
        providers,
        instance,
        driver,
        runtime,
        hidden,
    }
    .resolve(requested, explicit)
}
