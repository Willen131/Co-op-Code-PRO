use super::{TempFixture, TestResult};
use coop_sqlite::{SqliteError, SqliteKernel, backup::TakeoverOptions};
use rusqlite::Connection;
use std::fs;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[cfg(windows)]
#[test]
fn locked_orphan_cannot_block_other_cleanup_or_startup() -> TestResult {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = TempFixture::new("locked-stage")?;
    let dir = fixture.path();
    let locked = dir.join("test.sqlite.pre-rust.bak.stage-1-0");
    let abandoned = dir.join("test.sqlite.pre-rust.bak.stage-1-1");
    for stage in [&locked, &abandoned] {
        fs::create_dir(stage)?;
        fs::write(stage.join("snapshot.sqlite"), "incomplete")?;
    }
    let handle = fs::File::options()
        .read(true)
        .share_mode(0)
        .open(locked.join("snapshot.sqlite"))?;
    let path = dir.join("test.sqlite");
    SqliteKernel::open(&path)?.shutdown()?;
    assert!(locked.try_exists()?);
    assert!(!abandoned.try_exists()?);
    drop(handle);
    SqliteKernel::open(&path)?.shutdown()?;
    assert!(!locked.try_exists()?);
    Ok(())
}

#[test]
fn dirty_wal_controls_index_deferral_even_with_a_small_main_file() -> TestResult {
    let fixture = TempFixture::new("logical-size")?;
    let path = fixture.path().join("statev2.sqlite");
    let source = Connection::open(&path)?;
    source.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE items(payload BLOB); PRAGMA wal_checkpoint(TRUNCATE);
         INSERT INTO items VALUES(zeroblob(2097152));",
    )?;
    let options = TakeoverOptions {
        large_db_bytes: 1024 * 1024,
    };
    assert!(path.metadata()?.len() < options.large_db_bytes);
    let kernel = SqliteKernel::open_with_options(&path, options)?;
    assert!(kernel.deferred_indexes_remaining() > 0);
    let backup = kernel.backup_receipt().ok_or("missing dirty WAL backup")?;
    let copy = Connection::open(backup.destination())?;
    let size: i64 = copy.query_row("SELECT length(payload) FROM items", [], |r| r.get(0))?;
    assert_eq!(size, 2 * 1024 * 1024);
    kernel.shutdown()?;
    Ok(())
}

#[test]
fn interrupted_snapshot_is_reaped_only_under_ownership() -> TestResult {
    const CHILD: &str = "COOP_TEST_EXIT_DURING_ONLINE_BACKUP";
    if std::env::var_os(CHILD).is_some() {
        let db = std::env::current_dir()?.join("test-crash.sqlite");
        SqliteKernel::open_with_progress(&db, |stage| {
            if stage == "sqlite_backup" {
                // Exit before sqlite3_backup_finish or any staging destructors.
                std::process::exit(137);
            }
        })?;
        return Err("did not observe online backup steps".into());
    }
    let fixture = TempFixture::new("crash-backup")?;
    let dir = fixture.path();
    let path = dir.join("test-crash.sqlite");
    Connection::open(&path)?.execute_batch(
        "CREATE TABLE preserved(payload BLOB); INSERT INTO preserved VALUES(zeroblob(4194304));",
    )?;
    let prefix = "test-crash.sqlite.pre-rust.bak.stage-";
    for _ in 0..2 {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "takeover::interrupted_snapshot_is_reaped_only_under_ownership",
            ])
            .env(CHILD, "1")
            .current_dir(dir)
            .status()?;
        assert_eq!(status.code(), Some(137));
        let stages = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            stages
                .iter()
                .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
                .count(),
            1
        );
        assert!(!dir.join("test-crash.sqlite.pre-rust.bak").try_exists()?);
    }
    let unrelated = dir.join(format!("{prefix}1-7"));
    fs::create_dir(&unrelated)?;
    fs::write(unrelated.join("preserve"), "keep")?;
    let kernel = SqliteKernel::open(&path)?;
    let backup = kernel.backup_receipt().ok_or("missing recovered backup")?;
    let checked: String =
        Connection::open(backup.destination())?
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    assert_eq!(checked, "ok");
    assert_eq!(fs::read_to_string(unrelated.join("preserve"))?, "keep");
    kernel.shutdown()?;
    Ok(())
}

#[test]
fn recovery_vm_progress_is_scoped_to_reader_and_writer_jobs() -> TestResult {
    let fixture = TempFixture::new("recovery-hooks")?;
    let kernel = SqliteKernel::open(&fixture.path().join("test.sqlite"))?;
    let count = Arc::new(AtomicUsize::new(0));
    let observer = Arc::clone(&count);
    let scan = |db: &Connection| -> Result<(), SqliteError> {
        let _: i64 = db.query_row(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<100000)
             SELECT sum(x) FROM n",
            [],
            |r| r.get(0),
        )?;
        Ok(())
    };
    let notify = move |_: &'static str| {
        observer.fetch_add(1, Ordering::Relaxed);
    };
    kernel.with_recovery_progress(notify.clone(), || kernel.read(scan))?;
    let reads = count.load(Ordering::Relaxed);
    assert!(reads > 0);
    kernel.with_recovery_progress(notify, || kernel.submit_write(move |tx| scan(tx)))?;
    let total = count.load(Ordering::Relaxed);
    assert!(total > reads);
    kernel.read(scan)?;
    kernel.submit_write(move |tx| scan(tx))?;
    assert_eq!(total, count.load(Ordering::Relaxed));
    kernel.shutdown()?;
    Ok(())
}
