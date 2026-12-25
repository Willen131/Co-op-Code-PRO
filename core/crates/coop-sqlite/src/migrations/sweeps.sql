WITH
legacy_settlements AS (
  SELECT
    stream_id AS thread_id,
    occurred_at,
    unixepoch(occurred_at, 'subsec') AS occurred_seconds
  FROM orchestration_events
  WHERE aggregate_kind = 'thread'
    AND event_type = 'thread.settled'
    AND actor_kind = 'client'
    AND application_event_version = 1
    AND json_type(payload_json, '$.settledAt') = 'text'
    AND json_extract(payload_json, '$.settledAt') = occurred_at
    AND json_extract(metadata_json, '$.origin.appVersion') IN ('0.0.35', '0.0.36', '0.0.37', '0.0.38')
    AND julianday(occurred_at) < julianday('2026-09-05T00:00:00.000Z')
),
ordered AS (
  SELECT
    thread_id,
    occurred_at,
    occurred_seconds,
    occurred_seconds - LAG(occurred_seconds) OVER (ORDER BY occurred_seconds, thread_id)
      AS gap_seconds
  FROM legacy_settlements
),
clustered AS (
  SELECT
    thread_id,
    occurred_at,
    occurred_seconds,
    SUM(CASE WHEN gap_seconds IS NULL OR gap_seconds > 30 THEN 1 ELSE 0 END)
      OVER (ORDER BY occurred_seconds, thread_id) AS cluster_id
  FROM ordered
),
burst_clusters AS (
  SELECT
    cluster_id,
    COUNT(DISTINCT thread_id) AS distinct_thread_count,
    MAX(occurred_seconds) - MIN(occurred_seconds) AS span_seconds
  FROM clustered
  GROUP BY cluster_id
),
automatic_settlements AS (
  SELECT clustered.thread_id, clustered.occurred_at
  FROM clustered
  JOIN burst_clusters ON burst_clusters.cluster_id = clustered.cluster_id
  WHERE burst_clusters.distinct_thread_count >= 10
    AND burst_clusters.span_seconds <= 120
)
SELECT DISTINCT thread_id, occurred_at FROM automatic_settlements
ORDER BY thread_id, occurred_at;
