use coop_sqlite::{
    SqliteError, SqliteKernel, event_log_id, owner_lock::SqliteOwnerLock, restore_upgrade_backup,
};
use rusqlite::Connection;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "upgrade_recovery/migration_108.rs"]
mod migration_108;
#[path = "upgrade_recovery/slots.rs"]
mod slots;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Home {
    fn new() -> Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let home = std::env::temp_dir().join(format!(
            "upgrade #{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&home)?;
        let home = Self(home);
        fs::create_dir(home.0.join("userdata"))?;
        Connection::open(home.db())?
            .execute_batch("CREATE TABLE notes(n INTEGER); INSERT INTO notes VALUES(1)")?;
        SqliteKernel::open(&home.db())?.shutdown()?;
        Ok(home)
    }

    fn db(&self) -> PathBuf {
        self.0.join("userdata/statev2.sqlite")
    }

    fn file(&self, suffix: &str) -> PathBuf {
        self.db().with_file_name(format!("statev2.sqlite{suffix}"))
    }

    fn legacy(&self) -> Result<Connection> {
        let db = Connection::open(self.db())?;
        db.execute_batch(
            "UPDATE coop_upgrade SET version='0.0.1';
             DELETE FROM effect_sql_migrations WHERE migration_id=108;
             UPDATE notes SET n=42",
        )?;
        Ok(db)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn value(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("SELECT n FROM notes", [], |row| row.get(0))
}

fn state(db: &Connection) -> rusqlite::Result<(String, bool, i64)> {
    db.query_row(
        "SELECT version,pending,(SELECT count(*) FROM effect_sql_migrations) FROM coop_upgrade",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
}

#[test]
fn version_only_change_includes_dirty_wal_and_keeps_original_and_same_version_backups() -> Result {
    let home = Home::new()?;
    let initial = fs::read(home.file(".pre-rust.bak"))?;
    let db = Connection::open(home.db())?;
    db.execute_batch(
        "PRAGMA wal_autocheckpoint=0; PRAGMA wal_checkpoint(TRUNCATE);
         UPDATE coop_upgrade SET version='old'; UPDATE notes SET n=7",
    )?;
    assert!(home.file("-wal").metadata()?.len() > 32);
    let id = event_log_id(&db)?;
    SqliteKernel::open(&home.db())?.shutdown()?;
    let backup = home.file(".upgrade-1.bak");
    let bytes = fs::read(&backup)?;
    assert_eq!(value(&Connection::open(&backup)?)?, 7);
    db.execute("UPDATE notes SET n=10", [])?;
    SqliteKernel::open(&home.db())?.shutdown()?;
    assert_eq!(fs::read(&backup)?, bytes);
    assert_eq!(event_log_id(&db)?, id);
    assert!(!home.file(".upgrade-2.bak").try_exists()?);
    assert!(home.file("-wal").metadata()?.len() > 32);
    restore_upgrade_backup(&home.0)?;
    assert_eq!(value(&db)?, 7);
    assert_ne!(event_log_id(&db)?, id);
    assert_eq!(state(&db)?, ("old".into(), false, 108));
    assert_eq!(fs::read(&backup)?, bytes);
    assert_eq!(fs::read(home.file(".pre-rust.bak"))?, initial);
    drop(db);
    assert_eq!(value(&Connection::open(home.db())?)?, 7);
    Ok(())
}

#[test]
fn schema_upgrade_uses_most_recent_image_without_replaying_earlier_upgrades() -> Result {
    let home = Home::new()?;
    for n in [10, 20, 30] {
        let db = Connection::open(home.db())?;
        db.execute(
            "DELETE FROM effect_sql_migrations WHERE migration_id=108",
            [],
        )?;
        db.execute("UPDATE notes SET n=?1", [n])?;
        drop(db);
        SqliteKernel::open(&home.db())?.shutdown()?;
    }
    restore_upgrade_backup(&home.0)?;
    let db = Connection::open(home.db())?;
    assert_eq!(value(&db)?, 30);
    assert_eq!(state(&db)?.2, 107);
    let id = event_log_id(&db)?;
    drop(db);
    restore_upgrade_backup(&home.0)?;
    let db = Connection::open(home.db())?;
    assert_ne!(event_log_id(&db)?, id);
    assert_eq!(value(&db)?, 30);
    Ok(())
}

#[test]
fn rejects_both_owners_and_damaged_images_without_touching_live_history() -> Result {
    let home = Home::new()?;
    drop(home.legacy()?);
    let kernel = SqliteKernel::open(&home.db())?;
    assert!(matches!(
        restore_upgrade_backup(&home.0),
        Err(SqliteError::ServerOwnsDatabase { .. })
    ));
    kernel.shutdown()?;
    let owner = SqliteOwnerLock::acquire(&home.0.join("userdata"))?;
    assert!(matches!(
        restore_upgrade_backup(&home.0),
        Err(SqliteError::ServerOwnsDatabase { .. })
    ));
    drop(owner);
    let db = Connection::open(home.db())?;
    db.execute("UPDATE notes SET n=99", [])?;
    let id = event_log_id(&db)?;
    let image = home.file(".upgrade-1.bak");
    fs::write(home.file(".upgrade-1.bak-wal"), "orphan")?;
    assert!(restore_upgrade_backup(&home.0).is_err());
    fs::remove_file(home.file(".upgrade-1.bak-wal"))?;
    Connection::open(&image)?.execute("UPDATE effect_sql_migrations SET created_at='drift'", [])?;
    assert!(restore_upgrade_backup(&home.0).is_err());
    fs::write(&image, b"broken")?;
    assert!(restore_upgrade_backup(&home.0).is_err());
    fs::remove_file(image)?;
    assert!(restore_upgrade_backup(&home.0).is_err());
    assert_eq!(event_log_id(&db)?, id);
    assert_eq!(value(&db)?, 99);
    Ok(())
}

#[test]
fn verified_legacy_receipt_is_supported_without_version_metadata() -> Result {
    let home = Home::new()?;
    let db = Connection::open(home.db())?;
    let id = event_log_id(&db)?;
    db.execute_batch("DROP TABLE coop_upgrade; UPDATE notes SET n=2")?;
    let manifest = home.file(".pre-rust.bak.manifest.json");
    let bytes = fs::read(&manifest)?;
    fs::write(&manifest, b"{}")?;
    assert!(restore_upgrade_backup(&home.0).is_err());
    assert_eq!(value(&db)?, 2);
    fs::write(manifest, bytes)?;
    restore_upgrade_backup(&home.0)?;
    assert_eq!(value(&db)?, 1);
    assert_ne!(event_log_id(&db)?, id);
    Ok(())
}

#[test]
fn migration_error_rolls_back_ddl_data_and_ledger_then_allows_retry() -> Result {
    let home = Home::new()?;
    let db = home.legacy()?;
    let id = event_log_id(&db)?;
    db.execute_batch(
        "DROP INDEX idx_scheduled_tasks_running;
         CREATE TRIGGER fail_migration AFTER INSERT ON effect_sql_migrations BEGIN
         UPDATE notes SET n=666; SELECT RAISE(ABORT,'migration fault'); END",
    )?;
    let error = SqliteKernel::open(&home.db())
        .err()
        .ok_or("migration unexpectedly succeeded")?;
    assert!(error.to_string().contains("migration fault"), "{error}");
    assert_eq!(state(&db)?, ("0.0.1".into(), false, 107));
    assert_eq!(value(&db)?, 42);
    assert_ne!(id, event_log_id(&db)?);
    let indexes: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE name='idx_scheduled_tasks_running'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(indexes, 0);
    db.execute_batch("DROP TRIGGER fail_migration")?;
    SqliteKernel::open(&home.db())?.shutdown()?;
    assert_eq!(state(&db)?, (env!("CARGO_PKG_VERSION").into(), false, 108));
    Ok(())
}

#[test]
fn interrupted_migration_rolls_back_on_restart_and_rotates_once() -> Result {
    const CHILD: &str = "COOP_TEST_UPGRADE_CRASH_HOME";
    if let Some(path) = std::env::var_os(CHILD) {
        let db = PathBuf::from(path).join("userdata/statev2.sqlite");
        SqliteKernel::open_with_progress(&db, |stage| {
            if stage == "sqlite_migration" {
                std::process::exit(73);
            }
        })?;
        return Err("did not interrupt the migration".into());
    }
    let home = Home::new()?;
    let db = home.legacy()?;
    let id = event_log_id(&db)?;
    db.execute_batch(
        "CREATE TRIGGER slow_migration AFTER INSERT ON effect_sql_migrations BEGIN
         UPDATE notes SET n=777;
         SELECT sum(x) FROM (WITH RECURSIVE n(x) AS
             (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<200000) SELECT x FROM n);
         UPDATE notes SET n=42; END",
    )?;
    drop(db);
    let status = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "interrupted_migration_rolls_back_on_restart_and_rotates_once",
        ])
        .env(CHILD, &home.0)
        .status()?;
    assert_eq!(status.code(), Some(73));
    let db = Connection::open(home.db())?;
    assert_eq!(state(&db)?, ("0.0.1".into(), true, 107));
    assert_eq!(value(&db)?, 42);
    assert_eq!(event_log_id(&db)?, id);
    // A committed edit after the interruption must survive automatic recovery.
    db.execute_batch("DROP TRIGGER slow_migration; UPDATE notes SET n=43")?;
    drop(db);
    SqliteKernel::open(&home.db())?.shutdown()?;
    let db = Connection::open(home.db())?;
    let recovered = event_log_id(&db)?;
    assert_ne!(id, recovered);
    assert_eq!(value(&db)?, 43);
    assert_eq!(state(&db)?, (env!("CARGO_PKG_VERSION").into(), false, 108));
    SqliteKernel::open(&home.db())?.shutdown()?;
    assert_eq!(event_log_id(&db)?, recovered);
    Ok(())
}
