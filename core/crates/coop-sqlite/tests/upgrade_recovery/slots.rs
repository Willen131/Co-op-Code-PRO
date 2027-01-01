use super::{Home, Result, state, value};
use coop_sqlite::{SqliteKernel, backup::TakeoverOptions, event_log_id, restore_upgrade_backup};
use rusqlite::Connection;
use std::fs;

#[test]
fn failed_rotation_on_staged_image_never_publishes_restored_rows() -> Result {
    let home = Home::new()?;
    let db = Connection::open(home.db())?;
    let id = event_log_id(&db)?;
    db.execute_batch(
        "UPDATE coop_upgrade SET version='old';
         CREATE TRIGGER stop_rotation BEFORE INSERT ON orchestration_event_log_identity
         BEGIN SELECT RAISE(ABORT,'identity fault'); END",
    )?;
    SqliteKernel::open(&home.db())?.shutdown()?;
    db.execute_batch("DROP TRIGGER stop_rotation; UPDATE notes SET n=9")?;
    let error = restore_upgrade_backup(&home.0)
        .err()
        .ok_or("rotation should fail")?;
    assert!(error.to_string().contains("identity fault"), "{error}");
    assert_eq!(value(&db)?, 9);
    assert_eq!(event_log_id(&db)?, id);
    assert_eq!(state(&db)?, (env!("CARGO_PKG_VERSION").into(), false, 108));
    Ok(())
}

#[test]
fn foreign_key_violations_abort_before_a_new_receipt_is_published() -> Result {
    let home = Home::new()?;
    let db = home.legacy()?;
    let id = event_log_id(&db)?;
    db.execute_batch(
        "PRAGMA foreign_keys=OFF;
         CREATE TABLE parent(id INTEGER PRIMARY KEY);
         CREATE TABLE dependent(id INTEGER REFERENCES parent(id));
         INSERT INTO dependent VALUES(1)",
    )?;
    let error = SqliteKernel::open(&home.db())
        .err()
        .ok_or("bad image admitted")?;
    assert!(error.to_string().contains("foreign_key_check"), "{error}");
    assert_eq!(event_log_id(&db)?, id);
    assert_eq!(state(&db)?, ("0.0.1".into(), false, 107));
    assert!(!home.file(".upgrade-1.bak").try_exists()?);
    Ok(())
}

#[test]
fn zero_copy_takeover_still_protects_version_changes() -> Result {
    let home = Home::new()?;
    fs::remove_file(home.file(".pre-rust.bak"))?;
    fs::remove_file(home.file(".pre-rust.bak.manifest.json"))?;
    let db = Connection::open(home.db())?;
    db.execute_batch("UPDATE coop_upgrade SET version='legacy'; UPDATE notes SET n=5")?;
    let kernel =
        SqliteKernel::open_with_options(&home.db(), TakeoverOptions { large_db_bytes: 1 })?;
    assert!(kernel.backup_receipt().is_none());
    kernel.shutdown()?;
    db.execute_batch("UPDATE notes SET n=6")?;
    restore_upgrade_backup(&home.0)?;
    assert_eq!(value(&db)?, 5);
    assert_eq!(state(&db)?, ("legacy".into(), false, 108));
    Ok(())
}

#[test]
fn unrelated_file_blocks_publication_and_preserves_last_rollback() -> Result {
    let home = Home::new()?;
    let db = home.legacy()?;
    let id = event_log_id(&db)?;
    let unknown = home.file(".upgrade-1.bak");
    fs::write(&unknown, b"unrelated")?;
    assert!(SqliteKernel::open(&home.db()).is_err());
    assert_eq!(fs::read(&unknown)?, b"unrelated");
    assert_eq!(state(&db)?, ("0.0.1".into(), false, 107));
    assert_eq!(event_log_id(&db)?, id);
    assert_eq!(value(&db)?, 42);
    restore_upgrade_backup(&home.0)?;
    assert_eq!(value(&db)?, 1);
    Ok(())
}

#[test]
fn switching_two_valid_images_with_identical_ledger_and_sequences_is_rejected() -> Result {
    let home = Home::new()?;
    let db = Connection::open(home.db())?;
    for n in [2, 3] {
        db.execute_batch("UPDATE coop_upgrade SET version='old'")?;
        db.execute("UPDATE notes SET n=?1", [n])?;
        SqliteKernel::open(&home.db())?.shutdown()?;
    }
    db.execute_batch("UPDATE notes SET n=4")?;
    let id = event_log_id(&db)?;
    fs::rename(home.file(".upgrade-2.bak"), home.file(".moved"))?;
    fs::rename(home.file(".upgrade-1.bak"), home.file(".upgrade-2.bak"))?;
    assert!(restore_upgrade_backup(&home.0).is_err());
    assert_eq!(value(&db)?, 4);
    assert_eq!(event_log_id(&db)?, id);
    Ok(())
}

#[test]
fn repeated_rollback_of_an_unversioned_profile_never_falls_back_to_stale_pre_rust() -> Result {
    let home = Home::new()?;
    let db = Connection::open(home.db())?;
    db.execute_batch("DROP TABLE coop_upgrade; UPDATE notes SET n=2")?;
    SqliteKernel::open(&home.db())?.shutdown()?;
    for n in [3, 4] {
        db.execute("UPDATE notes SET n=?1", [n])?;
        restore_upgrade_backup(&home.0)?;
        assert_eq!(value(&db)?, 2);
    }
    Ok(())
}
