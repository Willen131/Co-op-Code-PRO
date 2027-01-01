use coop_sqlite::backup::TakeoverOptions;
use coop_sqlite::owner_lock::{
    OwnerLockError, SqliteOwnerLock, is_state_dir_owned, probe_db_has_user_data,
};
use coop_sqlite::{SavepointUnit, SqliteError, SqliteKernel};
use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[path = "stress_fault_injection/takeover.rs"]
mod takeover;

struct TempFixture(PathBuf);

impl TempFixture {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!(
                "sqlite-stress-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn legacy_owner_excludes_other_connections_and_releases_on_drop() -> TestResult {
    let fixture = TempFixture::new("ownership")?;
    let dir = fixture.path();
    let path = dir.join("server-owner.sqlite");
    assert!(!is_state_dir_owned(dir));
    assert!(!path.try_exists()?);
    let guard = SqliteOwnerLock::acquire(dir)?;
    assert!(is_state_dir_owned(dir));
    fs::write(
        dir.join("server-runtime.json"),
        r#"{"pid":123,"port":4567,"serverVersion":"0.1.0"}"#,
    )?;
    assert!(matches!(
        SqliteOwnerLock::acquire(dir),
        Err(OwnerLockError::AlreadyOwned {
            lock_path,
            pid: Some(123),
            port: Some(4567),
            version: Some(version),
        }) if lock_path == path && version == "0.1.0"
    ));
    drop(guard);
    assert!(!is_state_dir_owned(dir));
    let legacy = Connection::open(&path)?;
    legacy.execute_batch("PRAGMA busy_timeout=0; BEGIN EXCLUSIVE")?;
    fs::write(dir.join("server-runtime.json"), "{")?;
    assert!(matches!(
        SqliteOwnerLock::acquire(dir),
        Err(OwnerLockError::AlreadyOwned {
            pid: None,
            port: None,
            version: None,
            ..
        })
    ));
    legacy.execute_batch("ROLLBACK")?;
    drop(SqliteOwnerLock::acquire(dir)?);
    Ok(())
}

#[test]
fn user_data_probe_leaves_missing_and_wal_databases_untouched() -> TestResult {
    let fixture = TempFixture::new("probe #100%")?;
    let dir = fixture.path();
    let path = dir.join("statev2.sqlite");
    assert!(!probe_db_has_user_data(dir));
    assert!(!path.try_exists()?);
    drop(Connection::open(&path)?);
    assert!(!probe_db_has_user_data(dir));
    for table in [
        "projection_projects",
        "orchestration_v2_projection_threads",
        "orchestration_events",
    ] {
        Connection::open(&path)?
            .execute_batch(&format!("PRAGMA journal_mode=WAL; CREATE TABLE {table}(n)"))?;
        assert!(!probe_db_has_user_data(dir));
        Connection::open(&path)?.execute_batch(&format!("INSERT INTO {table} VALUES(1)"))?;
        assert!(probe_db_has_user_data(dir));
        assert!(!dir.join("statev2.sqlite-shm").try_exists()?);
        assert!(!dir.join("statev2.sqlite-wal").try_exists()?);
        Connection::open(&path)?.execute_batch(&format!("DROP TABLE {table}"))?;
    }
    Ok(())
}

#[test]
fn compatible_takeover_fails_closed_on_quick_check_error() -> TestResult {
    let fixture = TempFixture::new("quick-check")?;
    let path = fixture.path().join("statev2.sqlite");
    SqliteKernel::open(&path)?.shutdown()?;
    Connection::open(&path)?.execute_batch(
        "CREATE TABLE broken(n);
         INSERT INTO broken VALUES(NULL);
         PRAGMA writable_schema=ON;
         UPDATE sqlite_schema SET sql='CREATE TABLE broken(n NOT NULL)' WHERE name='broken';",
    )?;
    let options = TakeoverOptions {
        large_db_bytes: path.metadata()?.len(),
    };
    let error = SqliteKernel::open_with_options(&path, options).err();
    assert!(
        matches!(&error, Some(SqliteError::BackupIntegrityFailed { reason }) if reason.contains("quick_check")),
        "unexpected takeover result: {error:?}"
    );
    assert!(
        !fixture
            .path()
            .join("statev2.sqlite.pre-rust.bak.manifest.json")
            .try_exists()?
    );
    assert!(
        !fixture
            .path()
            .join("statev2.sqlite.pre-rust.bak")
            .try_exists()?
    );
    Ok(())
}

#[test]
fn compatible_takeover_preserves_rows_and_only_adds_covering_indexes() -> TestResult {
    let fixture = TempFixture::new("compatible")?;
    let path = fixture.path().join("statev2.sqlite");
    SqliteKernel::open(&path)?.shutdown()?;
    Connection::open(&path)?.execute_batch(
        "DROP INDEX idx_scheduled_tasks_running;
         DROP TABLE projection_threads;
         INSERT INTO orchestration_events(event_id,aggregate_kind,stream_id,stream_version,
         event_type,occurred_at,actor_kind,payload_json,metadata_json)
         VALUES('legacy','thread','t',1,'event','now','server','{}','{}')",
    )?;
    let open = || SqliteKernel::open_with_options(&path, TakeoverOptions { large_db_bytes: 1 });
    let kernel = open()?;
    kernel.submit_write(|tx| {
        let objects: (bool, bool) = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='idx_scheduled_tasks_running'),
                    EXISTS(SELECT 1 FROM sqlite_schema WHERE name='projection_threads')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(objects, (false, false));
        assert_eq!(
            tx.query_row("SELECT event_id FROM orchestration_events", [], |r| r
                .get::<_, String>(0))?,
            "legacy"
        );
        Ok(())
    })?;
    assert_eq!(kernel.flush_deferred_indexes()?, 1);
    assert_eq!(kernel.deferred_indexes_remaining(), 0);
    kernel.read(|db| {
        let built: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='idx_scheduled_tasks_running')",
            [],
            |r| r.get(0),
        )?;
        assert!(built);
        Ok(())
    })?;
    let sidecar = fixture
        .path()
        .join("statev2.sqlite.pre-rust.bak.manifest.json");
    let backup = fixture.path().join("statev2.sqlite.pre-rust.bak");
    let bytes = fs::read(&sidecar)?;
    let manifest: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(manifest["mode"], "zero-copy-compatible");
    assert_eq!(manifest["ledger"].as_array().map(Vec::len), Some(108));
    assert_eq!(manifest["sequences"].as_object().map(|s| s.len()), Some(5));
    assert_eq!(manifest["sequences"]["orchestration_events"], 1);
    assert!(kernel.backup_receipt().is_none());
    assert!(!backup.try_exists()?);
    kernel.submit_write(|tx| Ok(tx.execute("UPDATE orchestration_events SET sequence=2", [])?))?;
    kernel.shutdown()?;
    open()?.shutdown()?;
    assert_eq!(fs::read(&sidecar)?, bytes);
    assert!(!backup.try_exists()?);
    Connection::open(&path)?.execute(
        "DELETE FROM effect_sql_migrations WHERE migration_id=108",
        [],
    )?;
    let upgraded = open()?;
    assert_eq!(
        upgraded.backup_receipt().map(|r| r.original().ledger.len()),
        Some(107)
    );
    assert!(backup.is_file());
    Ok(())
}

#[test]
fn pre_rust_online_backup_captures_dirty_wal_and_passes_integrity() -> TestResult {
    let fixture = TempFixture::new("backup")?;
    let db_path = fixture.path().join("statev2.sqlite");
    let source = Connection::open(&db_path)?;
    source.execute_batch(
        "PRAGMA journal_mode=WAL;
        PRAGMA wal_autocheckpoint=0;
        CREATE TABLE effect_sql_migrations (
            migration_id INTEGER PRIMARY KEY NOT NULL,
            created_at TEXT NOT NULL DEFAULT current_timestamp,
            name VARCHAR(255) NOT NULL
        );
        INSERT INTO effect_sql_migrations(migration_id, created_at, name) VALUES
            (1, '2026-01-01T00:00:00Z', 'OrchestrationEvents'),
            (2, '2026-01-01T00:00:01Z', 'OrchestrationCommandReceipts');
        CREATE TABLE orchestration_events (
            sequence INTEGER PRIMARY KEY AUTOINCREMENT,
            event_id TEXT NOT NULL UNIQUE,
            aggregate_kind TEXT NOT NULL,
            stream_id TEXT NOT NULL,
            stream_version INTEGER NOT NULL,
            event_type TEXT NOT NULL,
            occurred_at TEXT NOT NULL,
            command_id TEXT,
            causation_event_id TEXT,
            correlation_id TEXT,
            actor_kind TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            metadata_json TEXT NOT NULL
        );
        CREATE TABLE orchestration_command_receipts (
            command_id TEXT PRIMARY KEY,
            aggregate_kind TEXT NOT NULL,
            aggregate_id TEXT NOT NULL,
            accepted_at TEXT NOT NULL,
            result_sequence INTEGER NOT NULL,
            status TEXT NOT NULL,
            error TEXT
        );",
    )?;
    // Checkpoint base schema first, then write dirty uncheckpointed WAL frames.
    source.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    source.execute_batch(
        "INSERT INTO orchestration_events (
            event_id, aggregate_kind, stream_id, stream_version, event_type,
            occurred_at, actor_kind, payload_json, metadata_json
        ) VALUES
            ('wal-dirty-1', 'thread', 't-wal', 0, 'thread.created', '2026-01-02T00:00:00Z', 'server', '{\"k\":1}', '{}'),
            ('wal-dirty-2', 'thread', 't-wal', 1, 'turn.started', '2026-01-02T00:00:01Z', 'server', '{\"k\":2}', '{}');
        INSERT INTO orchestration_command_receipts (
            command_id, aggregate_kind, aggregate_id, accepted_at, result_sequence, status, error
        ) VALUES ('cmd-wal-1', 'thread', 't-wal', '2026-01-02T00:00:01Z', 2, 'accepted', NULL);",
    )?;

    let wal_path = fixture.path().join("statev2.sqlite-wal");
    assert!(
        wal_path.metadata()?.len() > 32,
        "expected uncheckpointed WAL frames before Rust takeover"
    );

    let kernel = SqliteKernel::open(&db_path)?;
    drop(source);

    let expected_bak = fixture.path().join("statev2.sqlite.pre-rust.bak");
    assert!(expected_bak.try_exists()?, "missing automatic .pre-rust.bak");
    let receipt = kernel
        .backup_receipt()
        .ok_or("missing PreRustBackupReceipt after takeover")?;
    assert_eq!(receipt.destination(), expected_bak.as_path());
    assert_eq!(receipt.original().ledger.len(), 2);
    assert_eq!(receipt.original().sequences["orchestration_events"], 2);
    assert_eq!(
        receipt.original().sequences["orchestration_command_receipts"],
        2
    );

    let bak_conn = Connection::open_with_flags(&expected_bak, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let integrity: Vec<String> = bak_conn
        .prepare("PRAGMA integrity_check")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(integrity, vec!["ok"]);
    let fk_violations: i64 =
        bak_conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })?;
    assert_eq!(fk_violations, 0);

    let bak_events: Vec<(i64, String)> = bak_conn
        .prepare("SELECT sequence, event_id FROM orchestration_events ORDER BY sequence")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        bak_events,
        vec![
            (1, "wal-dirty-1".to_owned()),
            (2, "wal-dirty-2".to_owned()),
        ]
    );
    let bak_migrations: i64 =
        bak_conn.query_row("SELECT count(*) FROM effect_sql_migrations", [], |r| {
            r.get(0)
        })?;
    assert_eq!(bak_migrations, 2);

    let live_migrations: i64 = kernel.read(|db| {
        Ok(db.query_row("SELECT count(*) FROM effect_sql_migrations", [], |r| {
            r.get(0)
        })?)
    })?;
    assert_eq!(live_migrations, 108);
    kernel.shutdown()?;
    Ok(())
}

#[test]
fn concurrent_writers_and_reader_pool_no_busy_monotonic_sequences_and_triggers() -> TestResult {
    const WRITERS: usize = 16;
    const READERS: usize = 16;
    const WRITES_PER_WRITER: usize = 25;
    const READS_PER_READER: usize = 40;
    const TOTAL_WRITES: usize = WRITERS * WRITES_PER_WRITER;

    let fixture = TempFixture::new("concurrent")?;
    let db_path = fixture.path().join("statev2.sqlite");
    let kernel = Arc::new(SqliteKernel::open(&db_path)?);

    kernel.submit_write(|tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_runs (
                run_id, thread_id, ordinal, provider, status, requested_at, payload_json
            ) VALUES ('run-stress', 'thread-stress', 1, 'test', 'running', '2026-01-01T00:00:00Z', '{}')",
            [],
        )?;
        Ok(())
    })?;

    let barrier = Arc::new(Barrier::new(WRITERS + READERS));
    let mut writer_handles = Vec::with_capacity(WRITERS);
    let mut reader_handles = Vec::with_capacity(READERS);

    for w in 0..WRITERS {
        let kernel = Arc::clone(&kernel);
        let barrier = Arc::clone(&barrier);
        writer_handles.push(std::thread::spawn(move || -> Result<Vec<i64>, SqliteError> {
            barrier.wait();
            let mut seqs = Vec::with_capacity(WRITES_PER_WRITER);
            for i in 0..WRITES_PER_WRITER {
                let event_id = format!("evt-{w}-{i}");
                let item_id = format!("item-{w}-{i}");
                let ordinal = (w * WRITES_PER_WRITER + i) as i64;
                let seq = kernel.submit_write(move |tx| {
                    tx.execute(
                        "INSERT INTO orchestration_v2_events (
                            event_id, thread_id, run_id, event_type, occurred_at, payload_json
                        ) VALUES (?1, 'thread-stress', 'run-stress', 'turn.item', '2026-01-01T00:00:00Z', '{}')",
                        [&event_id],
                    )?;
                    let seq = tx.last_insert_rowid();
                    tx.execute(
                        "INSERT INTO orchestration_v2_projection_turn_items (
                            turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json
                        ) VALUES (?1, 'thread-stress', 'run-stress', ?2, 'message', 'done', '2026-01-01T00:00:00Z', '{}')",
                        (&item_id, ordinal),
                    )?;
                    Ok(seq)
                })?;
                if let Some(&prev) = seqs.last() {
                    assert!(seq > prev, "non-monotonic writer sequence: {seq} <= {prev}");
                }
                seqs.push(seq);
            }
            Ok(seqs)
        }));
    }

    for _ in 0..READERS {
        let kernel = Arc::clone(&kernel);
        let barrier = Arc::clone(&barrier);
        reader_handles.push(std::thread::spawn(move || -> Result<usize, SqliteError> {
            barrier.wait();
            let mut last_seq = 0_i64;
            for _ in 0..READS_PER_READER {
                let (max_seq, event_count, trigger_count) = kernel.read(|db| {
                    let max_seq: i64 = db.query_row(
                        "SELECT coalesce(max(sequence), 0) FROM orchestration_v2_events",
                        [],
                        |r| r.get(0),
                    )?;
                    let event_count: i64 = db.query_row(
                        "SELECT count(*) FROM orchestration_v2_events",
                        [],
                        |r| r.get(0),
                    )?;
                    let trigger_count: i64 = db.query_row(
                        "SELECT coalesce(sum(item_count), 0) FROM orchestration_v2_projection_thread_item_counts",
                        [],
                        |r| r.get(0),
                    )?;
                    Ok((max_seq, event_count, trigger_count))
                })?;
                assert!(
                    max_seq >= last_seq,
                    "reader observed sequence regression: {max_seq} < {last_seq}"
                );
                assert_eq!(
                    event_count, trigger_count,
                    "snapshot mismatch between events and trigger item_count"
                );
                last_seq = max_seq;
            }
            Ok(READS_PER_READER)
        }));
    }

    let mut all_seqs = BTreeSet::new();
    for handle in writer_handles {
        let seqs = handle
            .join()
            .map_err(|_| "writer thread panicked")??;
        for seq in seqs {
            assert!(all_seqs.insert(seq), "duplicate sequence number {seq}");
        }
    }
    for handle in reader_handles {
        let completed = handle
            .join()
            .map_err(|_| "reader thread panicked")??;
        assert_eq!(completed, READS_PER_READER);
    }

    assert_eq!(all_seqs.len(), TOTAL_WRITES);
    assert_eq!(all_seqs.first().copied(), Some(1));
    assert_eq!(all_seqs.last().copied(), Some(TOTAL_WRITES as i64));

    let (final_events, final_trigger_count): (i64, i64) = kernel.read(|db| {
        let events = db.query_row(
            "SELECT count(*) FROM orchestration_v2_events",
            [],
            |r| r.get(0),
        )?;
        let count = db.query_row(
            "SELECT item_count FROM orchestration_v2_projection_thread_item_counts WHERE thread_id='thread-stress'",
            [],
            |r| r.get(0),
        )?;
        Ok((events, count))
    })?;
    assert_eq!(final_events, TOTAL_WRITES as i64);
    assert_eq!(final_trigger_count, TOTAL_WRITES as i64);

    kernel.shutdown()?;
    Ok(())
}

#[test]
fn savepoint_batch_isolates_unit_3_fault_and_commits_siblings_durably() -> TestResult {
    let fixture = TempFixture::new("savepoint")?;
    let db_path = fixture.path().join("statev2.sqlite");
    let kernel = SqliteKernel::open(&db_path)?;

    kernel.submit_write(|tx| {
        tx.execute_batch(
            "CREATE TABLE fault_units (
                unit_id INTEGER PRIMARY KEY,
                payload TEXT NOT NULL
            )",
        )?;
        Ok(())
    })?;

    let units: Vec<SavepointUnit> = (1..=5_i64)
        .map(|id| -> SavepointUnit {
            Box::new(move |sp| {
                sp.execute(
                    "INSERT INTO fault_units(unit_id, payload) VALUES (?1, ?2)",
                    (id, format!("unit-{id}")),
                )?;
                if id == 3 {
                    return Err(SqliteError::WriteRejected {
                        reason: "injected fault on unit #3".into(),
                    });
                }
                Ok(())
            })
        })
        .collect();

    let outcomes = kernel.submit_savepoint_batch(units)?;
    assert_eq!(outcomes.len(), 5);
    assert!(outcomes[0].is_ok());
    assert!(outcomes[1].is_ok());
    assert!(matches!(
        &outcomes[2],
        Err(SqliteError::WriteRejected { reason }) if reason == "injected fault on unit #3"
    ));
    assert!(outcomes[3].is_ok());
    assert!(outcomes[4].is_ok());

    let live_ids: Vec<i64> = kernel.read(|db| {
        let mut stmt = db.prepare("SELECT unit_id FROM fault_units ORDER BY unit_id")?;
        Ok(stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    })?;
    assert_eq!(live_ids, vec![1, 2, 4, 5]);

    kernel.shutdown()?;

    let reopened = SqliteKernel::open(&db_path)?;
    let durable_ids: Vec<i64> = reopened.read(|db| {
        let mut stmt = db.prepare("SELECT unit_id FROM fault_units ORDER BY unit_id")?;
        Ok(stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    })?;
    assert_eq!(durable_ids, vec![1, 2, 4, 5]);
    reopened.shutdown()?;
    Ok(())
}
