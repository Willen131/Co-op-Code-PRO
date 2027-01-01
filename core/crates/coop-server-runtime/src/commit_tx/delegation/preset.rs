//! Resolve server-provided preset fields within the launch transaction. Only
//! that run receives its budget, including when the message starts in a queue.
use super::{CommandEnvelope, Result, ThreadProjection, Value, json, reject};
use crate::{READ_ONLY_SUBAGENT_BRIEFING_GUARD, format_readonly_full_access_rejection};
use coop_primitives::{InteractionMode, RuntimeMode};
use serde_json::Map;

type Fields = Map<String, Value>;

#[derive(Default)]
pub(crate) struct Preset {
    id: Option<String>,
    pub(crate) read_only: bool,
    budget: Option<Value>,
    prewarm: Option<Value>,
    ceilings: Option<(RuntimeMode, InteractionMode)>,
}

impl Preset {
    fn take(cmd: &mut CommandEnvelope, state: &ThreadProjection) -> Result<Self> {
        let fields = &mut cmd.command.fields;
        let id = fields
            .remove("presetId")
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.contains(char::is_control))
                    .map(str::to_owned)
                    .ok_or_else(|| reject("Invalid presetId"))
            })
            .transpose()?;
        let read_only = match fields.remove("presetReadOnly") {
            Some(Value::Bool(value)) => value,
            None => false,
            _ => return Err(reject("Invalid presetReadOnly")),
        };
        let budget = fields.remove("presetBudget").filter(|v| !v.is_null());
        if budget.as_ref().is_some_and(|v| !v.is_object()) {
            return Err(reject("Invalid presetBudget"));
        }
        if read_only
            && fields
                .get("runtimeMode")
                .is_some_and(|v| v == "full-access")
        {
            return Err(reject(format_readonly_full_access_rejection(id.as_deref())));
        }
        let prewarm = fields
            .remove("presetPrewarmToolGroups")
            .filter(Value::is_array);
        // Bind the maximum privileges to this particular run before it can
        // wait in a queue. Later thread changes can only narrow them.
        let mode = fields.remove("presetRuntimeModeCeiling");
        let interaction = fields.remove("presetInteractionModeCeiling");
        let scheduled = fields.contains_key("scheduledTaskId")
            || fields
                .get("initialMessage")
                .is_some_and(|m| m.get("scheduledTaskId").is_some());
        let ceilings = if scheduled || id.is_some() || budget.is_some() || prewarm.is_some() {
            let (mut runtime, mut policy) = if cmd.command.command_type == "message.dispatch" {
                // The scheduler checked the binding before entering this write transaction.
                // A concurrent mode change invalidates that decision, even without a preset.
                if scheduled
                    && (mode.is_some() || interaction.is_some())
                    && (mode != Some(json!(state.thread.runtime_mode))
                        || interaction != Some(json!(state.thread.interaction_mode)))
                {
                    return Err(reject("The destination thread permission mode changed."));
                }
                (state.thread.runtime_mode, state.thread.interaction_mode)
            } else {
                (
                    fields
                        .get("runtimeMode")
                        .cloned()
                        .map(serde_json::from_value)
                        .transpose()
                        .map_err(reject)?
                        .unwrap_or_default(),
                    fields
                        .get("interactionMode")
                        .cloned()
                        .map(serde_json::from_value)
                        .transpose()
                        .map_err(reject)?
                        .unwrap_or_default(),
                )
            };
            if let Some(limit) = cmd.max_runtime_mode_ceiling {
                runtime = runtime.min(limit);
            }
            if let Some(limit) = mode {
                runtime = runtime.min(serde_json::from_value(limit).map_err(reject)?);
            }
            if let Some(limit) = interaction {
                policy = policy.min(serde_json::from_value(limit).map_err(reject)?);
            }
            Some((runtime, policy))
        } else {
            None
        };
        Ok(Self {
            ceilings,
            id,
            read_only,
            budget,
            prewarm,
        })
    }

    pub(crate) fn apply_run(&self, run: &mut Value) {
        if let Some(id) = &self.id {
            run["presetId"] = json!(id);
        }
        if self.read_only {
            run["presetReadOnly"] = json!(true);
        } else if let Some((runtime, interaction)) = self.ceilings {
            run["presetRuntimeModeCeiling"] = json!(runtime);
            run["presetInteractionModeCeiling"] = json!(interaction);
            if let Some(groups) = &self.prewarm {
                run["presetPrewarmToolGroups"] = groups.clone();
            }
        }
        if let Some(budget) = &self.budget {
            run["presetBudget"] = budget.clone();
        }
    }

    pub(super) fn apply_tags(&self, fields: &mut Fields, inherited: bool) -> Result {
        if !inherited && self.id.is_none() && !self.read_only {
            return Ok(());
        }
        let mut tags: Vec<String> = match fields.remove("tags") {
            None | Some(Value::Null) => Vec::new(),
            Some(value) => serde_json::from_value(value).map_err(reject)?,
        };
        tags.retain(|tag| !tag.starts_with("coop:preset:") && !(inherited && one_shot(tag)));
        if let Some(id) = &self.id {
            tags.push(format!("coop:preset:{id}"));
        }
        if self.read_only && !tags.iter().any(|s| s == "coop:read-only") {
            tags.push("coop:read-only".into());
        }
        fields.insert("tags".into(), json!(tags));
        Ok(())
    }
}

fn one_shot(tag: &str) -> bool {
    matches!(tag, "coop:tool-budget-wrap" | "coop:silent-on-pass")
        || [
            "coop:relay-",
            "coop:max-",
            "coop:quota-fallback",
            "coop:model-fallback-notice:",
            "coop:delegated-attachment:",
            "coop:vision-offloaded-msg:",
        ]
        .iter()
        .any(|prefix| tag.starts_with(prefix))
}

fn constrain(fields: &mut Fields) {
    fields.insert("runtimeMode".into(), json!(RuntimeMode::ApprovalRequired));
    fields.insert("interactionMode".into(), json!(InteractionMode::Plan));
}

fn guard(fields: &mut Fields, key: &str) -> Result {
    let text = fields
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| reject("Missing read-only prompt"))?;
    if !text.starts_with(READ_ONLY_SUBAGENT_BRIEFING_GUARD) {
        fields.insert(
            key.into(),
            json!(format!("{READ_ONLY_SUBAGENT_BRIEFING_GUARD}\n\n{text}")),
        );
    }
    Ok(())
}

pub(super) fn for_child(cmd: &mut CommandEnvelope, state: &ThreadProjection) -> Result<Preset> {
    let mut preset = Preset::take(cmd, state)?;
    let fields = &mut cmd.command.fields;
    preset.read_only |= state.thread.is_read_only() || cmd.parent_read_only;
    if preset.read_only {
        if fields
            .get("verifyCommand")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return Err(reject(
                "Read-only delegated subagents cannot run verifyCommand.",
            ));
        }
        constrain(fields);
        fields.remove("workspaceStrategy");
        fields.insert("approvalDelegation".into(), json!("user"));
        if let Some(task) = fields.get("task").and_then(Value::as_str) {
            let title = task
                .strip_prefix(READ_ONLY_SUBAGENT_BRIEFING_GUARD)
                .unwrap_or(task)
                .trim_start()
                .chars()
                .take(80)
                .collect::<String>();
            fields.entry("title").or_insert(json!(title));
        }
        guard(fields, "task")?;
    }
    Ok(preset)
}

pub(crate) fn for_launch(cmd: &mut CommandEnvelope, state: &ThreadProjection) -> Result<Preset> {
    let kind = cmd.command.command_type.as_str();
    if !matches!(kind, "thread.create" | "message.dispatch") {
        return Ok(Preset::default());
    }
    let preset = Preset::take(cmd, state)?;
    let fields = &mut cmd.command.fields;
    if cmd.command.command_type == "thread.create" {
        preset.apply_tags(fields, false)?;
        if preset.read_only {
            constrain(fields);
            if let Some(initial) = fields
                .get_mut("initialMessage")
                .and_then(Value::as_object_mut)
            {
                guard(initial, "text")?;
                if initial
                    .get("dispatchMode")
                    .is_some_and(|m| m["type"] == "defer_start")
                {
                    return Err(reject("Read-only presets require a shared workspace."));
                }
            }
        }
    } else if preset.read_only {
        if !state.thread.is_read_only()
            || state.thread.runtime_mode != RuntimeMode::ApprovalRequired
            || state.thread.interaction_mode != InteractionMode::Plan
        {
            return Err(reject(
                "Read-only preset requires a read-only bound thread in approval-required plan mode.",
            ));
        }
        if fields.contains_key("deliveryIntent")
            || !matches!(
                fields
                    .get("dispatchMode")
                    .and_then(|mode| mode["type"].as_str()),
                Some("start_immediately" | "queue_after_active")
            )
        {
            return Err(reject("Read-only preset requires a new turn."));
        }
        guard(fields, "text")?;
    }
    Ok(preset)
}

#[cfg(test)]
#[path = "preset_tests.rs"]
mod tests;
