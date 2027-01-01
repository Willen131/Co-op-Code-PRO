use super::*;
use crate::agent_presets::{ResolvedPreset, enforce_read_only, resolve_preset};

pub(crate) fn requested_preset(
    settings: &Value,
    requested: &Value,
    saved: &Value,
) -> Result<Option<ResolvedPreset>, String> {
    if requested.is_null() {
        return Ok(None);
    }
    let id = requested.as_str().ok_or("Invalid scheduled task preset.")?;
    let preset = resolve_preset(settings, id)?;
    // Saved IDs are identities. A recycled name must never select a new preset.
    if requested == saved && preset.id != id {
        return Err("The saved preset no longer exists. Select a preset again.".into());
    }
    Ok(Some(preset))
}

pub(super) fn apply(
    task: &mut Value,
    settings: &Value,
    saved: &Value,
) -> Result<Option<ResolvedPreset>, String> {
    let requested = task.get("presetId").unwrap_or(saved);
    let Some(preset) = requested_preset(settings, requested, saved)? else {
        return Ok(None);
    };
    let model = preset
        .model_selection
        .as_ref()
        .unwrap_or(&task["modelSelection"]);
    let instance = model
        .get("instanceId")
        .unwrap_or(&model["provider"])
        .as_str()
        .ok_or("Missing scheduled preset provider instance.")?;
    let project = task["projectId"]
        .as_str()
        .ok_or("Missing scheduled task project.")?;
    let driver = crate::workspace_roots::resolve_driver_kind(settings, instance);
    if !crate::external_mcp::provider_selection::instance_allowed_for_project(
        instance, &driver, settings, project,
    ) {
        return Err("Preset provider instance unavailable for this project.".into());
    }
    task["presetId"] = json!(preset.id);
    if preset.read_only {
        enforce_read_only(task, Some(&preset.id))?;
        if let Some(strategy) = task.get("workspaceStrategy")
            && strategy["type"] != "root"
        {
            return Err("A read-only scheduled task cannot use a worktree.".into());
        }
        task["workspaceStrategy"] = json!({"type":"root"});
    }
    if task.get("modelSelection").is_none()
        && let Some(model) = &preset.model_selection
    {
        task["modelSelection"] = model.clone();
    }
    Ok(Some(preset))
}

pub(super) fn attach(request: &mut Value, task: &Value, preset: Option<&ResolvedPreset>) {
    if let Some(preset) = preset {
        preset.attach(request);
    }
    request["presetRuntimeModeCeiling"] = task["runtimeMode"].clone();
    request["presetInteractionModeCeiling"] = task["interactionMode"].clone();
}

pub(super) fn check_binding(
    db: &Connection,
    thread: &str,
    project: &str,
    preset: Option<&ResolvedPreset>,
    modes: Option<(&Value, &Value)>,
) -> Db<()> {
    let read_only = preset.is_some_and(|p| p.read_only);
    let (runtime, interaction, tagged, direct) = db.query_row(
        "SELECT runtime_mode, interaction_mode,
           EXISTS(SELECT 1 FROM json_each(t.payload_json, '$.tags')
             WHERE value IN ('coop:read-only','read-only')),
           (json_extract(t.payload_json, '$.modelSelection.instanceId') IS 'antigravity'
             AND json_extract(t.payload_json, '$.modelSelection.model') IS 'gemini-direct')
             OR EXISTS(SELECT 1 FROM orchestration_v2_projection_runs
               WHERE thread_id=?1 AND run_id GLOB 'direct-run:*'
                 AND status IN ('pending','preparing','starting','running','waiting'))
         FROM orchestration_v2_projection_threads AS t
         WHERE t.thread_id=?1 AND t.project_id=?2 AND t.deleted_at IS NULL AND t.archived_at IS NULL",
        params![thread, project],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?,
                  row.get::<_, bool>(2)?, row.get::<_, bool>(3)?)),
    ).optional()?.ok_or_else(|| invalid("Invalid scheduled task destination thread."))?;
    if direct {
        return Err(invalid(
            "Scheduled tasks cannot target an external direct runner.",
        ));
    }
    if read_only && (!tagged || runtime != "approval-required" || interaction != "plan") {
        return Err(invalid(
            "A read-only preset requires a read-only destination thread.",
        ));
    }
    if tagged && !read_only {
        return Err(invalid(
            "Unbind the read-only thread before removing its read-only preset.",
        ));
    }
    if let Some((expected_runtime, expected_interaction)) = modes
        && (expected_runtime != runtime.as_str() || expected_interaction != interaction.as_str())
    {
        return Err(invalid("The destination thread permission mode changed."));
    }
    Ok(())
}
