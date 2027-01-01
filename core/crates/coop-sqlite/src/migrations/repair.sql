UPDATE projection_threads
SET settled_at = COALESCE(?3, created_at)
WHERE thread_id = ?1 AND settled_override = 'settled'
  AND settled_at = ?2;
UPDATE orchestration_v2_projection_threads
SET payload_json = json_set(payload_json, '$.settledAt',
  COALESCE(?3, json_extract(payload_json, '$.createdAt')))
WHERE thread_id = ?1
  AND json_extract(payload_json, '$.settledOverride') = 'settled'
  AND json_extract(payload_json, '$.settledAt') = ?2;
UPDATE orchestration_events
SET payload_json = json_set(payload_json, '$.settledAt',
  COALESCE(?3, json_extract(payload_json, '$.createdAt'),
    json_extract(payload_json, '$.settledAt')))
WHERE aggregate_kind = 'thread' AND stream_id = ?1
  AND application_event_version = 2
  AND json_extract(payload_json, '$.settledOverride') = 'settled'
  AND json_extract(payload_json, '$.settledAt') = ?2;
