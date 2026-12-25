use super::*;
use std::{fs, path::PathBuf};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> Result<(Home, SqliteKernel), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("coop-queries-{:x}", rand::random::<u128>()));
    fs::create_dir(&root)?;
    let home = Home(root);
    let db = SqliteKernel::open(&home.0.join("test.sqlite"))?;
    db.submit_write(|tx| {
        tx.execute_batch(
            "
            INSERT INTO orchestration_v2_projection_metadata VALUES
                ('event-log-deleted-through', 1, 42, 't'), ('other', 1, 90, 't');
            INSERT INTO orchestration_v2_deleted_thread_ids VALUES ('gone');
        ",
        )?;
        for (id, root, project, updated, settled) in [
            ("b", "gone", "p", "1", "2026-01-02"),
            ("a", "gone", "p", "2", "2026-01-02"),
            ("child", "gone", "p", "2", "2026-01-01"),
            ("archive", "gone", "p", "3", "2026-01-01"),
            ("deleted", "gone", "p", "4", "2026-01-01"),
            ("side", "side", "p", "5", "2026-01-01"),
            ("c", "c", "q", "6", "2026-01-01"),
            ("open", "open", "q", "7", "2026-01-01"),
        ] {
            let mut app = json!({
                "id":id,"lineage":{"rootThreadId":root,"sideChat":id=="side"},
                "worktreePath":if root=="gone" {"/w"} else {"/w2"},
                "settledOverride":if id=="open" {"unsettled"} else {"settled"},
                "settledAt":settled,
            });
            if id == "child" {
                app["lineage"]["relationshipToParent"] = json!("subagent");
                app["lineage"]["parentThreadId"] = json!("a");
                app["creationSource"] = json!("provider");
                app["forkedFrom"] = json!({"type":"node","nodeId":"n"});
            }
            tx.execute(
                "INSERT INTO orchestration_v2_projection_threads
                (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
                 created_at, updated_at, archived_at, deleted_at, payload_json)
                VALUES (?1, ?2, ?1, 'codex', 'full-access', 'default', '0', ?3,
                  CASE WHEN ?1='archive' THEN 't' END, CASE WHEN ?1='deleted' THEN 't' END, ?4)",
                rusqlite::params![id, project, updated, app.to_string()],
            )?;
        }
        Ok(())
    })?;
    Ok((home, db))
}

fn ids(page: &Value) -> Vec<&Value> {
    page["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| &row["id"])
        .collect()
}

#[test]
fn family_resolves_deleted_members_and_purged_roots() -> TestResult {
    let (_home, db) = fixture()?;
    let family = |payload| dispatch("orchestration.getThreadFamily", &payload, &db);
    let result = family(json!({"threadId":"gone"}))?;
    assert_eq!(ids(&result), ["b", "a", "child"]);
    assert_eq!(result["snapshotSequence"], 42);
    assert_eq!(result["threads"][0]["status"], "idle");
    assert_eq!(
        ids(&family(
            json!({"threadId":"deleted","includeArchived":true})
        )?),
        ["b", "a", "child", "archive"]
    );
    assert_eq!(
        family(json!({"threadId":"unknown"}))?,
        json!({"threads":[],"snapshotSequence":42})
    );
    Ok(())
}

#[test]
fn worktree_matches_exact_active_path_including_children() -> TestResult {
    let (_home, db) = fixture()?;
    let query = |path| {
        dispatch(
            "orchestration.getWorktreeThreadIds",
            &json!({"worktreePath":path}),
            &db,
        )
    };
    assert_eq!(query(" /w ")?, json!({"threadIds":["b","a","child"]}));
    assert!(matches!(query(" "), Err(GatewayError::BadRequest { .. })));
    Ok(())
}

#[test]
fn settled_page_uses_strict_cursor_tiebreak_and_scoped_counts() -> TestResult {
    let (_home, db) = fixture()?;
    let page = |payload| dispatch("orchestration.getOlderSettledThreads", &payload, &db);
    let mut input = json!({"before":{"settledAt":"2026-01-03"},"limit":2});
    let result = page(input.clone())?;
    assert_eq!(ids(&result), ["a", "b"]);
    assert_eq!(result["counts"], json!([]));
    assert_eq!(result["snapshotSequence"], 42);
    input["before"]["settledAt"] = json!("2026-01-02");
    assert_eq!(ids(&page(input.clone())?), ["c"]);
    input["before"]["threadId"] = json!("a");
    assert_eq!(ids(&page(input.clone())?), ["b", "c"]);
    input["limit"] = json!(0);
    input["projectIds"] = json!(["p"]);
    assert_eq!(
        page(input.clone())?,
        json!({"counts":[{"projectId":"p","count":1}],"threads":[],"snapshotSequence":42})
    );
    input["projectIds"] = json!([]);
    assert_eq!(page(input.clone())?["counts"], json!([]));
    input["limit"] = json!(51);
    assert!(matches!(page(input), Err(GatewayError::BadRequest { .. })));
    Ok(())
}

#[test]
fn native_child_work_distinguishes_missing_threads_and_external_records() -> TestResult {
    let (_home, db) = fixture()?;
    let query = |id| {
        dispatch(
            "orchestration.getNativeChildWork",
            &json!({"threadId":id}),
            &db,
        )
    };
    assert!(matches!(
        query("missing"),
        Err(GatewayError::NotFound { .. })
    ));
    assert_eq!(query("a")?, json!({"children":[]}));
    assert_eq!(query("child")?, json!({"children":[]}));
    db.submit_write(|tx| {
        tx.execute_batch(r#"
          INSERT INTO orchestration_v2_projection_subagents
            (subagent_id,thread_id,run_id,parent_node_id,provider,child_thread_id,origin,status,updated_at,payload_json,driver,provider_instance_id)
            VALUES ('n','a','r','root','antigravity','child','provider_native','completed','t',
              '{"nativeTaskRef":{"nativeId":"task"}}','antigravity','instance');
          INSERT INTO orchestration_v2_projection_runs
            (run_id,thread_id,ordinal,provider,provider_thread_id,status,requested_at,payload_json)
            VALUES ('r','a',1,'antigravity','pt','completed','t','{"activeAttemptId":"attempt"}');
          INSERT INTO orchestration_v2_projection_provider_threads
            (provider_thread_id,thread_id,provider,status,updated_at,payload_json,provider_instance_id)
            VALUES ('pt','a','antigravity','ready','t','{}','instance');
          INSERT INTO orchestration_v2_projection_run_attempts
            (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_thread_id,status,payload_json)
            VALUES ('attempt','a','r',1,'root','antigravity','pt','completed','{"nativeThreadId":"session"}');
        "#)?;
        Ok(())
    })?;
    assert!(matches!(
        query("child"),
        Err(GatewayError::ServiceUnavailable { .. })
    ));
    db.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_provider_threads SET thread_id = NULL;
             UPDATE orchestration_v2_projection_subagents SET provider_thread_id = 'pt';",
        )?;
        Ok(())
    })?;
    assert!(matches!(
        query("child"),
        Err(GatewayError::ServiceUnavailable { .. })
    ));
    db.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_provider_threads SET provider_instance_id = 'other'", [])?;
        Ok(())
    })?;
    assert_eq!(query("child")?, json!({"children":[]}));
    Ok(())
}
