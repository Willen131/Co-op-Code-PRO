-- Settled turns only. The client adds live usage for active provider turns.
WITH RECURSIVE
is_subagent(flag, root_id) AS (
  SELECT
    CASE WHEN
      EXISTS (
        SELECT 1 FROM orchestration_v2_projection_threads AS self_t
        WHERE self_t.thread_id = ?1 AND json_valid(self_t.payload_json)
          AND json_extract(self_t.payload_json, '$.lineage.relationshipToParent') = 'subagent'
      )
      OR EXISTS (
        SELECT 1 FROM orchestration_v2_projection_subagents AS self_s
        WHERE self_s.child_thread_id = ?1
      )
    THEN 1 ELSE 0 END,
    COALESCE(
      (SELECT CASE WHEN json_valid(rt.payload_json)
        THEN COALESCE(json_extract(rt.payload_json, '$.lineage.rootThreadId'), ?1)
        ELSE ?1 END
       FROM orchestration_v2_projection_threads AS rt WHERE rt.thread_id = ?1),
      ?1
    )
),
lineage_edges(parent_id, child_id) AS MATERIALIZED (
  SELECT json_extract(t.payload_json, '$.lineage.parentThreadId'), t.thread_id
  FROM orchestration_v2_projection_threads AS t, is_subagent
  WHERE is_subagent.flag = 0
    AND (CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.lineage.rootThreadId') END) = is_subagent.root_id
    AND t.deleted_at IS NULL
    AND json_extract(t.payload_json, '$.lineage.relationshipToParent') = 'subagent'
    AND json_extract(t.payload_json, '$.lineage.parentThreadId') IS NOT NULL
),
descendants(child_id) AS (
  SELECT le.child_id FROM lineage_edges AS le
  WHERE le.parent_id = ?1 AND le.child_id != ?1
  UNION
  SELECT s.child_thread_id FROM orchestration_v2_projection_subagents AS s, is_subagent
  WHERE is_subagent.flag = 0 AND s.thread_id = ?1
    AND s.child_thread_id IS NOT NULL AND s.child_thread_id != ?1
    AND NOT EXISTS (
      SELECT 1 FROM orchestration_v2_projection_threads AS dt
      WHERE dt.thread_id = s.child_thread_id AND dt.deleted_at IS NOT NULL
    )
  UNION
  SELECT le.child_id FROM descendants AS d
  JOIN lineage_edges AS le ON le.parent_id = d.child_id
  WHERE le.child_id != ?1
  UNION
  SELECT s.child_thread_id FROM descendants AS d
  JOIN orchestration_v2_projection_subagents AS s ON s.thread_id = d.child_id
  WHERE s.child_thread_id IS NOT NULL AND s.child_thread_id != ?1
    AND NOT EXISTS (
      SELECT 1 FROM orchestration_v2_projection_threads AS dt
      WHERE dt.thread_id = s.child_thread_id AND dt.deleted_at IS NOT NULL
    )
),
completed_compactions AS (
  SELECT ti.turn_item_id, ti.ordinal, ti.updated_at
  FROM orchestration_v2_projection_turn_items AS ti
  WHERE ti.thread_id = ?1
    AND ti.type = 'compaction'
    AND ti.status = 'completed'
    AND (
      ti.run_id IS NULL
      OR NOT EXISTS (
        SELECT 1
        FROM orchestration_v2_projection_runs AS r
        WHERE r.run_id = ti.run_id
          AND r.status = 'rolled_back'
      )
    )
),
settled_turns_base AS (
  SELECT
    pt.provider_turn_id,
    pt.payload_json,
    json_valid(pt.payload_json) AS is_valid,
    CASE WHEN json_valid(pt.payload_json)
      THEN json_extract(pt.payload_json, '$.turnTokenUsage.outputTokens') IS NOT NULL
      ELSE 0 END AS has_turn_out,
    CASE WHEN json_valid(pt.payload_json)
      AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_subagents AS s_own
        WHERE s_own.thread_id = ?1 AND s_own.parent_node_id = pt.node_id
          AND s_own.origin = 'app_owned' AND s_own.child_thread_id IS NOT NULL
      ) THEN 1 ELSE 0 END AS count_other_usage
  FROM orchestration_v2_projection_provider_turns AS pt
  WHERE pt.thread_id = ?1
    AND pt.status NOT IN ('idle', 'pending', 'starting', 'running', 'waiting')
),
settled_turns AS (
  SELECT
    CASE WHEN b.is_valid THEN MAX(0, CAST(COALESCE(
      CASE WHEN b.has_turn_out
        THEN json_extract(b.payload_json, '$.turnTokenUsage.inputTokens')
        ELSE json_extract(b.payload_json, '$.tokenUsage.inputTokens') END, 0) AS INTEGER)) ELSE 0 END AS in_tok,
    CASE WHEN b.is_valid THEN MAX(0, CAST(COALESCE(
      CASE WHEN b.has_turn_out
        THEN json_extract(b.payload_json, '$.turnTokenUsage.cachedInputTokens')
        ELSE json_extract(b.payload_json, '$.tokenUsage.cachedInputTokens') END, 0) AS INTEGER)) ELSE 0 END AS cached_tok,
    CASE WHEN b.is_valid THEN MAX(0, CAST(COALESCE(
      CASE WHEN b.has_turn_out
        THEN json_extract(b.payload_json, '$.turnTokenUsage.outputTokens')
        ELSE json_extract(b.payload_json, '$.tokenUsage.outputTokens') END, 0) AS INTEGER)) ELSE 0 END AS out_tok,
    CASE WHEN b.is_valid THEN MAX(0, CAST(COALESCE(
      CASE WHEN b.has_turn_out
        THEN json_extract(b.payload_json, '$.turnTokenUsage.outputDurationMs')
        ELSE json_extract(b.payload_json, '$.tokenUsage.outputDurationMs') END, 0) AS INTEGER)) ELSE 0 END AS explicit_dur,
    CASE WHEN b.is_valid
      AND json_extract(b.payload_json, '$.startedAt') IS NOT NULL
      AND json_extract(b.payload_json, '$.completedAt') IS NOT NULL
      AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_turn_items AS ti_tool
        WHERE ti_tool.thread_id = ?1 AND ti_tool.provider_turn_id = b.provider_turn_id
          AND ti_tool.type IN (
            'command_execution','file_change','file_search','web_search',
            'dynamic_tool','subagent','approval_request','user_input_request',
            'secret_request','link_request','compaction','handoff'
          )
      )
      THEN MAX(0, COALESCE(CAST(ROUND(
        (unixepoch(json_extract(b.payload_json, '$.completedAt'), 'subsec')
          - unixepoch(json_extract(b.payload_json, '$.startedAt'), 'subsec')) * 1000
      ) AS INTEGER), 0))
      ELSE 0 END AS fallback_dur,
    CASE WHEN b.count_other_usage = 1
      THEN MAX(0, CAST(COALESCE(json_extract(b.payload_json, '$.turnTokenUsage.otherUsage.inputTokens'), 0) AS INTEGER))
      ELSE 0 END AS other_in_tok,
    CASE WHEN b.count_other_usage = 1
      THEN MAX(0, CAST(COALESCE(json_extract(b.payload_json, '$.turnTokenUsage.otherUsage.outputTokens'), 0) AS INTEGER))
      ELSE 0 END AS other_out_tok
  FROM settled_turns_base AS b
),
scored_turns AS (
  SELECT in_tok, cached_tok, out_tok,
    CASE WHEN out_tok > 0 AND explicit_dur = 0 THEN fallback_dur ELSE explicit_dur END AS eff_dur,
    other_in_tok, other_out_tok
  FROM settled_turns
),
descendant_usage AS (
  SELECT
    COALESCE(SUM(CASE WHEN json_valid(dpt.payload_json) THEN MAX(0, CAST(COALESCE(
      json_extract(dpt.payload_json, '$.turnTokenUsage.inputTokens'),
      json_extract(dpt.payload_json, '$.tokenUsage.inputTokens'), 0) AS INTEGER)) ELSE 0 END), 0) AS input_tokens,
    COALESCE(SUM(CASE WHEN json_valid(dpt.payload_json) THEN MAX(0, CAST(COALESCE(
      json_extract(dpt.payload_json, '$.turnTokenUsage.cachedInputTokens'),
      json_extract(dpt.payload_json, '$.tokenUsage.cachedInputTokens'), 0) AS INTEGER)) ELSE 0 END), 0) AS cached_input_tokens,
    COALESCE(SUM(CASE WHEN json_valid(dpt.payload_json) THEN MAX(0, CAST(COALESCE(
      json_extract(dpt.payload_json, '$.turnTokenUsage.outputTokens'),
      json_extract(dpt.payload_json, '$.tokenUsage.outputTokens'), 0) AS INTEGER)) ELSE 0 END), 0) AS output_tokens
  FROM descendants AS d
  CROSS JOIN orchestration_v2_projection_provider_turns AS dpt ON d.child_id = dpt.thread_id
  WHERE dpt.status NOT IN ('idle', 'pending', 'starting', 'running', 'waiting')
)
SELECT
  COALESCE(COUNT(*), 0) AS turn_count,
  COALESCE((
    SELECT COUNT(*)
    FROM orchestration_v2_projection_turn_items AS ti
    WHERE ti.thread_id = ?1
      AND ti.type != 'user_message'
      AND (
        (ti.provider_turn_id IS NULL AND ti.status NOT IN ('idle', 'pending', 'starting', 'running', 'waiting'))
        OR EXISTS (
          SELECT 1
          FROM orchestration_v2_projection_provider_turns AS pt2
          WHERE pt2.provider_turn_id = ti.provider_turn_id
            AND pt2.thread_id = ?1
            AND pt2.status NOT IN ('idle', 'pending', 'starting', 'running', 'waiting')
        )
      )
  ), 0) AS step_count,
  COALESCE(SUM(st.in_tok), 0) AS total_input_tokens,
  COALESCE(SUM(st.cached_tok), 0) AS total_cached_input_tokens,
  COALESCE(SUM(st.out_tok), 0) AS total_output_tokens,
  COALESCE(SUM(CASE WHEN st.out_tok > 0 THEN st.eff_dur ELSE 0 END), 0) AS total_output_duration_ms,
  COALESCE(SUM(CASE WHEN st.out_tok > 0 AND st.eff_dur > 0 THEN st.out_tok ELSE 0 END), 0) AS timed_output_tokens,
  (SELECT COUNT(*) FROM completed_compactions) AS compaction_count,
  (
    SELECT json_patch(
      json_object(
        'itemId', ti.turn_item_id,
        'runId', ti.run_id,
        'providerTurnId', ti.provider_turn_id,
        'completedAt', json_extract(ti.payload_json, '$.completedAt')
      ),
      json_object(
        'trigger', json_extract(ti.payload_json, '$.trigger'),
        'beforeTokenCount', json_extract(ti.payload_json, '$.beforeTokenCount'),
        'afterTokenCount', json_extract(ti.payload_json, '$.afterTokenCount')
      )
    )
    FROM orchestration_v2_projection_turn_items AS ti
    WHERE ti.turn_item_id = (
      SELECT turn_item_id FROM completed_compactions
      ORDER BY ordinal DESC, updated_at DESC LIMIT 1
    )
  ) AS latest_compaction,
  CASE WHEN (SELECT flag FROM is_subagent) = 1
    THEN 0
    ELSE MAX(0, COALESCE((SELECT input_tokens FROM descendant_usage), 0) + COALESCE(SUM(st.other_in_tok), 0))
  END AS subagent_input_tokens,
  CASE WHEN (SELECT flag FROM is_subagent) = 1
    THEN 0
    ELSE MAX(0, COALESCE((SELECT cached_input_tokens FROM descendant_usage), 0))
  END AS subagent_cached_input_tokens,
  CASE WHEN (SELECT flag FROM is_subagent) = 1
    THEN 0
    ELSE MAX(0, COALESCE((SELECT output_tokens FROM descendant_usage), 0) + COALESCE(SUM(st.other_out_tok), 0))
  END AS subagent_output_tokens,
  CASE WHEN (SELECT flag FROM is_subagent) = 1
    THEN 0
    ELSE MAX(0, COALESCE((SELECT COUNT(*) FROM descendants), 0))
  END AS subagent_count
FROM scored_turns AS st
