//! @layer L1
//! @purpose Rank Windows homes and promote a complete staged userdata snapshot.
//! @invariants Never rename the legacy source or replace the rest of the default home.
//! @public-surface preferred_home, migrate_profile

use super::open_profile_readonly;
use rusqlite::{
    Connection,
    backup::{Backup, StepResult},
};
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
const MARK: &str = ".migrated-from-legacy-v1.json";

#[derive(Default, PartialOrd, Ord, PartialEq, Eq)]
struct Assets {
    conversations: bool,
    messages: i64,
    threads: i64,
    providers: usize,
    presets: usize,
    projects: i64,
    events: bool,
    settings: bool,
}
fn inspect(home: &Path) -> Assets {
    let dir = home.join("userdata");
    let path = dir.join("settings.json");
    let settings: Value = fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b)).ok())
        .unwrap_or_default();
    let count = |v: &Value| {
        v.as_object()
            .map(|m| m.len())
            .or_else(|| v.as_array().map(Vec::len))
            .unwrap_or_default()
    };
    let mut assets = Assets {
        providers: count(&settings["providerInstances"]),
        presets: count(&settings["agentPresets"]),
        settings: path.is_file(),
        ..Assets::default()
    };
    for name in ["statev2.sqlite", "state.sqlite"] {
        let Ok(db) = open_profile_readonly(&dir.join(name)) else {
            continue;
        };
        let rows = |name: &str| {
            db.query_row(&format!("SELECT count(*) FROM {name}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or_default()
        };
        assets.messages = assets
            .messages
            .max(rows("orchestration_v2_projection_messages"))
            .max(rows("projection_thread_messages"));
        assets.threads = assets
            .threads
            .max(rows("orchestration_v2_projection_threads"))
            .max(rows("projection_threads"));
        assets.projects = assets.projects.max(rows("projection_projects"));
        assets.events |= ["orchestration_events", "orchestration_v2_events"]
            .iter()
            .any(|table| {
                db.query_row(&format!("select 1 from {table} limit 1"), [], |_| Ok(()))
                    .is_ok()
            });
    }
    assets.conversations = assets.messages > 0 || assets.threads > 0;
    assets
}
fn newer_history(current: &Path, source: &Path) -> Option<bool> {
    let a = open_profile_readonly(&current.join("statev2.sqlite")).ok()?;
    let b = open_profile_readonly(&source.join("statev2.sqlite")).ok()?;
    for db in [&a, &b] {
        db.execute_batch("BEGIN").ok()?;
    }
    let tip = |db: &Connection| {
        db.query_row("SELECT sequence,julianday(occurred_at) FROM orchestration_events ORDER BY sequence DESC LIMIT 1",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,f64>(1)?))).ok()
    };
    let (end, time) = tip(&a)?;
    let (next, later) = tip(&b)?;
    if next <= end || later <= time {
        return Some(false);
    }
    // Retention leaves holes in both event logs. Only adopt a provable, bounded local tail.
    let mut recent = a
        .prepare(
            "SELECT sequence,event_id FROM orchestration_events ORDER BY sequence DESC LIMIT 4096",
        )
        .ok()?;
    let mut matches = b
        .prepare(
            "SELECT EXISTS(SELECT 1 FROM orchestration_events WHERE sequence=?1 AND event_id=?2)",
        )
        .ok()?;
    let mut rows = recent.query([]).ok()?;
    let low = loop {
        let Some(row) = rows.next().ok()? else {
            return Some(false);
        };
        let seq = row.get::<_, i64>(0).ok()?;
        if matches
            .query_row((seq, row.get::<_, String>(1).ok()?), |r| {
                r.get::<_, bool>(0)
            })
            .ok()?
        {
            break seq;
        }
    };
    if low == end {
        return Some(true);
    }
    a.query_row("SELECT NOT EXISTS(SELECT 1 FROM orchestration_events e WHERE e.sequence>?1
        AND e.event_type NOT IN ('thread.visited','thread.visit-recorded') AND NOT (
          e.event_type IN ('run.created','run.updated','run-attempt.created','run-attempt.updated','node.updated','message.updated','turn-item.updated')
          AND EXISTS(SELECT 1 FROM orchestration_v2_projection_runs r JOIN orchestration_v2_projection_messages m
            ON m.thread_id=r.thread_id AND m.run_id=r.run_id AND m.role='user'
            WHERE r.thread_id=e.stream_id AND r.run_id=coalesce(json_extract(e.payload_json,'$.runId'),json_extract(e.payload_json,'$.id'))
            AND json_extract(r.payload_json,'$.startedAt') IS NULL AND (r.status='cancelled' OR
              (r.status IN ('starting','interrupted','failed') AND trim(json_extract(m.payload_json,'$.text'))='/compact')))))",[low],|r|r.get(0)).ok()
}

fn refresh_from(current: &Path, home: &Path) -> bool {
    let marker = fs::read(current.join(MARK))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    marker
        .as_ref()
        .and_then(|m| m["source"].as_str())
        .map(Path::new)
        == Some(home)
        && newer_history(current, &home.join("userdata")) == Some(true)
}

pub fn preferred_home(default: &Path, alternatives: impl IntoIterator<Item = PathBuf>) -> PathBuf {
    let dir = default.join("userdata");
    if dir.join(MARK).is_file() {
        return alternatives
            .into_iter()
            .find(|home| refresh_from(&dir, home))
            .unwrap_or_else(|| default.to_owned());
    }
    let current = inspect(default);
    let substantial = current.conversations;
    let min_messages = current.messages.saturating_mul(2);
    let min_threads = current.threads.saturating_mul(2);
    let mut best = current;
    let mut selected = default.to_owned();
    for home in alternatives {
        if substantial {
            match newer_history(&dir, &home.join("userdata")) {
                Some(true) => return home,
                Some(false) => continue,
                None => {}
            }
        }
        let assets = inspect(&home);
        if substantial && (assets.messages < min_messages || assets.threads < min_threads) {
            continue;
        }
        if assets > best {
            best = assets;
            selected = home;
        }
    }
    selected
}

fn reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

type Progress<'a> = dyn FnMut(u64, u64) + 'a;

fn snapshot(source: &Path, target: &Path, progress: &mut Progress<'_>) -> io::Result<()> {
    let db = open_profile_readonly(source).map_err(io::Error::other)?;
    db.execute_batch("BEGIN; SELECT count(*) FROM sqlite_master")
        .map_err(io::Error::other)?;
    let mut copy = Connection::open(target).map_err(io::Error::other)?;
    let layout = |conn: &Connection| {
        conn.query_row(
            "SELECT page_count, page_size FROM pragma_page_count, pragma_page_size",
            [],
            |r| Ok((r.get::<_, u64>(0)?, r.get::<_, u64>(1)?)),
        )
        .map_err(io::Error::other)
    };
    let (pages, page_size) = layout(&db)?;
    let total = pages * page_size;
    let backup = Backup::new(&db, &mut copy).map_err(io::Error::other)?;
    let batch = (128 * 1024 * 1024 / page_size).min(32768) as i32;
    loop {
        match backup.step(batch).map_err(io::Error::other)? {
            StepResult::Done => break,
            StepResult::More => progress(
                total.saturating_sub(backup.progress().remaining as u64 * page_size),
                total,
            ),
            _ => return Err(io::Error::other("Profile snapshot is locked")),
        }
    }
    drop(backup);
    progress(total, total);
    if total > 256 * 1024 * 1024 {
        use io::Read;
        drop(copy);
        let mut file = fs::File::open(target)?;
        let mut header = [0; 16];
        file.read_exact(&mut header)?;
        let copy = open_profile_readonly(target).map_err(io::Error::other)?;
        if &header != b"SQLite format 3\0"
            || file.metadata()?.len() != total
            || layout(&copy)? != (pages, page_size)
        {
            return Err(io::Error::other("Invalid SQLite snapshot layout"));
        }
        let schema = |conn: &Connection| -> io::Result<Vec<(String, Option<String>)>> {
            conn.prepare("SELECT name,sql FROM sqlite_schema ORDER BY rowid")
                .map_err(io::Error::other)?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(io::Error::other)?
                .collect::<Result<_, _>>()
                .map_err(io::Error::other)
        };
        let expected = schema(&db)?;
        if expected != schema(&copy)? {
            return Err(io::Error::other("SQLite snapshot schema mismatch"));
        }
        for table in [
            "orchestration_v2_projection_messages",
            "orchestration_v2_projection_threads",
            "projection_thread_messages",
            "projection_threads",
            "projection_projects",
            "orchestration_events",
            "orchestration_v2_events",
        ] {
            if expected.iter().any(|(name, _)| name == table) {
                copy.execute_batch(&format!("SELECT * FROM {table} LIMIT 1"))
                    .map_err(io::Error::other)?;
            }
        }
        return Ok(());
    }
    let check: String = copy
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(io::Error::other)?;
    if check != "ok" {
        return Err(io::Error::other(
            "Legacy SQLite snapshot failed quick_check",
        ));
    }
    Ok(())
}

fn copy_tree(
    from: &Path,
    to: &Path,
    provider: bool,
    progress: &mut Progress<'_>,
) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if provider && reparse(&meta) {
        // Provider shadow homes link back to the CLI's live session, cache and plugin trees.
        return Ok(());
    }
    if reparse(&meta) {
        return Err(io::Error::other(
            "Refusing to migrate a linked profile entry",
        ));
    }
    if meta.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let name = entry.file_name();
            let raw = name.to_string_lossy();
            if matches!(
                raw.as_ref(),
                "LOCK"
                    | "server-runtime.json"
                    | "server-owner.sqlite"
                    | "server-owner.sqlite-journal"
                    | "desktop-host-scope"
                    | MARK
            ) || [".sqlite-wal", ".sqlite-shm", ".sqlite-journal"]
                .iter()
                .any(|suffix| raw.ends_with(suffix))
            {
                continue;
            }
            if provider
                && matches!(
                    raw.as_ref(),
                    "cache"
                        | "logs"
                        | "log"
                        | "crashes"
                        | ".tmp"
                        | "daemon"
                        | "persistent_terminals"
                )
            {
                continue;
            }
            copy_tree(&entry.path(), &to.join(name), provider, progress)?;
        }
    } else if meta.is_file() {
        if from.extension().is_some_and(|x| x == "sqlite") && meta.len() > 0 {
            snapshot(from, to, progress)?
        } else {
            fs::copy(from, to)?;
        }
    }
    Ok(())
}

/// The marker moves with userdata. A failed promotion restores the original directory.
pub fn migrate_profile(source: &Path, home: &Path) -> io::Result<()> {
    migrate_profile_with_progress(source, home, &mut |_, _| {})
}

pub fn migrate_profile_with_progress(
    source: &Path,
    home: &Path,
    progress: &mut Progress<'_>,
) -> io::Result<()> {
    if source == home {
        return Ok(());
    }
    fs::create_dir_all(home)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join(".profile-migration.lock"))?;
    lock.try_lock().map_err(io::Error::other)?;
    let current = home.join("userdata");
    let marked = current.join(MARK).is_file();
    if marked && !refresh_from(&current, source) {
        return Ok(());
    }
    let refresh = marked || newer_history(&current, &source.join("userdata")) == Some(true);
    if super::is_state_dir_owned(&current) {
        return Err(io::Error::other(
            "Close the running server before upgrading this profile",
        ));
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let stage = home.join(format!(".userdata-staging-{stamp}"));
    let backup = home.join(format!("userdata.before-legacy-{stamp}"));
    fs::create_dir(&stage)?;
    let result = (|| {
        let src = source.join("userdata");
        for entry in fs::read_dir(&src)? {
            let entry = entry?;
            let name = entry.file_name();
            let raw = name.to_string_lossy();
            if raw == crate::legacy_leveldb::LEGACY_UI_FILE {
                continue;
            }
            if matches!(
                raw.as_ref(),
                "logs"
                    | "server-runtime.json"
                    | "server-owner.sqlite"
                    | "server-owner.sqlite-journal"
                    | "desktop-host-scope"
                    | MARK
            ) || [".sqlite-wal", ".sqlite-shm", ".sqlite-journal"]
                .iter()
                .any(|suffix| raw.ends_with(suffix))
            {
                continue;
            }
            copy_tree(
                &entry.path(),
                &stage.join(&name),
                raw == "providers",
                progress,
            )?;
        }
        let legacy = stage.join("desktop-userdata");
        fs::create_dir_all(&legacy)?;
        crate::legacy_leveldb::stage_legacy_ui(source, &stage)?;
        let caches = source.join("caches");
        if caches.is_dir() && !reparse(&fs::symlink_metadata(&caches)?) {
            let models = stage.join("provider-caches");
            fs::create_dir_all(&models)?;
            for entry in fs::read_dir(caches)? {
                let entry = entry?;
                if entry.file_type()?.is_file()
                    && entry.path().extension().is_some_and(|x| x == "json")
                {
                    copy_tree(
                        &entry.path(),
                        &models.join(entry.file_name()),
                        false,
                        progress,
                    )?;
                }
            }
        }
        {
            let name = "Local State";
            let from = source.join("desktop-userdata").join(name);
            if from.try_exists()? {
                copy_tree(&from, &legacy.join(name), false, progress)?
            }
        }
        let had_current = current.try_exists()?;
        if (refresh && newer_history(&current, &stage) != Some(true))
            || super::is_state_dir_owned(&current)
        {
            return Err(io::Error::other("Profile changed while copying history"));
        }
        let info =
            json!({"source":source,"backup":if had_current{Some(&backup)}else{None},"version":1});
        let marker = stage.join(MARK);
        fs::write(&marker, info.to_string())?;
        fs::OpenOptions::new()
            .write(true)
            .open(marker)?
            .sync_all()?;
        if had_current {
            fs::rename(&current, &backup)?;
        }
        if let Err(err) = fs::rename(&stage, &current) {
            if had_current {
                fs::rename(&backup, &current)?;
            }
            return Err(err);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(stage);
    }
    result
}
