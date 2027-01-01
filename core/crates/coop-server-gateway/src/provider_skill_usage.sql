SELECT s.skill_key, s.skill_path, COUNT(*), MAX(s.used_at)
FROM orchestration_v2_projection_skill_usages AS s
LEFT JOIN orchestration_v2_projection_runs AS r
  ON r.run_id = s.run_id AND r.thread_id = s.thread_id
LEFT JOIN orchestration_v2_projection_provider_turns AS p
  ON p.provider_turn_id = s.provider_turn_id AND p.thread_id = s.thread_id
WHERE s.provider_instance_id = ?1
  AND r.status IS NOT 'rolled_back' AND p.status IS NOT 'rolled_back'
GROUP BY s.skill_key, s.skill_path
