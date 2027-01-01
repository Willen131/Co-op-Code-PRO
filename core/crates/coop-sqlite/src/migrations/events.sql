WITH pending AS (
    SELECT e.*, row_number() OVER (PARTITION BY thread_id ORDER BY sequence) AS ordinal
    FROM orchestration_v2_events e
    WHERE NOT EXISTS (SELECT 1 FROM orchestration_events WHERE event_id=e.event_id)
)
INSERT INTO orchestration_events (
    event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, command_id,
    correlation_id, actor_kind, payload_json, metadata_json, application_event_version
)
SELECT event_id, 'thread', thread_id,
    coalesce((SELECT max(stream_version) FROM orchestration_events
        WHERE aggregate_kind='thread' AND stream_id=p.thread_id), -1) + ordinal,
    event_type, occurred_at, command_id, command_id,
    iif(raw_event_id IS NULL,'server','provider'), payload_json,
    json_patch('{}',json_object('applicationEventVersion',2,'runId',run_id,'nodeId',node_id,
        'driver',driver,'providerInstanceId',provider_instance_id,'rawEventId',raw_event_id)), 2
FROM pending p ORDER BY sequence;

WITH baseline AS (
    SELECT p.*, 'migration:39:project:'||project_id||':baseline' AS event_key,
        coalesce((SELECT max(stream_version)+1 FROM orchestration_events
            WHERE aggregate_kind='project' AND stream_id=p.project_id),0) AS version
    FROM projection_projects p
)
INSERT INTO orchestration_events (
    event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at,
    causation_event_id, actor_kind, payload_json, metadata_json, application_event_version
)
SELECT iif(deleted,'migration:39:project:'||project_id||':deleted',event_key),
    'project', project_id, version+deleted, iif(deleted,'project.deleted','project.created'),
    iif(deleted,deleted_at,updated_at), iif(deleted,event_key,NULL), 'server',
    iif(deleted,json_object('projectId',project_id,'deletedAt',deleted_at),
        json_object('projectId',project_id,'title',title,'workspaceRoot',workspace_root,
            'defaultModelSelection',json(default_model_selection_json),'scripts',json(scripts_json),
            'createdAt',created_at,'updatedAt',updated_at)),
    '{"applicationEventVersion":2,"migration":39}',2
FROM baseline CROSS JOIN (SELECT 0 AS deleted UNION ALL SELECT 1)
WHERE deleted=0 OR deleted_at IS NOT NULL
ORDER BY created_at, project_id, deleted;

INSERT INTO orchestration_command_receipts (
    command_id, aggregate_kind, aggregate_id, accepted_at, result_sequence, status, error, command_type
)
SELECT command_id, 'thread', thread_id, accepted_at,
    coalesce((SELECT max(sequence) FROM orchestration_events
        WHERE application_event_version=2 AND command_id=r.command_id),0),
    status, error, command_type
FROM orchestration_v2_command_receipts r WHERE TRUE
ON CONFLICT(command_id) DO NOTHING;
