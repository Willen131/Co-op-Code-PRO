use super::*;
use serde_json::json;
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fixture(run: impl FnOnce(&Path, &StorageRpc) -> TestResult) -> TestResult {
    let home = std::env::temp_dir().join(format!("coop-storage-{}", crate::auth::random_hex(12)));
    fs::create_dir(&home)?;
    fs::create_dir(home.join("userdata"))?;
    let db = Arc::new(SqliteKernel::open(&home.join("userdata/statev2.sqlite"))?);
    let result = run(&home, &StorageRpc::new(home.clone(), db.clone()));
    db.shutdown()?;
    fs::remove_dir_all(home)?;
    result
}

fn unary(rpc: &StorageRpc, method: &str, payload: Value) -> Result<Value, GatewayError> {
    let WsRpcOutcome::Unary(value) = rpc.dispatch(method, &payload)? else {
        panic!("expected unary response");
    };
    Ok(value)
}

#[test]
fn cargo_targets_clear_preserves_live_slots_and_reuses_lock_files() -> TestResult {
    fixture(|home, rpc| {
        let pool = home.join("caches/cargo-targets").join("b".repeat(64));
        let active = pool.join("slot-0");
        let idle = pool.join("slot-1");
        let other = pool.join("slot-4");
        let unknown = pool.join("slot-2");
        fs::create_dir_all(&unknown)?;
        fs::write(unknown.join("user"), b"untouched")?;
        for dir in [&active, &idle, &other] {
            fs::create_dir_all(dir.join("debug/deps"))?;
            fs::write(dir.join(".slot.lock"), b"")?;
            fs::write(dir.join("debug/deps/executable"), b"data")?;
        }
        fs::hard_link(idle.join("debug/deps/executable"), idle.join("debug/executable"))?;
        let lock = fs::File::open(active.join(".slot.lock"))?;
        lock.try_lock().map_err(std::io::Error::from)?;
        let list = unary(rpc, "server.listCaches", json!({}))?;
        let item = list.as_array().and_then(|a| a.iter().find(|v| v["id"] == "cargoTargets"))
            .ok_or("missing Cargo targets")?;
        assert_eq!(item["bytes"], 12);
        let clear = |preview| unary(rpc, "server.clearCache", json!({"id":"cargoTargets","dryRun":preview}));
        assert_eq!(clear(true)?["bytes"], 8);
        assert!(idle.join("debug/executable").is_file());
        assert_eq!(clear(false)?["bytes"], 4);
        assert!(!idle.join("debug").exists());
        assert!(idle.join(".slot.lock").is_file());
        assert!(active.join("debug/deps/executable").is_file());
        drop(lock);
        assert_eq!(clear(false)?["bytes"], 0);
        assert!(active.join(".slot.lock").is_file());
        assert!(other.join("debug/deps/executable").is_file());
        assert!(unknown.join("user").is_file());
        Ok(())
    })
}

#[test]
fn caches_measure_only_owned_files_and_never_clear_scratch() -> TestResult {
    fixture(|home, rpc| {
        fs::create_dir_all(home.join("scratch/session"))?;
        fs::write(home.join("scratch/session/source"), b"code")?;
        let dir = home.join("caches/pull-requests");
        fs::create_dir_all(&dir)?;
        let key = format!("pr-v2%3A{}", "a".repeat(64));
        fs::write(dir.join(&key), b"price")?;
        fs::write(dir.join("unrelated"), b"keep")?;
        let list = unary(rpc, "server.listCaches", json!({}))?;
        assert_eq!(list[0]["bytes"], 0);
        assert_eq!(list[1]["bytes"], 5);
        assert_eq!(list[2]["directoryAvailable"], false);
        assert_eq!(list[4]["bytes"], 4);
        for id in ["scratchSessions", "../userdata"] {
            assert!(
                rpc.dispatch("server.clearCache", &json!({"id":id}))
                    .is_err()
            );
        }
        let cleared = unary(rpc, "server.clearCache", json!({"id":"pullRequests"}))?;
        assert_eq!(cleared["bytes"], 0);
        assert!(!dir.join(key).exists());
        assert!(dir.join("unrelated").exists());
        assert!(home.join("scratch/session/source").exists());
        for (id, relative) in [
            ("modelPrices", "userdata/usage-model-rates.json".to_owned()),
            (
                "registryIndex",
                "caches/acp-registry/registry.json".to_owned(),
            ),
            (
                "appIcons",
                format!("caches/native-app-icons/{}-48.png", "b".repeat(64)),
            ),
        ] {
            let file = home.join(relative);
            fs::create_dir_all(file.parent().ok_or("missing parent")?)?;
            fs::write(&file, b"data")?;
            let preview = unary(rpc, "server.clearCache", json!({"id":id,"dryRun":true}))?;
            assert_eq!(preview["bytes"], 4);
            assert!(file.exists());
            let actual = unary(rpc, "server.clearCache", json!({"id":id}))?;
            assert_eq!(actual["bytes"], 0);
            assert!(!file.exists());
        }
        Ok(())
    })
}

fn expired(path: &Path) -> TestResult {
    fs::write(path, b"old")?;
    fs::File::options()
        .write(true)
        .open(path)?
        .set_modified(SystemTime::now() - Duration::from_secs(172800))?;
    Ok(())
}

#[test]
fn preview_then_cleanup_publishes_only_actual_deletions_and_keeps_history() -> TestResult {
    fixture(|home, rpc| {
        let data = home.join("userdata");
        fs::write(
            data.join("settings.json"),
            r#"{"storageCleanup":{"logsAfterDays":1,"browserArtifactsAfterDays":1,"worktreeOnDelete":true}}"#,
        )?;
        let logs = data.join("logs");
        let browser = data.join("browser-artifacts");
        fs::create_dir_all(logs.join("terminals"))?;
        fs::create_dir(&browser)?;
        let screenshot = browser.join("browser-screenshot-site-mfo0zhsf-abcdef12.png");
        let rotated = logs.join("server.trace.ndjson.1");
        expired(&screenshot)?;
        expired(&rotated)?;
        let kept = [
            logs.join("server.log"),
            logs.join("terminals/history.log.1"),
            browser.join("unknown.png"),
        ];
        for file in &kept {
            expired(file)?;
        }
        fs::write(logs.join("server.log.2"), b"fresh")?;
        let subscribe = || rpc.dispatch("server.getStorageCleanupReport", &json!({}));
        let WsRpcOutcome::LiveStream {
            initial_chunks,
            mut rx,
            ..
        } = subscribe()?
        else {
            panic!()
        };
        assert_eq!(initial_chunks, [Value::Null]);
        let preview = unary(rpc, "server.runStorageCleanup", json!({"dryRun":true}))?;
        assert_eq!(preview["bytesFreed"], 0);
        assert!(preview["entries"]
            .as_array()
            .is_some_and(|e| e.iter().any(|x| x["files"] == 1)));
        assert!(rotated.exists() && screenshot.exists());
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        let report = unary(rpc, "server.runStorageCleanup", json!({}))?;
        assert_eq!(report["counts"], json!({"removed":2,"kept":1,"failed":0}));
        assert!(report["entries"]
            .as_array()
            .is_some_and(|e| e.iter().any(|x| x["kind"] == "worktree" && x["outcome"] == "kept")));
        assert_eq!(report["bytesFreed"], 6);
        assert!(!rotated.exists() && !screenshot.exists());
        assert!(kept.iter().all(|file| file.exists()) && logs.join("server.log.2").exists());
        assert_eq!(rx.try_recv()?, report);
        let WsRpcOutcome::LiveStream { initial_chunks, .. } = subscribe()? else {
            panic!()
        };
        assert_eq!(initial_chunks, [report]);
        Ok(())
    })
}

#[test]
fn invalid_policy_and_linked_files_fail_closed() -> TestResult {
    fixture(|home, rpc| {
        let settings = home.join("userdata/settings.json");
        let logs = home.join("userdata/logs");
        fs::create_dir(&logs)?;
        let source = home.join("work.txt");
        expired(&source)?;
        let linked = logs.join("server.log.1");
        fs::hard_link(&source, &linked)?;
        fs::write(&settings, r#"{"storageCleanup":{"logsAfterDays":0}}"#)?;
        assert!(
            rpc.dispatch("server.runStorageCleanup", &json!({}))
                .is_err()
        );
        fs::write(&settings, r#"{"storageCleanup":{"logsAfterDays":1}}"#)?;
        for payload in [json!({"dryRun":"true"}), json!({"preview":true})] {
            assert!(rpc.dispatch("server.runStorageCleanup", &payload).is_err());
        }
        let report = unary(rpc, "server.runStorageCleanup", json!({}))?;
        assert_eq!(report["counts"]["failed"], 1);
        assert_eq!(report["bytesFreed"], 0);
        assert!(linked.exists() && source.exists());
        Ok(())
    })
}

#[cfg(windows)]
#[test]
fn active_cache_writer_blocks_preview_and_removal() -> TestResult {
    fixture(|home, rpc| {
        let cache = home.join("userdata/usage-model-rates.json");
        let writer = fs::File::create(&cache)?;
        for dry_run in [true, false] {
            assert!(
                rpc.dispatch(
                    "server.clearCache",
                    &json!({"id":"modelPrices","dryRun":dry_run})
                )
                .is_err()
            );
        }
        drop(writer);
        assert!(cache.exists());
        Ok(())
    })
}

#[test]
fn sqlite_status_reports_and_reclaims_free_pages_online() -> TestResult {
    fixture(|_, rpc| {
        let WsRpcOutcome::LiveStream {
            initial_chunks,
            mut rx,
            ..
        } = rpc.dispatch("server.getDatabaseStorage", &json!({}))?
        else {
            panic!()
        };
        assert!(
            initial_chunks[0]["databaseBytes"]
                .as_u64()
                .is_some_and(|n| n > 0)
        );
        assert_eq!(initial_chunks[0]["canReclaim"], false);
        rpc.sqlite.submit_write(|tx| {
            tx.execute_batch("CREATE TABLE storage_test(data BLOB); INSERT INTO storage_test VALUES(zeroblob(524288));")?;
            Ok(())
        })?;
        let WsRpcOutcome::LiveStream {
            initial_chunks: refreshed,
            ..
        } = rpc.dispatch("server.getDatabaseStorage", &json!({}))?
        else {
            panic!()
        };
        assert!(
            refreshed[0]["databaseBytes"].as_u64() > initial_chunks[0]["databaseBytes"].as_u64()
        );
        assert_eq!(rx.try_recv()?, refreshed[0]);
        assert!(
            rpc.dispatch("server.reclaimDatabaseSpace", &json!({}))
                .is_err()
        );
        rpc.sqlite.submit_write(|tx| {
            tx.execute_batch("DROP TABLE storage_test")?;
            Ok(())
        })?;
        let before = database_status(&rpc.home, &rpc.sqlite)?;
        assert_eq!(before["canReclaim"], true);
        assert_eq!(before["incrementalVacuumEnabled"], true);
        unary(rpc, "server.reclaimDatabaseSpace", json!({}))?;
        let reclaimed = rx.try_recv()?;
        assert!(reclaimed["databaseBytes"].as_u64() < before["databaseBytes"].as_u64());
        assert_eq!(reclaimed["reclaimableBytes"], 0);
        assert_eq!(reclaimed["canReclaim"], false);
        Ok(())
    })
}
