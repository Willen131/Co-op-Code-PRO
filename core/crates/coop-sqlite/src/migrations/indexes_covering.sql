-- Additive covering and partial indexes for hot outbox, event, scheduler, and peer queries.

-- 1. Outbox active claim / has_claimable_now covering index (omits payload_json; rowid appended).
CREATE INDEX IF NOT EXISTS idx_outbox_active_cover
  ON orchestration_v2_effect_outbox(
    status, thread_id, effect_type, available_at, created_at, completed_at, attempt_count, lease_owner, lease_expires_at, effect_id
  )
  WHERE status IN ('pending', 'running');

-- 2. Outbox settled pruning covering index (avoids reading payload_json for non-continuation rows).
CREATE INDEX IF NOT EXISTS idx_outbox_settled_prune_cover
  ON orchestration_v2_effect_outbox(status, completed_at, created_at, effect_id, effect_type)
  WHERE status IN ('succeeded', 'cancelled');

-- 3. Outbox cancellation covering index (contiguous range on thread_id + effect_type, active only).
CREATE INDEX IF NOT EXISTS idx_outbox_thread_type_active_cover
  ON orchestration_v2_effect_outbox(thread_id, effect_type, status, effect_id)
  WHERE status IN ('pending', 'running');

-- 4. Event-receipt v2 command backfill covering index.
CREATE INDEX IF NOT EXISTS idx_orch_events_v2_command_seq
  ON orchestration_events(command_id, sequence)
  WHERE application_event_version = 2 AND command_id IS NOT NULL;

-- 5. Scheduled tasks startup crash recovery and local-event dispatch partial indexes.
CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_running
  ON scheduled_tasks(last_run_status)
  WHERE last_run_status = 'running';

CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_local_event
  ON scheduled_tasks(local_event_kind, task_id)
  WHERE enabled = 1 AND local_event_kind IS NOT NULL;

-- 6. Peer environment links active fenced lookup covering index.
CREATE INDEX IF NOT EXISTS idx_peer_links_fenced_exp
  ON peer_environment_links(fenced, expires_at, environment_id)
  WHERE fenced = 1;

-- 7. Legacy v1 settlement sweep covering index.
CREATE INDEX IF NOT EXISTS idx_orch_events_v1_settlement_sweep
  ON orchestration_events(aggregate_kind, event_type, actor_kind, occurred_at, stream_id)
  WHERE application_event_version = 1;

-- 8. Shell enrichment: latest messages per thread and streaming messages partial index.
CREATE INDEX IF NOT EXISTS idx_v2_messages_shell_latest
  ON orchestration_v2_projection_messages(thread_id, updated_at DESC, created_at DESC, message_id DESC, role);

CREATE INDEX IF NOT EXISTS idx_v2_messages_streaming
  ON orchestration_v2_projection_messages(thread_id, created_at, message_id)
  WHERE streaming = 1;

-- 9. Archived thread shell ordering partial index.
CREATE INDEX IF NOT EXISTS idx_v2_threads_archived_updated
  ON orchestration_v2_projection_threads(updated_at DESC, thread_id)
  WHERE deleted_at IS NULL AND archived_at IS NOT NULL;

-- 10. Pending runtime requests ordered by recency per thread.
CREATE INDEX IF NOT EXISTS idx_v2_runtime_req_pending_order
  ON orchestration_v2_projection_runtime_requests(thread_id, created_at DESC, runtime_request_id DESC, kind)
  WHERE status = 'pending';

-- 11. Active proposed plans per thread.
CREATE INDEX IF NOT EXISTS idx_v2_plans_active_proposed
  ON orchestration_v2_projection_plans(thread_id)
  WHERE kind = 'proposed_plan' AND status = 'active';

-- 12. Root provider threads ordering per thread.
CREATE INDEX IF NOT EXISTS idx_v2_provider_threads_root_order
  ON orchestration_v2_projection_provider_threads(thread_id, COALESCE(first_run_ordinal, 0), provider_thread_id)
  WHERE owner_node_id IS NULL;

-- 13. Provider sessions ordered by updated_at per thread.
CREATE INDEX IF NOT EXISTS idx_v2_provider_sessions_thread_updated
  ON orchestration_v2_projection_provider_sessions(thread_id, updated_at DESC, provider_session_id DESC);

-- 14. Thread telemetry & bounded thread snapshot composite covering indexes.
CREATE INDEX IF NOT EXISTS idx_v2_turn_items_thread_pturn_type
  ON orchestration_v2_projection_turn_items(thread_id, provider_turn_id, type);

CREATE INDEX IF NOT EXISTS idx_v2_subagents_thread_parent_origin_child
  ON orchestration_v2_projection_subagents(thread_id, parent_node_id, origin, child_thread_id);

CREATE INDEX IF NOT EXISTS idx_v2_provider_turns_thread_pt_ordinal
  ON orchestration_v2_projection_provider_turns(thread_id, provider_thread_id, ordinal, provider_turn_id);

CREATE INDEX IF NOT EXISTS idx_v2_checkpoints_thread_scope_ordinal
  ON orchestration_v2_projection_checkpoints(thread_id, scope_id, ordinal_within_scope, checkpoint_id);

-- 15. Crash recovery active-state partial covering indexes (zero-SCAN boot & sweep).
CREATE INDEX IF NOT EXISTS idx_v2_recovery_runs
  ON orchestration_v2_projection_runs(status, thread_id, run_id)
  WHERE status IN ('pending', 'preparing', 'starting', 'running', 'waiting', 'compacting', 'releasing', 'interrupting');

CREATE INDEX IF NOT EXISTS idx_v2_recovery_run_attempts
  ON orchestration_v2_projection_run_attempts(status, thread_id, run_id)
  WHERE status IN ('pending', 'preparing', 'starting', 'running', 'waiting', 'compacting', 'releasing', 'interrupting');

CREATE INDEX IF NOT EXISTS idx_v2_recovery_turn_items_compaction
  ON orchestration_v2_projection_turn_items(type, status, thread_id, run_id)
  WHERE type = 'compaction' AND status IN ('pending', 'preparing', 'starting', 'running', 'waiting', 'compacting', 'releasing', 'interrupting') AND run_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_v2_recovery_subagents_native
  ON orchestration_v2_projection_subagents(origin, status, thread_id, run_id)
  WHERE origin = 'provider_native' AND status IN ('pending', 'preparing', 'starting', 'running', 'waiting', 'compacting', 'releasing', 'interrupting') AND run_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_v2_recovery_outbox_transient
  ON orchestration_v2_effect_outbox(status, effect_type, thread_id, effect_id)
  WHERE status IN ('pending', 'running') AND effect_type IN (
    'provider-session.apply-model-selection', 'provider-session.apply-runtime-policy',
    'provider-session.apply-thread-title', 'provider-turn.start', 'provider-turn.interrupt',
    'provider-turn.steer', 'provider-turn.restart', 'provider-runtime.continue',
    'runtime-request.respond', 'provider-thread.rollback'
  );

CREATE INDEX IF NOT EXISTS idx_v2_recovery_provider_threads
  ON orchestration_v2_projection_provider_threads(status, thread_id, provider_thread_id)
  WHERE status IN ('active', 'starting', 'running', 'compacting', 'releasing');

CREATE INDEX IF NOT EXISTS idx_v2_active_child_writers
  ON orchestration_v2_projection_subagents(origin, status, child_thread_id)
  WHERE origin = 'app_owned' AND status IN ('pending','starting','running','waiting');

CREATE INDEX IF NOT EXISTS idx_v2_recovery_provider_sessions
  ON orchestration_v2_projection_provider_sessions(status, thread_id, provider_session_id)
  WHERE status IN ('starting', 'running', 'waiting', 'compacting', 'releasing');

-- Match the wake predicate literally in both the shell and enrichment queries.
CREATE INDEX IF NOT EXISTS idx_v2_runs_pending_wake
  ON orchestration_v2_projection_runs(thread_id)
  WHERE CASE WHEN json_valid(payload_json) THEN
    json_extract(payload_json,'$.delegatedCompletion.disposition') IS 'open'
    AND json_extract(payload_json,'$.delegatedCompletion.delivery') IS NOT NULL
  ELSE 0 END;
