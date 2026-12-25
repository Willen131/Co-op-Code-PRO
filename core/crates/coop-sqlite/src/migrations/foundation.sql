UPDATE orchestration_v2_events
SET
  driver = COALESCE(json_extract(payload_json, '$.driver'), provider),
  provider_instance_id = COALESCE(
    json_extract(payload_json, '$.providerInstanceId'),
    provider
  );
UPDATE orchestration_v2_projection_threads
SET provider_instance_id = COALESCE(
  json_extract(payload_json, '$.providerInstanceId'),
  default_provider
);
UPDATE orchestration_v2_projection_runs
SET provider_instance_id = COALESCE(
  json_extract(payload_json, '$.providerInstanceId'),
  provider
);
UPDATE orchestration_v2_projection_run_attempts
SET provider_instance_id = COALESCE(
  json_extract(payload_json, '$.providerInstanceId'),
  provider
);
UPDATE orchestration_v2_projection_provider_sessions
SET
  driver = COALESCE(json_extract(payload_json, '$.driver'), provider),
  provider_instance_id = COALESCE(
    json_extract(payload_json, '$.providerInstanceId'),
    provider
  );
UPDATE orchestration_v2_projection_provider_threads
SET
  driver = COALESCE(json_extract(payload_json, '$.driver'), provider),
  provider_instance_id = COALESCE(
    json_extract(payload_json, '$.providerInstanceId'),
    provider
  );
UPDATE orchestration_v2_projection_subagents
SET
  driver = json_extract(payload_json, '$.driver'),
  provider_instance_id = COALESCE(
    json_extract(payload_json, '$.providerInstanceId'),
    provider
  );
UPDATE orchestration_v2_projection_context_transfers
SET
  source_provider_instance_id = COALESCE(
    json_extract(payload_json, '$.sourceProviderInstanceId'),
    source_provider
  ),
  target_provider_instance_id = COALESCE(
    json_extract(payload_json, '$.targetProviderInstanceId'),
    target_provider
  );
INSERT OR IGNORE INTO orchestration_v2_turn_item_positions (
  thread_id,
  turn_item_id,
  ordinal
)
SELECT
  item.thread_id,
  item.turn_item_id,
  COALESCE(run.ordinal, 0) * 1000000 + ROW_NUMBER() OVER (
    PARTITION BY item.thread_id, COALESCE(run.ordinal, 0)
    ORDER BY item.ordinal, item.turn_item_id
  )
FROM orchestration_v2_projection_turn_items AS item
LEFT JOIN orchestration_v2_projection_runs AS run
  ON run.thread_id = item.thread_id
  AND run.run_id = item.run_id;
INSERT OR IGNORE INTO orchestration_v2_projection_metadata (
  projection_name,
  schema_version,
  last_sequence,
  updated_at
)
VALUES (
  'thread-projections',
  1,
  COALESCE((SELECT MAX(sequence) FROM orchestration_v2_events), 0),
  strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
);
INSERT OR IGNORE INTO orchestration_v2_projection_provider_session_bindings (
  provider_session_id,
  thread_id
)
SELECT provider_session_id, thread_id
FROM orchestration_v2_projection_provider_sessions
WHERE thread_id IS NOT NULL;
