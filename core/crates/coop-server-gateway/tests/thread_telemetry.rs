use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_server_gateway::projection_sql_thread::load_thread_projection;
use coop_server_runtime::{CommitCommandInput, EventSink};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const NOW: &str = "2026-12-27T12:00:00Z";

struct Home(PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn update(sink: &EventSink, thread: &str, status: &str, fields: Value) -> Result {
    let id = format!("meter-{}", rand::random::<u128>());
    let mut payload = json!({
        "id":format!("turn-{thread}"), "providerThreadId":format!("pt-{thread}"),
        "nodeId":format!("node-{thread}"), "ordinal":1, "runAttemptId":null,
        "nativeTurnRef":null, "status":status, "startedAt":NOW,
        "completedAt":(status != "running").then_some(NOW)
    });
    payload
        .as_object_mut()
        .ok_or("turn")?
        .extend(fields.as_object().ok_or("fields")?.clone());
    let result = sink
        .commit_command(CommitCommandInput {
            command_id: id.clone(),
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: thread.into(),
            actor_kind: "provider".into(),
            occurred_at: NOW.into(),
            effects: Vec::new(),
            barrier_threads: Vec::new(),
            cancel_outbox: None,
            events: vec![OrchestrationDomainEvent {
                event_type: "provider-turn.updated".into(),
                base: EventBase {
                    id,
                    thread_id: thread.into(),
                    run_id: None,
                    node_id: None,
                    driver: Some("antigravity".into()),
                    provider_instance_id: Some("work".into()),
                    raw_event_id: None,
                    occurred_at: NOW.into(),
                },
                payload,
            }],
        })
        .await?;
    assert!(result.committed);
    Ok(())
}

#[tokio::test]
async fn thread_telemetry_preserves_live_partial_and_interrupted_metering() -> Result {
    let dir = std::env::temp_dir().join(format!("coop-telemetry-{}", rand::random::<u128>()));
    std::fs::create_dir(&dir)?;
    let home = Home(dir);
    let db = Arc::new(SqliteKernel::open(&home.0.join("statev2.sqlite"))?);
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_threads
              (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, payload_json)
            VALUES ('main','p','Main','work','default','default','1','2','{}'),
              ('child','p','Child','work','default','default','1','2',
               '{"lineage":{"relationshipToParent":"subagent","rootThreadId":"main","parentThreadId":"main"}}');
            INSERT INTO orchestration_v2_projection_subagents
              (subagent_id,thread_id,parent_node_id,provider,child_thread_id,origin,status,updated_at,payload_json)
            VALUES ('a','main','node-main','work','child','app_owned','running','1','{}');
        "#)?;
        Ok(())
    })?;
    let sink = EventSink::new(db.clone());
    for thread in ["main", "child"] {
        update(&sink, thread, "running", json!({
            "tokenUsage":{"inputTokens":90,"cachedInputTokens":70,"usedTokens":99,
                "maxTokens":1024,"estimated":true,"updatedAt":NOW},
            "turnTokenUsage":{"usageScope":"main_agent","usageStatus":"partial",
                "hasSubagents":true,"outputTokens":9,"otherUsage":{"inputTokens":777,"outputTokens":888}}
        })).await?;
        update(
            &sink,
            thread,
            "running",
            json!({
                "tokenUsage":{"usedTokens":105,"updatedAt":NOW},
                "turnTokenUsage":{"usageScope":"main_agent","usageStatus":"partial",
                    "hasSubagents":true,"inputTokens":96}
            }),
        )
        .await?;
        update(
            &sink,
            thread,
            "running",
            json!({
                "tokenUsage":{"usedTokens":0,"maxTokens":0,"updatedAt":NOW}
            }),
        )
        .await?;
    }
    let (_, live) = load_thread_projection(&db, "main", 0)?;
    assert_eq!(live["providerTurns"][0]["tokenUsage"]["usedTokens"], 105);
    assert_eq!(live["providerTurns"][0]["tokenUsage"]["maxTokens"], 1024);
    assert!(
        live["providerTurns"][0]["tokenUsage"]
            .get("estimated")
            .is_none()
    );
    assert_eq!(
        live["providerTurns"][0]["tokenUsage"]["cachedInputTokens"],
        70
    );
    assert_eq!(
        live["providerTurns"][0]["turnTokenUsage"]["outputTokens"],
        9
    );
    assert_eq!(live["telemetry"]["totalInputTokens"], 0);
    let check_child = |telemetry: &Value| {
        assert_eq!(telemetry["subagentCount"], 1);
        assert_eq!(telemetry["subagentInputTokens"], 96);
        assert_eq!(telemetry["subagentCachedInputTokens"], 70);
        assert_eq!(telemetry["subagentOutputTokens"], 9);
    };
    check_child(&live["telemetry"]);
    for thread in ["main", "child"] {
        update(&sink, thread, "interrupted", json!({})).await?;
        update(&sink, thread, "interrupted", json!({"tokenUsage":null})).await?;
    }
    let (_, settled) = load_thread_projection(&db, "main", 0)?;
    let telemetry = &settled["telemetry"];
    assert_eq!(telemetry["turnCount"], 1);
    assert_eq!(telemetry["totalInputTokens"], 96);
    assert_eq!(telemetry["totalCachedInputTokens"], 70);
    assert_eq!(telemetry["totalOutputTokens"], 9);
    check_child(telemetry);
    let (_, child) = load_thread_projection(&db, "child", 0)?;
    assert_eq!(child["telemetry"]["totalInputTokens"], 96);
    assert_eq!(child["telemetry"]["subagentInputTokens"], 0);
    assert!(
        update(&sink, "main", "completed", json!({"nodeId":"foreign"}))
            .await
            .is_err()
    );
    drop(sink);
    db.shutdown()?;
    Ok(())
}

#[test]
fn rolled_back_owners_are_excluded_and_confirmed_native_children_count_once() -> Result {
    let dir = std::env::temp_dir().join(format!("coop-telemetry-{}", rand::random::<u128>()));
    std::fs::create_dir(&dir)?;
    let home = Home(dir);
    let db = SqliteKernel::open(&home.0.join("statev2.sqlite"))?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_threads
              (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
            VALUES ('main','p','Main','work','default','default','1','2','{}'),
                   ('child','p','Child','work','default','default','1','2','{}');
            INSERT INTO orchestration_v2_projection_subagents
              (subagent_id,thread_id,parent_node_id,provider,child_thread_id,origin,status,updated_at,payload_json)
            VALUES ('a','main','root','work','child','app_owned','completed','1','{}');
            INSERT INTO orchestration_v2_projection_runs
              (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES ('old','main',1,'work','rolled_back','1','{"id":"old","status":"rolled_back"}'),
                   ('prior','child',1,'work','rolled_back','1','{"id":"prior","status":"rolled_back"}');
            INSERT INTO orchestration_v2_projection_nodes
              (node_id,thread_id,run_id,root_node_id,kind,status,payload_json)
            VALUES ('legacy','main','old','legacy','root','completed','{"id":"legacy"}');
            INSERT INTO orchestration_v2_projection_run_attempts
              (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_thread_id,status,payload_json)
            VALUES ('attempt','child','prior',1,'previous','work','pt-child','completed','{}');
            INSERT INTO orchestration_v2_projection_provider_turns
              (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,payload_json)
            VALUES ('t1','main','pt-main','legacy',NULL,1,'completed','{"id":"t1","tokenUsage":{"inputTokens":1000}}'),
                   ('t2','main','pt-main','removed',NULL,2,'rolled_back','{"id":"t2","tokenUsage":{"inputTokens":2000}}'),
                   ('t3','main','pt-main','root',NULL,3,'completed','{"id":"t3","tokenUsage":{"inputTokens":11}}'),
                   ('t4','child','pt-child','previous','attempt',1,'completed','{"id":"t4","tokenUsage":{"inputTokens":3000}}'),
                   ('t5','child','pt-child','current',NULL,2,'completed',
                    '{"id":"t5","turnTokenUsage":{"usageStatus":"complete","hasSubagents":true,"inputTokens":30,"outputTokens":7,
                      "cachedInputTokens":12,"otherUsage":{"inputTokens":4,"outputTokens":3}}}');
            INSERT INTO orchestration_v2_projection_turn_items
              (turn_item_id,thread_id,run_id,provider_turn_id,ordinal,type,status,updated_at,payload_json)
            VALUES ('discarded','main','old','t1',1,'dynamic_tool','completed','1','{"id":"discarded"}'),
                   ('kept','main',NULL,'t3',2,'dynamic_tool','completed','1','{"id":"kept"}');
        "#)?;
        Ok(())
    })?;
    let (_, projection) = load_thread_projection(&db, "main", 0)?;
    let telemetry = &projection["telemetry"];
    assert_eq!(telemetry["turnCount"], 1);
    assert_eq!(telemetry["stepCount"], 1);
    assert_eq!(telemetry["totalInputTokens"], 11);
    assert_eq!(telemetry["subagentInputTokens"], 34);
    assert_eq!(telemetry["subagentCachedInputTokens"], 12);
    assert_eq!(telemetry["subagentOutputTokens"], 10);
    db.shutdown()?;
    Ok(())
}

fn telemetry_database() -> Result<(Home, SqliteKernel)> {
    let home =
        Home(std::env::temp_dir().join(format!("coop-telemetry-{}", rand::random::<u128>())));
    let userdata = home.0.join("userdata");
    std::fs::create_dir_all(&userdata)?;
    let db = SqliteKernel::open(&userdata.join("statev2.sqlite"))?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_threads
              (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
            VALUES ('main','p','Main','work','default','default','1','2','{}'),
              ('child','p','Child','work','default','default','1','2',
              '{"lineage":{"relationshipToParent":"subagent","rootThreadId":"main","parentThreadId":"main"}}');
        "#)?;
        Ok(())
    })?;
    Ok((home, db))
}

#[test]
fn priced_turns_cover_the_full_tree_without_wall_clock_or_cache_double_counting() -> Result {
    use coop_server_gateway::projection_sql_history::load_bounded_thread_snapshot;
    let (home, db) = telemetry_database()?;
    let userdata = home.0.join("userdata");
    std::fs::write(
        userdata.join("usage-model-rates.json"),
        json!({"document":{
            "native":{"input_cost_per_token":8,"output_cost_per_token":9},
            "requested":{"input_cost_per_token":2,"output_cost_per_token":3}
        }})
        .to_string(),
    )?;
    let settings = userdata.join("settings.json");
    std::fs::write(
        &settings,
        json!({"usagePriceOverrides":{"native":{
            "inputCostPerMillionTokens":1000000,"outputCostPerMillionTokens":4000000,
            "cacheReadCostPerMillionTokens":250000,"cacheWriteCostPerMillionTokens":2000000
        }}})
        .to_string(),
    )?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_runs
              (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES ('r','child',1,'work','completed','1','{"id":"r","modelSelection":{"model":"requested"}}');
            INSERT INTO orchestration_v2_projection_nodes
              (node_id,thread_id,run_id,root_node_id,kind,status,payload_json)
            VALUES ('n','child','r','n','root','completed','{"id":"n"}');
            INSERT INTO orchestration_v2_projection_provider_turns
              (provider_turn_id,thread_id,provider_thread_id,node_id,ordinal,status,payload_json)
            VALUES ('a','main','pt','na',1,'completed',
              '{"id":"a","model":"requested","startedAt":"2026-12-27T12:00:00Z","completedAt":"2026-12-27T12:00:06Z",
                "turnTokenUsage":{"models":["native"],"inputTokens":100,"cachedInputTokens":40,"cacheCreationTokens":10,
                "outputTokens":6,"reasoningTokens":5,"durationMs":6000,"ttftMs":500,
                "compactionUsage":{"inputTokens":10,"cachedInputTokens":4,"cacheCreationTokens":1,"outputTokens":1}}}'),
              ('b','main','pt','nb',2,'interrupted',
              '{"id":"b","model":"requested","tokenUsage":{"inputTokens":3,"outputTokens":5,"outputDurationMs":250}}'),
              ('c','child','pt-c','n',1,'completed','{"id":"c","tokenUsage":{"inputTokens":4,"outputTokens":2}}'),
              ('d','main','pt','nd',3,'running','{"id":"d","model":"unpriced","tokenUsage":{"inputTokens":500}}');
            INSERT INTO orchestration_v2_projection_turn_items
              (turn_item_id,thread_id,provider_turn_id,ordinal,type,status,updated_at,payload_json)
            VALUES ('entry','main','b',1,'assistant_message','completed','1',
              '{"id":"entry","threadId":"main","providerTurnId":"b","type":"assistant_message","ordinal":1}');
        "#)?;
        Ok(())
    })?;
    let (_, full) = load_thread_projection(&db, "main", 0)?;
    let totals = &full["telemetry"];
    assert_eq!(totals["turnCount"], 2);
    assert_eq!(totals["totalInputTokens"], 103);
    assert_eq!(totals["totalOutputTokens"], 11);
    assert_eq!(totals["timedOutputTokens"], 5);
    assert_eq!(totals["totalOutputDurationMs"], 250);
    assert_eq!(totals["subagentInputTokens"], 4);
    assert_eq!(totals["subagentOutputTokens"], 2);
    assert_eq!(
        totals["compactionUsage"],
        json!({"inputTokens":10,"cachedInputTokens":4,"cacheCreationTokens":1,"outputTokens":1})
    );
    assert_eq!(totals["skillUsages"], json!([]));
    // Main 50 + 10 + 20 + 24, compaction 5 + 1 + 2 + 4, second 21, child 14.
    assert_eq!(
        full["providerTurns"][0]["usageEstimate"],
        json!({"estimatedCostUsd":116.0,"cacheSavingsUsd":33.0})
    );
    assert_eq!(totals["estimatedCostUsd"], 151.0);
    assert_eq!(totals["cacheSavingsUsd"], 33.0);
    assert!(full["providerTurns"][2].get("usageEstimate").is_none());
    let page = load_bounded_thread_snapshot(&db, "main", 0, &Default::default())?;
    let visible = page["projection"]["providerTurns"]
        .as_array()
        .ok_or("window")?;
    assert_eq!(visible.len(), 2);
    assert_eq!(visible[0]["id"], "b");
    assert_eq!(visible[0]["usageEstimate"]["estimatedCostUsd"], 21.0);
    assert_eq!(page["projection"]["telemetry"], *totals);

    std::fs::write(settings, "{}")?;
    let (_, refreshed) = load_thread_projection(&db, "main", 0)?;
    assert_eq!(refreshed["telemetry"]["estimatedCostUsd"], 978.0);
    assert_eq!(refreshed["telemetry"]["cacheSavingsUsd"], 0.0);
    db.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_provider_turns SET payload_json=json_set(payload_json,'$.model','unknown') WHERE provider_turn_id='c'", [])?;
        Ok(())
    })?;
    let (_, unknown) = load_thread_projection(&db, "main", 0)?;
    assert!(unknown["telemetry"].get("estimatedCostUsd").is_none());
    assert!(unknown["telemetry"].get("cacheSavingsUsd").is_none());
    assert_eq!(unknown["telemetry"]["partialCost"], json!({
        "estimatedCostUsd": 964.0,
        "cacheSavingsUsd": 0.0,
    }));
    db.shutdown()?;
    Ok(())
}

#[test]
fn skill_usage_follows_unique_descendants_and_excludes_rolled_back_owners() -> Result {
    let (_home, db) = telemetry_database()?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_threads
              (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
            VALUES ('grand','p','Grand','work','default','default','1','2','{}'),
              ('unrelated','p','Unrelated','work','default','default','1','2','{}');
            INSERT INTO orchestration_v2_projection_subagents
              (subagent_id,thread_id,parent_node_id,provider,child_thread_id,origin,status,updated_at,payload_json)
            VALUES ('dup','main','root','work','child','app_owned','completed','1','{}'),
              ('deep','child','node','work','grand','app_owned','completed','1','{}'),
              ('cycle','grand','other','work','child','app_owned','completed','1','{}');
            INSERT INTO orchestration_v2_projection_runs
              (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES ('gone','child',1,'work','rolled_back','1','{"id":"gone"}');
            INSERT INTO orchestration_v2_projection_nodes
              (node_id,thread_id,run_id,root_node_id,kind,status,payload_json)
            VALUES ('old','child','gone','old','root','completed','{"id":"old"}');
            INSERT INTO orchestration_v2_projection_provider_turns
              (provider_turn_id,thread_id,provider_thread_id,node_id,ordinal,status,payload_json)
            VALUES ('hidden','main','pt','x',1,'rolled_back','{"id":"hidden"}'),
              ('retained','child','pt-c','old',1,'completed','{"id":"retained"}'),
              ('open','grand','pt-g','node',1,'running','{"id":"open"}');
            INSERT INTO orchestration_v2_projection_skill_usages
              (thread_id,source_id,skill_key,run_id,provider_turn_id,used_at)
            VALUES ('main','1','repo:review',NULL,NULL,'2026-12-27T12:00:00Z'),
              ('main','2','repo:review',NULL,'hidden','2026-12-31T12:00:00Z'),
              ('child','1','repo:review','gone',NULL,'2026-12-31T12:00:00Z'),
              ('child','2','repo:review',NULL,'retained','2026-12-31T12:00:00Z'),
              ('child','3','repo:review',NULL,NULL,'2026-12-28T12:00:00Z'),
              ('grand','1','repo:review',NULL,'open','2026-12-29T12:00:00Z'),
              ('grand','1','repo:build',NULL,'open','2026-12-29T12:00:00Z'),
              ('unrelated','1','repo:review',NULL,NULL,'2026-12-31T12:00:00Z');
        "#)?;
        Ok(())
    })?;
    for (thread, count) in [("main", 3), ("child", 2)] {
        let (_, projection) = load_thread_projection(&db, thread, 0)?;
        assert_eq!(
            projection["telemetry"]["skillUsages"],
            json!([
                {"name":"repo:review","usageCount":count,"lastUsedAt":"2026-12-29T12:00:00Z"},
                {"name":"repo:build","usageCount":1,"lastUsedAt":"2026-12-29T12:00:00Z"}
            ])
        );
    }
    db.shutdown()?;
    Ok(())
}

#[test]
fn historical_outlier_is_billed_but_cannot_change_the_thread_speed() -> Result {
    let (home, db) = telemetry_database()?;
    std::fs::write(
        home.0.join("userdata/usage-model-rates.json"),
        json!({"document":{"metered":{"input_cost_per_token":1,"output_cost_per_token":2}}})
            .to_string(),
    )?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_provider_turns
              (provider_turn_id,thread_id,provider_thread_id,node_id,ordinal,status,payload_json)
            VALUES ('clean','main','pt','root',1,'completed',
                '{"id":"clean","model":"metered","turnTokenUsage":{"inputTokens":1,"outputTokens":50,"outputDurationMs":1000}}'),
              ('fast','main','pt','root',2,'completed',
                '{"id":"fast","model":"metered","tokenUsage":{"inputTokens":1,"outputTokens":1600,"outputDurationMs":1000}}'),
              ('compact','main','pt','root',3,'completed',
                '{"id":"compact","model":"metered","tokenUsage":{"usedTokens":202,"inputTokens":160,"outputTokens":42,"outputDurationMs":1000},
                   "turnTokenUsage":{"usageStatus":"unavailable","compactionUsage":{"inputTokens":160,"outputTokens":42}}}');
        "#)?;
        Ok(())
    })?;
    let (_, projection) = load_thread_projection(&db, "main", 0)?;
    let totals = &projection["telemetry"];
    assert_eq!(totals["totalOutputTokens"], 1_650);
    assert_eq!(totals["timedOutputTokens"], 50);
    assert_eq!(totals["totalOutputDurationMs"], 1_000);
    assert_eq!(totals["estimatedCostUsd"], 3_546.0);
    db.shutdown()?;
    Ok(())
}

#[test]
fn legacy_compaction_native_work_and_explicit_compaction_do_not_overlap() -> Result {
    let (_home, db) = telemetry_database()?;
    db.submit_write(|tx| {
        tx.execute_batch(r#"
            INSERT INTO orchestration_v2_projection_provider_turns
              (provider_turn_id,thread_id,provider_thread_id,node_id,ordinal,status,payload_json)
            VALUES ('legacy','main','pt','root',1,'completed',
                '{"id":"legacy","turnTokenUsage":{"usageStatus":"unavailable","hasSubagents":false,
                 "otherUsage":{"inputTokens":22,"outputTokens":4}}}'),
              ('native','main','pt','root',2,'completed',
                '{"id":"native","turnTokenUsage":{"usageStatus":"complete","hasSubagents":true,
                 "inputTokens":42,"outputTokens":8,"compactionUsage":{"inputTokens":55,"outputTokens":7},
                 "otherUsage":{"inputTokens":12,"outputTokens":1}}}'),
              ('gone','main','pt','root',3,'rolled_back','{"id":"gone"}');
            INSERT INTO orchestration_v2_projection_turn_items
              (turn_item_id,thread_id,provider_turn_id,ordinal,type,status,updated_at,payload_json)
            VALUES ('kept','main','legacy',1,'compaction','completed','1','{"id":"kept","beforeTokenCount":66}'),
              ('invalid','main','gone',2,'compaction','completed','2','{"id":"invalid"}');
        "#)?;
        Ok(())
    })?;
    let (_, projection) = load_thread_projection(&db, "main", 0)?;
    let usage = &projection["telemetry"];
    assert_eq!(usage["stepCount"], 1);
    assert_eq!(usage["compactionCount"], 1);
    assert_eq!(usage["latestCompaction"]["itemId"], "kept");
    assert_eq!(usage["latestCompaction"]["beforeTokenCount"], 66);
    assert_eq!(usage["totalInputTokens"], 42);
    assert_eq!(usage["totalOutputTokens"], 8);
    assert_eq!(
        usage["compactionUsage"],
        json!({"inputTokens":77,"outputTokens":11})
    );
    assert_eq!(usage["subagentInputTokens"], 12);
    assert_eq!(usage["subagentOutputTokens"], 1);
    db.shutdown()?;
    Ok(())
}

#[test]
fn telemetry_plan_probes_turns_and_skills_by_thread() -> Result {
    let (_home, db) = telemetry_database()?;
    db.flush_deferred_indexes()?;
    let plan = db.read(|conn| {
        let mut stmt = conn.prepare(concat!(
            "EXPLAIN QUERY PLAN ",
            include_str!("../src/thread_telemetry.sql")
        ))?;
        let steps = stmt
            .query_map(["main"], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(steps)
    })?;
    for alias in ["u", "pt", "ti"] {
        let probe = format!("SEARCH {alias} USING ");
        assert!(
            plan.iter()
                .any(|line| line.starts_with(&probe) && line.contains("thread_id=?")),
            "{plan:#?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| line.split_whitespace().take(2).eq(["SCAN", alias])),
            "{plan:#?}"
        );
    }
    assert_eq!(
        plan.iter()
            .filter(|line| line.starts_with("SEARCH pt USING ") && line.contains("(thread_id=?)"))
            .count(),
        1,
        "{plan:#?}"
    );
    db.shutdown()?;
    Ok(())
}
