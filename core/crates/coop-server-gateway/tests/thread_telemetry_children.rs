use rusqlite::Connection;
use serde_json::{Value, json};

#[test]
fn child_counts_only_own_turns_but_checks_descendant_skill_owners()
-> Result<(), Box<dyn std::error::Error>> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../coop-sqlite/src/migrations/tables.sql"))?;
    db.execute_batch(include_str!("../../coop-sqlite/src/migrations/indexes.sql"))?;
    db.execute_batch(
        r#"
        INSERT INTO orchestration_v2_projection_threads
          (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
        VALUES ('child','p','Child','work','default','default','1','2','{}'),
               ('grand','p','Grand','work','default','default','1','2','{}');
        INSERT INTO orchestration_v2_projection_subagents
          (subagent_id,thread_id,parent_node_id,provider,child_thread_id,origin,status,updated_at,payload_json)
        VALUES ('a','root','n1','work','child','app_owned','completed','1','{}'),
               ('b','child','n2','work','grand','app_owned','completed','1','{}');
        INSERT INTO orchestration_v2_projection_runs
          (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
        VALUES ('gone','grand',1,'work','rolled_back','1','{}'),
               ('kept','grand',2,'work','completed','1','{}');
        INSERT INTO orchestration_v2_projection_nodes
          (node_id,thread_id,run_id,root_node_id,kind,status,payload_json)
        VALUES ('old','grand','gone','old','root','completed','{}'),
               ('new','grand','kept','new','root','completed','{}');
        INSERT INTO orchestration_v2_projection_run_attempts
          (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_thread_id,status,payload_json)
        VALUES ('attempt-old','grand','gone',1,'old','work','pt-g','completed','{}'),
               ('attempt-new','grand','kept',1,'new','work','pt-g','completed','{}');
        INSERT INTO orchestration_v2_projection_provider_turns
          (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,payload_json)
        VALUES ('own','child','pt-c','n2',NULL,1,'completed','{}'),
               ('by-node','grand','pt-g','old',NULL,1,'completed','{}'),
               ('by-attempt','grand','pt-g','new','attempt-old',2,'completed','{}'),
               ('valid','grand','pt-g','old','attempt-new',3,'completed','{}'),
               ('revoked','grand','pt-g','new',NULL,4,'rolled_back','{}');
        INSERT INTO orchestration_v2_projection_skill_usages
          (thread_id,source_id,skill_key,run_id,provider_turn_id,used_at)
        VALUES ('child','a','review',NULL,'own','1'),
               ('grand','b','review',NULL,'by-node','9'),
               ('grand','c','review',NULL,'by-attempt','9'),
               ('grand','d','review',NULL,'valid','2'),
               ('grand','e','review',NULL,'revoked','9'),
               ('grand','f','review','gone',NULL,'9');
        "#,
    )?;
    let mut statement = db.prepare(include_str!("../src/thread_telemetry.sql"))?;
    let mut rows = statement.query(["child"])?;
    let metadata = rows.next()?.ok_or("missing metadata")?;
    let telemetry: Value = serde_json::from_str(&metadata.get::<_, String>("payload")?)?;
    assert_eq!(telemetry["subagentCount"], 0);
    assert_eq!(
        telemetry["skillUsages"],
        json!([{"name":"review","usageCount":2,"lastUsedAt":"2"}])
    );
    let turn = rows.next()?.ok_or("missing child turn")?;
    assert_eq!(turn.get::<_, String>("turn_id")?, "own");
    assert!(!turn.get::<_, bool>("native")?);
    assert!(rows.next()?.is_none());
    Ok(())
}
