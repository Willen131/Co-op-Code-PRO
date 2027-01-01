-- Skill usage includes the entire subtree even
-- when viewing a child, whose token panel only shows that child's own turns.
WITH RECURSIVE
scope AS MATERIALIZED (
  SELECT COALESCE(CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.lineage.rootThreadId') END, ?1) AS root_id,
    COALESCE(CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.lineage.relationshipToParent') END = 'subagent', 0)
      OR EXISTS (SELECT 1 FROM orchestration_v2_projection_subagents WHERE child_thread_id = ?1)
      AS is_child
  FROM orchestration_v2_projection_threads AS t WHERE t.thread_id = ?1
),
lineage(parent_id, child_id) AS MATERIALIZED (
  SELECT json_extract(t.payload_json, '$.lineage.parentThreadId'), t.thread_id
  FROM scope CROSS JOIN orchestration_v2_projection_threads AS t
  WHERE (CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.lineage.rootThreadId') END) = scope.root_id
    AND t.deleted_at IS NULL
    AND json_extract(t.payload_json, '$.lineage.relationshipToParent') = 'subagent'
),
tree(id) AS MATERIALIZED (
  SELECT ?1
  UNION
  SELECT l.child_id FROM tree CROSS JOIN lineage AS l ON l.parent_id = tree.id
  UNION
  SELECT s.child_thread_id FROM tree
  CROSS JOIN orchestration_v2_projection_subagents AS s ON s.thread_id = tree.id
  WHERE s.child_thread_id IS NOT NULL
    AND NOT EXISTS (
      SELECT 1 FROM orchestration_v2_projection_threads AS t
      WHERE t.thread_id = s.child_thread_id AND t.deleted_at IS NOT NULL
    )
),
-- The attempt owns its turn. Fall back to the node only when the attempt is absent.
owned_turns AS NOT MATERIALIZED (
  SELECT pt.rowid AS turn_rowid, pt.provider_turn_id, pt.thread_id, pt.node_id, pt.status,
    CASE WHEN json_valid(pt.payload_json) THEN json_type(pt.payload_json, '$.turnTokenUsage.localCommand') = 'true' END AS local_command,
    COALESCE(a.run_id, (
      SELECT n.run_id FROM orchestration_v2_projection_nodes AS n
      WHERE n.node_id = pt.node_id AND n.thread_id = pt.thread_id
    )) AS run_id
  FROM orchestration_v2_projection_provider_turns AS pt
  LEFT JOIN orchestration_v2_projection_run_attempts AS a
    ON a.attempt_id = pt.run_attempt_id AND a.thread_id = pt.thread_id
),
-- A child only prices its own turns. Keep JSON out of the temporary table.
turns AS MATERIALIZED (
  SELECT pt.turn_rowid, pt.provider_turn_id, pt.thread_id, pt.node_id, pt.status, pt.local_command,
    pt.status = 'rolled_back' OR r.status IS 'rolled_back' AS revoked,
    CASE WHEN json_valid(r.payload_json) THEN CAST(json_extract(r.payload_json, '$.modelSelection.model') AS TEXT) END AS requested
  FROM scope CROSS JOIN tree CROSS JOIN owned_turns AS pt ON pt.thread_id = tree.id
  LEFT JOIN orchestration_v2_projection_runs AS r ON r.run_id = pt.run_id AND r.thread_id = pt.thread_id
  WHERE NOT scope.is_child OR tree.id = ?1
),
-- Item and skill rows may carry a run id without a provider turn.
revoked_runs AS MATERIALIZED (
  SELECT r.thread_id, r.run_id
  FROM tree CROSS JOIN orchestration_v2_projection_runs AS r ON r.thread_id = tree.id
  WHERE r.status = 'rolled_back'
),
skills AS (
  SELECT u.skill_key AS name, COUNT(*) AS uses, MAX(u.used_at) AS last_used
  FROM scope CROSS JOIN tree
  CROSS JOIN orchestration_v2_projection_skill_usages AS u ON u.thread_id = tree.id
  -- Descendant skills of a child probe only the referenced turns by primary
  -- key. For priced threads, index just the revoked rows from the token pass.
  WHERE CASE
    WHEN u.provider_turn_id IS NULL THEN 1
    WHEN scope.is_child AND tree.id != ?1 THEN NOT EXISTS (
      SELECT 1 FROM owned_turns AS st
      WHERE st.provider_turn_id = u.provider_turn_id AND st.thread_id = u.thread_id
        AND (st.status = 'rolled_back' OR EXISTS (
          SELECT 1 FROM revoked_runs AS r WHERE r.thread_id = st.thread_id AND r.run_id = st.run_id
        ))
    )
    ELSE NOT EXISTS (
      SELECT 1 FROM turns AS t
      WHERE t.revoked AND t.provider_turn_id = u.provider_turn_id AND t.thread_id = u.thread_id
    )
  END AND (u.run_id IS NULL OR NOT EXISTS (
    SELECT 1 FROM revoked_runs AS r
    WHERE r.run_id = u.run_id AND r.thread_id = u.thread_id
  ))
  GROUP BY u.skill_key
  ORDER BY uses DESC, last_used DESC, name
),
items AS NOT MATERIALIZED (
  SELECT ti.*, t.local_command, CASE WHEN ti.provider_turn_id IS NULL THEN ti.status
    WHEN t.revoked THEN 'rolled_back' ELSE t.status END AS turn_status
  FROM orchestration_v2_projection_turn_items AS ti
  LEFT JOIN turns AS t ON t.provider_turn_id = ti.provider_turn_id AND t.thread_id = ?1
  WHERE ti.thread_id = ?1 AND ti.type != 'user_message' AND ti.status != 'rolled_back'
    AND NOT EXISTS (
      SELECT 1 FROM revoked_runs AS r
      WHERE r.run_id = ti.run_id AND r.thread_id = ?1
    )
),
item_counts AS (
  SELECT COUNT(*) FILTER (WHERE local_command IS NOT TRUE
      AND turn_status NOT IN ('rolled_back','idle','pending','starting','running','waiting')) AS steps,
    COUNT(*) FILTER (WHERE type = 'compaction' AND status = 'completed' AND turn_status IS NOT 'rolled_back') AS compactions
  FROM items
)
-- Stream turns so a bounded snapshot can price the entire history without
-- collecting its payloads or issuing a second query for each model.
SELECT NULL AS turn_id, NULL AS child, NULL AS native, NULL AS requested,
  json_object(
    'stepCount', steps, 'compactionCount', compactions,
    'latestCompaction', json((
      SELECT json_patch(
        json_object('itemId', turn_item_id, 'runId', run_id, 'providerTurnId', provider_turn_id,
          'completedAt', json_extract(payload_json, '$.completedAt')),
        json_object('trigger', json_extract(payload_json, '$.trigger'),
          'beforeTokenCount', json_extract(payload_json, '$.beforeTokenCount'),
          'afterTokenCount', json_extract(payload_json, '$.afterTokenCount'))
      )
      FROM items
      WHERE type = 'compaction' AND status = 'completed'
        AND turn_status IS NOT 'rolled_back' AND json_valid(payload_json)
      ORDER BY COALESCE(json_extract(payload_json, '$.completedAt'), updated_at) DESC,
        ordinal DESC, turn_item_id DESC
      LIMIT 1
    )),
    'subagentCount', CASE WHEN scope.is_child THEN 0 ELSE (SELECT COUNT(*) - 1 FROM tree) END,
    'skillUsages', (SELECT json_group_array(json_object(
      'name', name, 'usageCount', uses, 'lastUsedAt', last_used)) FROM skills)
  ) AS payload
FROM item_counts CROSS JOIN scope
UNION ALL
SELECT t.provider_turn_id, t.thread_id != ?1,
  CASE WHEN scope.is_child THEN 0 ELSE NOT EXISTS (
    SELECT 1 FROM orchestration_v2_projection_subagents AS s
    WHERE s.thread_id = t.thread_id AND s.parent_node_id = t.node_id
      AND s.origin = 'app_owned' AND s.child_thread_id IS NOT NULL
  ) END, t.requested, src.payload_json
FROM scope CROSS JOIN turns AS t
CROSS JOIN orchestration_v2_projection_provider_turns AS src ON src.rowid = t.turn_rowid
WHERE NOT t.revoked AND (
  (t.thread_id = ?1 AND t.status NOT IN ('idle','pending','starting','running','waiting'))
  OR (t.thread_id != ?1
    AND t.status IN ('running','waiting','completed','failed','interrupted','cancelled'))
)
