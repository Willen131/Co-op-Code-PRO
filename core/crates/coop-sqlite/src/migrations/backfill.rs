pub(super) const STEPS: &[(i64, &str)] = &[
    (
        56,
        r#"DROP INDEX IF EXISTS idx_projection_threads_project_id;"#,
    ),
    (
        56,
        r#"DROP INDEX IF EXISTS idx_projection_thread_messages_thread_created;"#,
    ),
    (
        56,
        r#"DROP INDEX IF EXISTS idx_projection_thread_activities_thread_sequence;"#,
    ),
    (
        56,
        r#"DROP INDEX IF EXISTS idx_projection_turns_thread_requested;"#,
    ),
    (63, r#"DROP TABLE IF EXISTS projection_thread_activities;"#),
    (63, r#"DROP TABLE IF EXISTS projection_turns;"#),
    (
        63,
        r#"DROP TABLE IF EXISTS projection_thread_proposed_plans;"#,
    ),
    (63, r#"DROP TABLE IF EXISTS projection_pending_approvals;"#),
    (63, r#"DROP TABLE IF EXISTS projection_state;"#),
    (63, r#"DROP TABLE IF EXISTS checkpoint_diff_blobs;"#),
    (
        75,
        r#"UPDATE orchestration_v2_projection_subagents
SET completion_delivery_state = json_extract(payload_json, '$.completionDelivery.state')
WHERE json_type(payload_json, '$.completionDelivery') IS NOT NULL;"#,
    ),
    (
        77,
        r#"UPDATE orchestration_v2_projection_threads
SET payload_json = json_set(payload_json, '$.settledOverride',
  IIF(json_type(payload_json, '$.settledOverride') = 'true', 'settled', NULL))
WHERE json_valid(payload_json)
  AND json_type(payload_json, '$.settledOverride') IN ('true', 'false');"#,
    ),
    (
        78,
        r#"DROP INDEX IF EXISTS idx_orch_events_correlation_id;"#,
    ),
    (
        80,
        r#"UPDATE scheduled_tasks SET thread_mode = 'continue' WHERE thread_id IS NOT NULL;"#,
    ),
    (
        83,
        r#"DROP INDEX IF EXISTS orchestration_v2_projection_context_transfers_source_thread_idx;"#,
    ),
    (
        92,
        r#"DROP INDEX IF EXISTS orchestration_v2_projection_turn_items_queued_input_idx;"#,
    ),
    (
        95,
        r#"UPDATE orchestration_v2_projection_turn_items
SET inline_work_output = 1
WHERE type = 'dynamic_tool' AND (
  payload_json LIKE '%htmlRender%' OR payload_json LIKE '%coopMcpApp%'
  OR payload_json LIKE '%"viewedImagePath"%'
  OR payload_json LIKE '%"toolName":"%delegate_task"%'
  OR payload_json LIKE '%"toolName":"%send_to_user"%'
  OR payload_json LIKE '%sentMessage%');"#,
    ),
    (
        96,
        r#"UPDATE orchestration_v2_projection_threads
SET payload_json = json_set(payload_json, '$.titleRegeneration', json('null'))
WHERE json_valid(payload_json)
  AND json_type(payload_json, '$.titleRegeneration') = 'object'
  AND NOT EXISTS (
    SELECT 1 FROM orchestration_v2_effect_outbox AS job
    WHERE job.effect_type = 'thread-title.generate'
      AND job.thread_id = orchestration_v2_projection_threads.thread_id
      AND job.command_id =
        json_extract(orchestration_v2_projection_threads.payload_json, '$.titleRegeneration.requestId')
      AND job.status IN ('pending', 'running')
  );"#,
    ),
    (
        103,
        r#"INSERT OR IGNORE INTO orchestration_v2_deleted_thread_ids(thread_id)
    SELECT aggregate_id FROM orchestration_command_receipts AS receipt
    WHERE aggregate_kind = 'thread' AND command_type = 'thread.delete' AND status = 'accepted'
      AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id = receipt.aggregate_id
      );"#,
    ),
    (
        106,
        r#"UPDATE scheduled_tasks SET silent_on_pass = 0 WHERE preset_id IS NULL;"#,
    ),
];
