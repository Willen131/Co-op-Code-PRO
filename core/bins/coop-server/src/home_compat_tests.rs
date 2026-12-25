use super::*;
use rusqlite::Connection;

#[test]
fn history_beats_settings_unless_home_is_pinned() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("home_compat-{}", std::process::id()));
    let pro = root.join(".coop-code");
    let first = root.join("CoopCodeOffline");
    let legacy = root.join("Co-op Code");
    let mut env = HomeEnvSnapshot {
        is_windows: true,
        user_profile: Some(root.clone()),
        local_app_data: Some(root.clone()),
        ..Default::default()
    };
    let resolve = |env: &HomeEnvSnapshot| resolve_default_home_dir_from(env);
    for home in [&pro, &first, &legacy] {
        fs::create_dir_all(home.join("userdata"))?;
    }
    fs::write(first.join("userdata/settings.json"), "{}")?;
    assert_eq!(resolve(&env), first);
    fs::write(pro.join("userdata/settings.json"), "{}")?;
    assert_eq!(resolve(&env), pro);
    let broken = first.join("userdata/statev2.sqlite");
    fs::write(&broken, b"bad database")?;
    let db = Connection::open(legacy.join("userdata/statev2.sqlite"))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT);
         INSERT INTO orchestration_v2_projection_threads VALUES ('t')",
    )?;
    assert!(has_real_user_data(&legacy));
    assert_eq!(resolve(&env), legacy);
    assert_eq!(fs::read(&broken)?, b"bad database");
    fs::write(pro.join(HOME_POINTER_FILE), r#"{"homeDir":"pinned"}"#)?;
    assert_eq!(resolve(&env), PathBuf::from("pinned"));
    fs::write(pro.join(HOME_POINTER_FILE), r#"{"mode":"isolated"}"#)?;
    assert_eq!(resolve(&env), pro);
    env.coop_code_home = Some(first.clone());
    assert_eq!(resolve(&env), first);
    drop(db);
    fs::remove_dir_all(root)?;
    Ok(())
}
