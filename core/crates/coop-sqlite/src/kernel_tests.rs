use crate::{
    SqliteError, SqliteKernel,
    migrations::{self, Schema},
};
use rusqlite::Connection;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self, SqliteError> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let dir = std::env::temp_dir().join(format!(
                "coop-sqlite-kernel-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(any(unix, windows))]
#[test]
fn rejects_dangling_database_and_sidecar_links_before_open() -> Result<(), SqliteError> {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;

    for suffix in ["", "-wal", "-shm"] {
        let dir = Fixture::new()?;
        let path = dir.0.join("statev2.sqlite");
        let link = dir.0.join(format!("statev2.sqlite{suffix}"));
        let before = if suffix.is_empty() {
            None
        } else {
            Connection::open(&path)?.execute_batch("CREATE TABLE preserved(n)")?;
            Some(fs::read(&path)?)
        };
        if let Err(error) = symlink("missing.sqlite", &link) {
            #[cfg(windows)]
            if error.raw_os_error() == Some(1314) {
                // Windows requires Developer Mode or the symbolic link privilege.
                return Ok(());
            }
            return Err(error.into());
        }
        assert!(matches!(
            SqliteKernel::open(&path),
            Err(SqliteError::CorruptDatabase { recovery_hint, .. })
                if recovery_hint.contains("Dangling symlink")
        ));
        assert_eq!(fs::read_link(&link)?, PathBuf::from("missing.sqlite"));
        assert!(!dir.0.join("missing.sqlite").try_exists()?);
        if let Some(bytes) = before {
            assert_eq!(fs::read(&path)?, bytes);
        }
        assert!(!dir.0.join("statev2.sqlite.rust.lock").try_exists()?);
        assert!(!dir.0.join("statev2.sqlite.pre-rust.bak").try_exists()?);
    }
    Ok(())
}

#[test]
fn preserves_orphan_wal_before_legacy_import_or_takeover() -> Result<(), SqliteError> {
    let dir = Fixture::new()?;
    let path = dir.0.join("statev2.sqlite");
    let wal = dir.0.join("statev2.sqlite-wal");
    let shm = dir.0.join("statev2.sqlite-shm");
    let legacy = Connection::open(dir.0.join("state.sqlite"))?;
    legacy.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE preserved(n); INSERT INTO preserved VALUES(7)",
    )?;
    let frames = fs::read(dir.0.join("state.sqlite-wal"))?;
    assert!(frames.len() > 32);
    fs::write(&shm, b"preserve shm")?;
    for empty_main in [false, true] {
        if empty_main {
            fs::write(&path, b"")?;
        }
        for bytes in [frames.as_slice(), &frames[..1]] {
            fs::write(&wal, bytes)?;
            assert!(matches!(
                SqliteKernel::open(&path),
                Err(SqliteError::CorruptDatabase { sqlite_code, recovery_hint })
                    if sqlite_code == rusqlite::ffi::SQLITE_CORRUPT
                        && recovery_hint.contains("WAL") && recovery_hint.contains("backup")
            ));
            assert_eq!(path.try_exists()?, empty_main);
            if empty_main {
                assert_eq!(path.metadata()?.len(), 0);
            }
            assert_eq!(fs::read(&wal)?, bytes);
            assert_eq!(fs::read(&shm)?, b"preserve shm");
            assert!(!dir.0.join("statev2.sqlite.rust.lock").try_exists()?);
            assert!(!dir.0.join("statev2.sqlite.pre-rust.bak").try_exists()?);
        }
    }
    Ok(())
}

#[test]
fn empty_wal_allows_initialization_and_schema_statistics() -> Result<(), SqliteError> {
    for empty_main in [false, true] {
        let dir = Fixture::new()?;
        let path = dir.0.join("statev2.sqlite");
        if empty_main {
            fs::write(&path, b"")?;
        }
        fs::write(dir.0.join("statev2.sqlite-wal"), b"")?;
        let kernel = SqliteKernel::open(&path)?;
        assert_eq!(
            kernel.read(migrations::history)?.len(),
            crate::BASELINE_108_MIGRATIONS.len()
        );
        assert!(kernel.read(|db| Ok(db.table_exists("sqlite_stat1")?))?);
        kernel.shutdown()?;
    }
    Ok(())
}

#[test]
fn imports_only_missing_target_and_preserves_snapshot() -> Result<(), SqliteError> {
    let dir = Fixture::new()?;
    let path = dir.0.join("statev2.sqlite");
    let old = dir.0.join("state.sqlite");
    let source = Connection::open(&old)?;
    source.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE legacy(n); INSERT INTO legacy VALUES(42)",
    )?;
    let main = fs::read(&old)?;
    let wal = dir.0.join("state.sqlite-wal");
    let frames = fs::read(&wal)?;
    assert!(frames.len() > 32);
    let blocked = dir.0.join("statev2.sqlite.pre-rust.bak");
    fs::create_dir(&blocked)?;
    assert!(SqliteKernel::open(&path).is_err());
    assert!(path.is_file());
    assert_eq!(fs::read(&old)?, main);
    assert_eq!(fs::read(&wal)?, frames);
    fs::remove_dir(blocked)?;
    source.execute("UPDATE legacy SET n=43", [])?;
    let updated_frames = fs::read(&wal)?;
    let kernel = SqliteKernel::open(&path)?;
    assert_eq!(fs::read(&old)?, main);
    assert_eq!(fs::read(wal)?, updated_frames);
    assert!(matches!(
        SqliteKernel::open(&path),
        Err(SqliteError::ServerOwnsDatabase { .. })
    ));
    let backup = kernel.backup_receipt().ok_or(SqliteError::Busy)?.clone();
    assert!(backup.original().ledger.is_empty());
    kernel.submit_write(|tx| Ok(tx.execute("UPDATE legacy SET n=9", [])?))?;
    kernel.shutdown()?;
    assert!(matches!(
        kernel.read(|_| Ok(())),
        Err(SqliteError::ShuttingDown)
    ));
    let reopened = SqliteKernel::open(&path)?;
    assert_eq!(reopened.backup_receipt(), Some(&backup));
    let value =
        |db: &Connection| Ok(db.query_row("SELECT n FROM legacy", [], |r| r.get::<_, i64>(0))?);
    assert_eq!(reopened.read(value)?, 9);
    assert_eq!(value(&source)?, 43);
    assert_eq!(value(&Connection::open(backup.destination())?)?, 42);
    Ok(())
}

#[test]
fn imports_v1_project_and_thread_with_original_ids_and_nulls() -> Result<(), SqliteError> {
    let dir = Fixture::new()?;
    let old = dir.0.join("state.sqlite");
    let path = dir.0.join("statev2.sqlite");
    let source = Connection::open(&old)?;
    source.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE effect_sql_migrations(migration_id INTEGER PRIMARY KEY,
            name TEXT NOT NULL, created_at DATETIME NOT NULL DEFAULT current_timestamp)",
    )?;
    for &(id, name) in &crate::BASELINE_108_MIGRATIONS[..5] {
        source.execute(
            "INSERT INTO effect_sql_migrations(migration_id,name) VALUES(?1,?2)",
            (id, name),
        )?;
        for line in include_str!("migrations/legacy.sql")
            .lines()
            .filter(|line| line.starts_with(&format!("/* {id} */")))
        {
            source.execute_batch(line)?;
        }
    }
    source.execute_batch(
        "INSERT INTO projection_projects VALUES('p','project','/repo',NULL,'[]','now','now',NULL);
         INSERT INTO projection_threads VALUES('t','p','thread','model',NULL,NULL,NULL,'now','now',NULL)",
    )?;
    let kernel = SqliteKernel::open(&path)?;
    let ledger = kernel.read(migrations::history)?;
    assert_eq!(ledger.len(), 108);
    assert_eq!(ledger[..5], migrations::history(&source)?);
    kernel.read(|db| {
        let count: i64 = db.query_row(
            "SELECT count(*) FROM projection_projects JOIN projection_threads USING(project_id)
             WHERE project_id='p' AND thread_id='t' AND branch IS NULL AND worktree_path IS NULL",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 1);
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        assert_eq!(
            db.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, i64>(0))?,
            2
        );
        Ok(())
    })?;
    kernel.shutdown()
}

#[test]
fn retries_failed_import_without_publishing_an_invalid_target() -> Result<(), SqliteError> {
    let dir = Fixture::new()?;
    let old = dir.0.join("state.sqlite");
    let path = dir.0.join("statev2.sqlite");
    fs::write(&old, b"broken sqlite file")?;
    let other = SqliteKernel::open(&dir.0.join("other.sqlite"))?;
    other.shutdown()?;
    assert!(SqliteKernel::open(&path).is_err());
    assert!(!path.exists());
    assert_eq!(fs::read(&old)?, b"broken sqlite file");
    fs::remove_file(&old)?;
    let source = Connection::open(&old)?;
    source.execute_batch(
        "CREATE TABLE effect_sql_migrations(migration_id INTEGER PRIMARY KEY, name TEXT);
         INSERT INTO effect_sql_migrations VALUES(1,'unknown')",
    )?;
    assert!(SqliteKernel::open(&path).is_err());
    assert!(!path.exists());
    source.execute_batch(
        "PRAGMA journal_mode=WAL; DROP TABLE effect_sql_migrations; CREATE TABLE preserved(id)",
    )?;
    drop(source);
    assert!(!dir.0.join("state.sqlite-wal").exists());
    let mut permissions = old.metadata()?.permissions();
    let original = permissions.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&old, permissions)?;
    let before = fs::read(&old)?;
    let result = SqliteKernel::open(&path);
    fs::set_permissions(&old, original)?;
    let kernel = result?;
    assert_eq!(before, fs::read(old)?);
    assert!(!dir.0.join("state.sqlite-wal").exists());
    assert!(!dir.0.join("state.sqlite-shm").exists());
    assert!(kernel.read(|db| Ok(db.prepare("SELECT id FROM preserved").is_ok()))?);
    kernel.shutdown()
}

#[test]
fn pins_reads_and_reports_deferred_commit_failure() -> Result<(), SqliteError> {
    let dir = Fixture::new()?;
    let kernel = SqliteKernel::open(&dir.0.join("statev2.sqlite"))?;
    kernel.submit_write(|tx| {
        Ok(tx.execute_batch(
            "CREATE TABLE parent(n INTEGER PRIMARY KEY);
         CREATE TABLE child(n REFERENCES parent(n) DEFERRABLE INITIALLY DEFERRED);",
        )?)
    })?;
    let failed = kernel.submit_savepoint_batch(vec![
        Box::new(|sp| Ok(sp.execute_batch("INSERT INTO parent VALUES(1)")?)),
        Box::new(|sp| Ok(sp.execute_batch("INSERT INTO child VALUES(2)")?)),
    ]);
    assert!(matches!(failed, Err(SqliteError::QueryFailed { .. })));
    kernel.read(|db| {
        assert!(db.execute_batch("INSERT INTO parent VALUES(0)").is_err());
        kernel.submit_write(|tx| Ok(tx.execute_batch("INSERT INTO parent VALUES(3)")?))?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM parent", [], |r| r.get::<_, i64>(0))?,
            0
        );
        Ok(())
    })?;
    assert_eq!(
        kernel.read(|db| Ok(db.query_row("SELECT n FROM parent", [], |r| r.get::<_, i64>(0))?))?,
        3
    );
    Ok(())
}

#[test]
fn preview_preserves_timestamps_and_rejects_future_drift() -> Result<(), SqliteError> {
    let mut db = Connection::open_in_memory()?;
    db.execute_batch("CREATE TABLE effect_sql_migrations(
        migration_id integer PRIMARY KEY NOT NULL, created_at datetime NOT NULL DEFAULT current_timestamp,
        name VARCHAR(255) NOT NULL, extra TEXT)")?;
    for &(id, name) in &crate::BASELINE_108_MIGRATIONS[..53] {
        db.execute(
            "INSERT INTO effect_sql_migrations(migration_id,name) VALUES(?1,?2)",
            (id, name),
        )?;
    }
    db.execute_batch("INSERT INTO effect_sql_migrations VALUES
        (54,'preview','OrchestrationV2','keep'), (55,'next','RemoveRedundantProjectionIndexes','keep')")?;
    migrations::apply(&mut db, false)?;
    let history = migrations::history(&db)?;
    assert_eq!(history.len(), 108);
    assert_eq!(history[54].created_at, "preview");
    assert_eq!(history[55].created_at, "next");
    assert_eq!(crate::validate_migration_ledger(&history)?, None);
    db.execute_batch("UPDATE effect_sql_migrations SET name='wrong' WHERE migration_id=88")?;
    assert!(matches!(
        migrations::apply(&mut db, false),
        Err(SqliteError::BadMigrationState {
            migration_id: 88,
            ..
        })
    ));
    Ok(())
}

#[test]
fn schema_search_and_counts_follow_writes() -> Result<(), SqliteError> {
    let mut db = Connection::open_in_memory()?;
    migrations::apply(&mut db, false)?;
    let scalar = |sql| db.query_row(sql, [], |row| row.get::<_, i64>(0));
    assert_eq!(
        scalar("SELECT count(*) FROM sqlite_schema WHERE type='trigger'")?,
        11
    );
    assert_eq!(
        scalar("SELECT count(*) FROM sqlite_schema WHERE type='index' AND sql IS NOT NULL")?,
        160
    );
    let plan: String = db.query_row(
        "EXPLAIN QUERY PLAN SELECT child_thread_id FROM orchestration_v2_projection_subagents
         WHERE origin='app_owned' AND status IN ('pending','starting','running','waiting')",
        [],
        |row| row.get(3),
    )?;
    assert!(plan.contains("idx_v2_active_child_writers"), "{plan}");
    db.execute_batch(
        r#"INSERT INTO orchestration_v2_projection_messages
        (message_id,thread_id,role,streaming,created_at,updated_at,payload_json)
        VALUES ('m','t','assistant',1,'a','b','{"text":"pineapple"}');
        INSERT INTO orchestration_v2_projection_turn_items
        (turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
        VALUES ('i','t','r',0,'dynamic_tool','done','b','{}')"#,
    )?;
    let search = "SELECT count(*) FROM orchestration_v2_message_search WHERE orchestration_v2_message_search MATCH 'apple'";
    let counts =
        "SELECT coalesce(sum(item_count),0) FROM orchestration_v2_projection_thread_item_counts";
    assert_eq!((scalar(search)?, scalar(counts)?), (0, 0));
    db.execute_batch("UPDATE orchestration_v2_projection_messages SET streaming=0;
        INSERT INTO orchestration_v2_projection_runs
        (run_id,thread_id,ordinal,provider,status,requested_at,payload_json) VALUES('r','t',1,'test','done','b','{}')")?;
    assert_eq!((scalar(search)?, scalar(counts)?), (1, 1));
    db.execute_batch(
        "DELETE FROM orchestration_v2_projection_messages;
        DELETE FROM orchestration_v2_projection_runs",
    )?;
    assert_eq!((scalar(search)?, scalar(counts)?), (0, 0));
    Ok(())
}

#[test]
fn backs_up_dirty_wal_before_upgrading_v1_history() -> Result<(), SqliteError> {
    let dir = Fixture::new()?;
    let path = dir.0.join("statev2.sqlite");
    let source = Connection::open(&path)?;
    source.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
        CREATE TABLE effect_sql_migrations(migration_id INTEGER PRIMARY KEY,name TEXT NOT NULL);
        INSERT INTO effect_sql_migrations VALUES(1,'OrchestrationEvents')",
    )?;
    for line in include_str!("migrations/legacy.sql")
        .lines()
        .filter(|line| line.starts_with("/* 1 */"))
    {
        source.execute_batch(line)?;
    }
    source.execute_batch(
        "INSERT INTO orchestration_events(event_id,aggregate_kind,stream_id,
        stream_version,event_type,occurred_at,actor_kind,payload_json,metadata_json)
        VALUES('dirty','thread','t',0,'example','now','server','{}','{}')",
    )?;
    assert!(dir.0.join("statev2.sqlite-wal").metadata()?.len() > 32);
    let kernel = SqliteKernel::open(&path)?;
    let receipt = kernel.backup_receipt().ok_or(SqliteError::Busy)?;
    let snapshot = Connection::open(receipt.destination())?;
    assert_eq!(receipt.original().sequences["orchestration_events"], 1);
    assert_eq!(migrations::history(&snapshot)?.len(), 1);
    assert!(!snapshot.table_exists("sqlite_stat1")?);
    assert!(kernel.read(|db| Ok(db.table_exists("sqlite_stat1")?))?);
    assert_eq!(
        snapshot.query_row("SELECT event_id FROM orchestration_events", [], |row| {
            row.get::<_, String>(0)
        })?,
        "dirty"
    );
    assert_eq!(kernel.read(migrations::history)?.len(), 108);
    Ok(())
}

#[test]
fn saves_successful_siblings_and_rolls_back_failed_units() -> Result<(), SqliteError> {
    let dir = Fixture::new()?;
    let kernel = SqliteKernel::open(&dir.0.join("statev2.sqlite"))?;
    kernel.submit_write(|tx| Ok(tx.execute_batch("CREATE TABLE items(n INTEGER PRIMARY KEY)")?))?;
    let units = (1..=70)
        .map(|i| -> crate::SavepointUnit {
            Box::new(move |sp| {
                sp.execute("INSERT INTO items VALUES(?1)", [i])?;
                if i == 3 {
                    return Err(SqliteError::Busy);
                }
                Ok(())
            })
        })
        .collect();
    let results = kernel.submit_savepoint_batch(units)?;
    assert_eq!(results.len(), 70);
    assert_eq!(results[2], Err(SqliteError::Busy));
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 69);
    assert_eq!(
        kernel
            .read(|db| Ok(db.query_row("SELECT sum(n) FROM items", [], |r| r.get::<_, i64>(0))?))?,
        2482
    );
    Ok(())
}

#[test]
fn readers_hold_four_snapshots_while_concurrent_writes_advance() -> Result<(), SqliteError> {
    use std::sync::Barrier;
    let dir = Fixture::new()?;
    let kernel = SqliteKernel::open(&dir.0.join("statev2.sqlite"))?;
    kernel.submit_write(|tx| {
        Ok(tx.execute_batch(
            "CREATE TABLE counter(n INTEGER);
        INSERT INTO counter VALUES(0)",
        )?)
    })?;
    let start = Barrier::new(20);
    let done = Barrier::new(20);
    let counter =
        |db: &Connection| db.query_row("SELECT n FROM counter", [], |r| r.get::<_, i64>(0));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let snapshot = kernel.read(|db| {
                    start.wait();
                    done.wait();
                    Ok(counter(db)?)
                });
                assert_eq!(snapshot, Ok(0));
            });
        }
        for _ in 0..16 {
            scope.spawn(|| {
                start.wait();
                let result = (0..16).try_for_each(|_| {
                    kernel.submit_write(|tx| Ok(tx.execute_batch("UPDATE counter SET n=n+1")?))
                });
                done.wait();
                assert_eq!(result, Ok(()));
            });
        }
    });
    assert_eq!(kernel.read(|db| Ok(counter(db)?))?, 256);
    Ok(())
}

#[test]
fn migrates_projection_and_replay_images_without_removing_served_blocks() -> Result<(), SqliteError>
{
    let mut db = Connection::open_in_memory()?;
    migrations::apply(&mut db, false)?;
    db.execute(
        "DELETE FROM effect_sql_migrations WHERE migration_id>=107",
        [],
    )?;
    let body = "a".repeat(128);
    let payload = serde_json::json!({"type":"dynamic_tool","output":{
        "content":[{"type":"image","mimeType":"image/png","data":body}],
        "extra":{"image":{"data":body}}
    }})
    .to_string();
    db.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
        (turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
        VALUES('i','t',0,'dynamic_tool','done','b',?1)",
        [&payload],
    )?;
    db.execute("INSERT INTO orchestration_events(event_id,aggregate_kind,stream_id,
        stream_version,event_type,occurred_at,actor_kind,payload_json,metadata_json,application_event_version)
        VALUES('e','thread','t',0,'turn-item.updated','now','server',?1,'{}',2)", [&payload])?;
    migrations::apply(&mut db, false)?;
    for table in [
        "orchestration_v2_projection_turn_items",
        "orchestration_events",
    ] {
        let (preserved, size, removed): (String, i64, bool) = db.query_row(
            &format!(
                "SELECT
            json_extract(payload_json,'$.output.content[0].data'),
            json_extract(payload_json,'$.output.extra.image.sizeBytes'),
            json_type(payload_json,'$.output.extra.image.data') IS NULL
            FROM {table}"
            ),
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        assert_eq!(preserved, body);
        assert_eq!(size, 96);
        assert!(removed);
    }
    Ok(())
}

#[test]
fn writer_uses_wal_and_vacuum_obeys_page_budget() -> Result<(), SqliteError> {
    let dir = Fixture::new()?;
    let kernel = SqliteKernel::open(&dir.0.join("statev2.sqlite"))?;
    let settings = kernel.submit_write(|tx| {
        let journal = tx.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?;
        let mut values = Vec::new();
        for key in [
            "busy_timeout",
            "foreign_keys",
            "synchronous",
            "temp_store",
            "journal_size_limit",
            "wal_autocheckpoint",
            "auto_vacuum",
        ] {
            values.push(tx.pragma_query_value(None, key, |r| r.get::<_, i64>(0))?);
        }
        tx.execute_batch(
            "CREATE TABLE oversized(data BLOB);
            INSERT INTO oversized VALUES(zeroblob(524288)); DROP TABLE oversized",
        )?;
        Ok((journal, values))
    })?;
    assert_eq!(
        settings,
        ("wal".into(), vec![5000, 1, 1, 2, 134217728, 0, 2])
    );
    assert_eq!(kernel.incremental_vacuum(0)?, 0);
    assert_eq!(kernel.incremental_vacuum(3)?, 3);
    Ok(())
}

#[test]
fn compact_legacy_database_rebuilds_search_and_keeps_the_writer_usable() -> Result<(), SqliteError>
{
    let root = Fixture::new()?;
    let path = root.0.join("statev2.sqlite");
    {
        let db = Connection::open(&path)?;
        db.execute_batch("PRAGMA auto_vacuum=NONE; CREATE TABLE ballast(x BLOB);")?;
    }
    let db = SqliteKernel::open(&path)?;
    db.submit_write(|tx|{
        tx.execute_batch(r#"INSERT INTO ballast VALUES(zeroblob(2097152)); DELETE FROM ballast;
            INSERT INTO orchestration_v2_projection_messages(rowid,message_id,thread_id,role,streaming,created_at,updated_at,payload_json,search_text)
            VALUES (42,'m','t','assistant',0,'now','now','{"text":"marigold"}','marigold')"#)?;
        Ok(())
    })?;
    let pages = db.reclaim_database_space()?;
    assert!(pages > 0);
    db.submit_write(|tx| {
        tx.execute_batch("INSERT INTO ballast VALUES(zeroblob(524288)); DELETE FROM ballast")?;
        Ok(())
    })?;
    assert!(db.reclaim_database_space()? > 0);
    assert_eq!(db.reclaim_database_space()?, 0);
    db.submit_write(|tx| {
        tx.execute("INSERT INTO ballast VALUES(1)", [])?;
        Ok(())
    })?;
    db.read(|conn|{
        assert_eq!(conn.query_row("PRAGMA auto_vacuum",[],|r|r.get::<_,u32>(0))?,2);
        assert_eq!(conn.query_row("SELECT count(*) FROM orchestration_v2_projection_messages m JOIN orchestration_v2_message_search s ON m.rowid=s.rowid WHERE orchestration_v2_message_search MATCH 'marigold'",[],|r|r.get::<_,u32>(0))?,1);
        assert_eq!(conn.query_row("PRAGMA integrity_check",[],|r|r.get::<_,String>(0))?,"ok");
        Ok(())
    })?;
    db.shutdown()?;
    Ok(())
}
