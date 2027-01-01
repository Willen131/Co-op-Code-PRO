//! Validate before attachments, workspace allocation and durable handoff. Recheck
//! inherited inputs under the mutation lock without doing any catalog I/O there.
use super::*;
use crate::provider_option_sanitizer::{instance_catalog, sanitize_selection, selection_settings};
use rusqlite::OptionalExtension;

fn validate(
    shell: &ShellStore,
    settings: &Value,
    selection: &mut Value,
    explicit_options: bool,
    explicit_model: bool,
) -> Result<(), GatewayError> {
    let omitted = selection.get("options").is_none();
    sanitize_selection(
        shell.home_dir(),
        settings,
        selection,
        None,
        explicit_options,
        explicit_model,
    )
    .map_err(bad)?;
    // A suffixed model ID can contribute a reasoning option during admission.
    if omitted
        && selection["options"].as_array().is_some_and(Vec::is_empty)
        && let Some(fields) = selection.as_object_mut()
    {
        fields.remove("options");
    }
    Ok(())
}

fn check_one_off(instance: Option<&str>, main: Option<&str>) -> Result<(), GatewayError> {
    if main.is_none() || instance != main {
        return Err(bad(
            "oneOffModelSelection.instanceId must match the run provider instance. Use modelSelection to switch providers.",
        ));
    }
    Ok(())
}

pub(super) fn validate_launch(
    shell: &ShellStore,
    request: &Value,
    source: CommandSource,
) -> Result<(), GatewayError> {
    let settings = selection_settings(shell.home_dir());
    let reuse = request["reuseExistingThread"] == true;
    let guard = if reuse {
        Guard::thread(shell, &required_str(request, "threadId")?)?
    } else {
        Guard::Independent
    };
    if let Some(selection) = request.get("modelSelection") {
        let changed = source == CommandSource::Client && !guard.same_model(selection)?;
        validate(shell, &settings, &mut selection.clone(), true, changed)?;
    }
    let initial = &request["initialMessage"];
    if let Some(selection) = initial.get("modelSelection") {
        validate(shell, &settings, &mut selection.clone(), true, true)?;
    }
    if let Some(selection) = initial.pointer("/context/oneOffModelSelection") {
        validate(shell, &settings, &mut selection.clone(), true, true)?;
        // Reuse sends the initial message separately. New threads use the
        // decoded thread selection and ignore arbitrary nested provider fields.
        if reuse {
            let main = initial["modelSelection"]["instanceId"]
                .as_str()
                .or_else(|| request["modelSelection"]["instanceId"].as_str())
                .or_else(|| guard.instance());
            check_one_off(selection["instanceId"].as_str(), main)?;
        } else {
            let thread = build_new_thread_from_payload(request, "")?;
            check_one_off(
                selection["instanceId"].as_str(),
                thread["providerInstanceId"].as_str(),
            )?;
        }
    }
    Ok(())
}

#[derive(PartialEq)]
pub(super) struct Queued {
    run_id: String,
    base: Option<String>,
    one_off: Option<String>,
    instance: Option<String>,
}

#[derive(PartialEq)]
pub(super) enum Guard {
    Independent,
    Selection(Option<String>, Option<String>),
    Queued(Option<Queued>),
    Rollback(Option<(String, String)>),
}

impl Guard {
    fn instance(&self) -> Option<&str> {
        match self {
            Self::Selection(_, instance) => instance.as_deref(),
            Self::Queued(Some(queued)) => queued.instance.as_deref(),
            _ => None,
        }
    }

    fn read(shell: &ShellStore, cmd: &CommandEnvelope) -> Result<Self, GatewayError> {
        let fields = &cmd.command.fields;
        let tid = match cmd.command.command_type.as_str() {
            "message.dispatch" if fields.get("reservedWake") == Some(&Value::Bool(true)) => {
                return shell
                    .sqlite
                    .read(|db| {
                        let (raw, instance) = db.query_row(
                                "SELECT coalesce(json_extract(r.payload_json,'$.modelSelection'),
                                     json_extract(t.payload_json,'$.modelSelection')), r.provider_instance_id
                     FROM orchestration_v2_projection_runs r
                     JOIN orchestration_v2_projection_threads t ON t.thread_id=r.thread_id
                       AND t.provider_instance_id=r.provider_instance_id
                     WHERE r.thread_id=?1 AND json_extract(r.payload_json,
                        '$.delegatedCompletion.delivery.messageId')=?2
                       AND json_extract(r.payload_json,'$.delegatedCompletion.disposition')='open'",
                                (&cmd.thread_id, fields["messageId"].as_str()),
                                |row| Ok((row.get(0)?, row.get(1)?)),
                            ).optional()?.unwrap_or_default();
                        Ok(Self::Selection(raw, instance))
                    })
                    .map_err(|e| bad(e.to_string()));
            }
            "message.dispatch" | "thread.model-selection.set" | "provider.switch" => &cmd.thread_id,
            "thread.fork" => fields["sourceThreadId"]
                .as_str()
                .ok_or_else(|| bad("missing source thread"))?,
            "thread.merge_back" => &cmd.thread_id,
            "thread.metadata.update" if fields.contains_key("continuation") => &cmd.thread_id,
            "queued-run.edit"
            | "queued-run.start"
            | "queue.resume"
            | "prepared-run.release"
            | "prepared-run.retry"
            | "queued-message.promote-to-steer" => {
                let id = fields
                    .get("runId")
                    .or_else(|| fields.get("queuedRunId"))
                    .and_then(Value::as_str);
                return shell.sqlite.read(|db| Ok(Self::Queued(db.query_row(
                    "SELECT r.run_id, json_extract(r.payload_json,'$.modelSelection'),
                         coalesce(json_extract(m.payload_json,'$.context.oneOffModelSelection'),
                                  json_extract(r.payload_json,'$.oneOffModelSelection')),
                         coalesce(r.provider_instance_id,json_extract(r.payload_json,'$.providerInstanceId'),
                             json_extract(r.payload_json,'$.modelSelection.instanceId'))
                     FROM orchestration_v2_projection_runs r
                     LEFT JOIN orchestration_v2_projection_messages m ON m.thread_id=r.thread_id
                       AND m.message_id=json_extract(r.payload_json,'$.userMessageId')
                     WHERE r.thread_id=?1 AND (r.run_id=?2 OR (?2 IS NULL AND r.status='queued'))
                     ORDER BY json_type(m.payload_json,'$.delegatedCompletion') IS NULL,
                         coalesce(json_extract(r.payload_json,'$.queuePosition'),r.ordinal),r.ordinal LIMIT 1",
                    (&cmd.thread_id, id), |row| Ok(Queued {
                        run_id: row.get(0)?, base: row.get(1)?, one_off: row.get(2)?, instance: row.get(3)?,
                    })
                ).optional()?))).map_err(|e| bad(e.to_string()));
            }
            "checkpoint.rollback" => {
                return shell.sqlite.read(|db| Ok(Self::Rollback(db.query_row(
                    "SELECT pt.provider_instance_id, pt.driver
                     FROM orchestration_v2_projection_threads t
                     JOIN orchestration_v2_projection_provider_threads pt
                       ON pt.thread_id=t.thread_id AND pt.provider_thread_id=t.active_provider_thread_id
                     WHERE t.thread_id=?1 AND pt.provider_instance_id=t.provider_instance_id",
                    [&cmd.thread_id], |row| Ok((row.get(0)?, row.get(1)?))
                ).optional()?))).map_err(|e| bad(e.to_string()));
            }
            _ => return Ok(Self::Independent),
        };
        Self::thread(shell, tid)
    }

    fn same_model(&self, selection: &Value) -> Result<bool, GatewayError> {
        let Self::Selection(Some(raw), _) = self else {
            return Ok(false);
        };
        let saved: Value = serde_json::from_str(raw).map_err(|e| bad(e.to_string()))?;
        Ok(saved["instanceId"] == selection["instanceId"] && saved["model"] == selection["model"])
    }

    fn thread(shell: &ShellStore, tid: &str) -> Result<Self, GatewayError> {
        shell
            .sqlite
            .read(|db| {
                let (raw, instance) = db
                    .query_row(
                        "SELECT json_extract(payload_json,'$.modelSelection'),
                       coalesce(json_extract(payload_json,'$.modelSelection.instanceId'),
                           provider_instance_id,json_extract(payload_json,'$.providerInstanceId'))
                     FROM orchestration_v2_projection_threads WHERE thread_id=?1",
                        [tid],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?
                    .unwrap_or_default();
                Ok(Self::Selection(raw, instance))
            })
            .map_err(|e| bad(e.to_string()))
    }

    pub(super) fn verify(
        self,
        shell: &ShellStore,
        cmd: &CommandEnvelope,
    ) -> Result<(), GatewayError> {
        // Inherited dispatch can now carry normalized options, so compare the
        // original database selection even if a field was added in prepare().
        if self != Self::Independent && self != Self::read(shell, cmd)? {
            return Err(bad("provider selection changed during command preparation"));
        }
        Ok(())
    }
}

// Completion callbacks already hold the mutation lock. The original selection
// passed catalog validation on enqueue. Recheck the live executor's driver here
// in case the instance has been reconfigured while waiting.
pub(super) fn validate_followup(
    shell: &ShellStore,
    cmd: &CommandEnvelope,
) -> Result<(), GatewayError> {
    let check = |raw: &str| {
        let selection: Value = serde_json::from_str(raw).map_err(|e| bad(e.to_string()))?;
        model_selection(&selection)?;
        shell.check_delegation(&selection)?;
        Ok::<_, GatewayError>(selection)
    };
    match Guard::read(shell, cmd)? {
        Guard::Selection(Some(raw), _) => {
            check(&raw)?;
        }
        Guard::Queued(Some(queued)) => {
            if let Some(raw) = queued.base {
                check(&raw)?;
            }
            if let Some(raw) = queued.one_off {
                check_one_off(
                    check(&raw)?["instanceId"].as_str(),
                    queued.instance.as_deref(),
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn prepare(
    shell: &ShellStore,
    cmd: &mut CommandEnvelope,
    explicit_model: bool,
) -> Result<Guard, GatewayError> {
    let create = cmd.command.command_type == "thread.create";
    let guard = if !explicit_model
        && cmd.command.fields.contains_key("modelSelection")
        && matches!(
            cmd.command.command_type.as_str(),
            "thread.create" | "message.dispatch" | "thread.model-selection.set"
        ) {
        Guard::Independent
    } else {
        Guard::read(shell, cmd)?
    };
    let fields = &mut cmd.command.fields;
    if !create
        && guard == Guard::Independent
        && !fields.contains_key("modelSelection")
        && !fields
            .get("context")
            .is_some_and(|c| c.get("oneOffModelSelection").is_some())
    {
        return Ok(guard);
    }
    let settings = selection_settings(shell.home_dir());
    if let Guard::Queued(Some(queued)) = &guard {
        let replacing_context =
            cmd.command.command_type == "queued-run.edit" && fields.contains_key("context");
        for (raw, one_off) in [
            (queued.base.as_ref(), false),
            (queued.one_off.as_ref().filter(|_| !replacing_context), true),
        ] {
            let Some(raw) = raw else { continue };
            let original: Value = serde_json::from_str(raw).map_err(|e| bad(e.to_string()))?;
            let mut selection = original.clone();
            validate(shell, &settings, &mut selection, true, false)?;
            if one_off {
                check_one_off(selection["instanceId"].as_str(), queued.instance.as_deref())?;
            }
            // A refreshed catalog may normalize an old alias. Queue starts
            // reuse the persisted selection and must still reject stale options.
            if selection["options"] != original["options"] {
                return Err(bad("update the queued model selection before starting it"));
            }
        }
    }
    if let Guard::Rollback(target) = &guard {
        let (instance, driver) = target
            .as_ref()
            .ok_or_else(|| bad("missing active rollback provider"))?;
        let catalog = instance_catalog(shell.home_dir(), &settings, instance);
        let configured = shell
            .provider
            .get()
            .and_then(|p| p.validate_delegation(instance, &Value::Null).ok());
        if configured != Some(driver.as_str())
            || catalog["driver"] != *driver
            || catalog["supportsConversationRollback"] != true
        {
            return Err(bad(
                "active provider does not support conversation rollback",
            ));
        }
    }
    for (context, path) in [
        ("context", "/oneOffModelSelection"),
        ("initialMessage", "/context/oneOffModelSelection"),
    ] {
        if let Some(selection) = fields.get_mut(context).and_then(|v| v.pointer_mut(path)) {
            validate(shell, &settings, selection, true, true)?;
            let one_off = selection["instanceId"].as_str().map(str::to_owned);
            let main = if matches!(guard, Guard::Queued(_)) {
                // Edits cannot replace the queued run's provider.
                guard.instance()
            } else {
                fields
                    .get("modelSelection")
                    .and_then(|model| model["instanceId"].as_str())
                    .or_else(|| fields.get("providerInstanceId").and_then(Value::as_str))
                    .or_else(|| guard.instance())
                    // The thread decoder normally injects the Codex default.
                    .or_else(|| create.then_some("codex"))
            };
            check_one_off(one_off.as_deref(), main)?;
        }
    }
    if let Some(selection) = fields.get_mut("modelSelection") {
        // Clients resend the current choice on ordinary sends and option edits.
        // Only exact matches on both the saved instance and model may outlive
        // their catalog row. Guard::verify rechecks that choice before commit.
        let changed = explicit_model && !guard.same_model(selection)?;
        validate(shell, &settings, selection, true, changed)?;
    } else if let Guard::Selection(Some(raw), _) = &guard {
        let mut selection: Value = serde_json::from_str(raw).map_err(|e| bad(e.to_string()))?;
        let dispatch = cmd.command.command_type == "message.dispatch";
        let original = selection.clone();
        validate(shell, &settings, &mut selection, !dispatch, false)?;
        if dispatch && selection != original {
            fields.insert("modelSelection".into(), selection);
        } else if !dispatch && selection["options"] != original["options"] {
            return Err(bad(
                "update the thread model selection before transferring it",
            ));
        }
    }
    branch::check_provider(&settings, cmd)?;
    Ok(guard)
}
