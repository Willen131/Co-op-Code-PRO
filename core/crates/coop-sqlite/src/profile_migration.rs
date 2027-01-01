//! Select the most active populated home across both SQLite generations.
//! Read profiles in place, ignore links and empty stores, keep the default on ties.

use super::open_profile_readonly;
use crate::home_resolution::home_exists;
use rusqlite::Connection;
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const EVENT_TABLES: [&str; 2] = ["orchestration_events", "orchestration_v2_events"];

// A first launch can create a project and log events before any conversation.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Content {
    Projects,
    Settings,
    Events,
    Conversations,
}

// Maintenance and settings saves must never refresh a dated event history.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Activity {
    Modified(Option<SystemTime>),
    Event(i64),
}

fn settings_file(dir: &Path) -> Option<(fs::Metadata, usize)> {
    let path = dir.join("settings.json");
    let meta = fs::symlink_metadata(&path).ok()?;
    let bytes = fs::read(path).ok()?;
    let json = match bytes.strip_prefix(b"\xef\xbb\xbf") {
        Some(rest) => rest,
        None => &bytes,
    };
    let settings: Value = serde_json::from_slice(json).ok()?;
    let count = ["providerInstances", "agentPresets"]
        .into_iter()
        .map(|key| match &settings[key] {
            Value::Object(map) => map.len(),
            Value::Array(items) => items.len(),
            _ => 0,
        })
        .sum::<usize>();
    (count > 0).then_some((meta, count))
}

fn content(db: &Connection) -> Option<Content> {
    let populated = |table: &str| {
        db.query_row(&format!("SELECT 1 FROM {table} LIMIT 1"), [], |_| Ok(()))
            .is_ok()
    };
    if [
        "orchestration_v2_projection_messages",
        "projection_thread_messages",
        "orchestration_v2_projection_threads",
        "projection_threads",
    ]
    .into_iter()
    .any(populated)
    {
        return Some(Content::Conversations);
    }
    let mut projects = populated("projection_projects");
    for table in EVENT_TABLES {
        if !populated(table) {
            continue;
        }
        // An event-only store may hold recoverable history. Downgrade it only
        // when the schema can prove that every row describes a project.
        let sql = format!(
            "SELECT NOT EXISTS(SELECT 1 FROM {table}
             WHERE event_type IS NULL OR event_type NOT LIKE 'project.%')"
        );
        if !matches!(
            db.query_row(&sql, [], |row| row.get::<_, bool>(0)),
            Ok(true)
        ) {
            return Some(Content::Events);
        }
        projects = true;
    }
    projects.then_some(Content::Projects)
}

fn database(dir: &Path) -> Option<(Connection, Content, fs::Metadata)> {
    // Match SqliteKernel::open_inner. Once V2 exists it is authoritative,
    // even if a previous V1 file still contains a longer history.
    let mut path = dir.join("statev2.sqlite");
    if !path.try_exists().ok()? {
        path = dir.join("state.sqlite");
    }
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let db = open_profile_readonly(&path).ok()?;
    db.busy_timeout(Duration::ZERO).ok()?;
    db.execute_batch("BEGIN").ok()?;
    let kind = content(&db)?;
    Some((db, kind, meta))
}

fn latest_event(db: &Connection) -> Option<i64> {
    // SQLite dates have millisecond precision. Convert after MAX so offsets,
    // sequence gaps and malformed dates do not change chronological ordering.
    EVENT_TABLES
        .into_iter()
        .filter_map(|table| {
            let sql = format!(
                "SELECT CAST(round(MAX(julianday(occurred_at)) * 86400000) AS INTEGER) FROM {table}"
            );
            db.query_row(&sql, [], |row| row.get::<_, Option<i64>>(0))
                .ok()
                .flatten()
        })
        .max()
}

pub fn probe_db_has_user_data(state_dir: &Path) -> bool {
    database(state_dir).is_some()
}

pub fn has_real_user_data(home: &Path) -> bool {
    let dir = home.join("userdata");
    matches!(home_exists(home), Ok(true))
        && (settings_file(&dir).is_some() || probe_db_has_user_data(&dir))
}

#[derive(Default, PartialEq, Eq, PartialOrd, Ord)]
struct Completeness {
    messages: u64,
    threads: u64,
    settings: usize,
}

impl Completeness {
    fn include(&mut self, db: &Connection) {
        // Old and new projections may describe the same conversation.
        let rows = |table: &str| {
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get::<_, u64>(0)
            })
            .unwrap_or_default()
        };
        self.messages = self
            .messages
            .max(rows("orchestration_v2_projection_messages"))
            .max(rows("projection_thread_messages"));
        self.threads = self
            .threads
            .max(rows("orchestration_v2_projection_threads"))
            .max(rows("projection_threads"));
    }
}

fn rank(home: &Path) -> Option<(Content, Activity, Completeness)> {
    let dir = home.join("userdata");
    if !home_exists(home).ok()? {
        return None;
    }
    let settings = settings_file(&dir);
    let mut kind = settings.as_ref().map(|_| Content::Settings);
    let mut size = Completeness {
        settings: settings.as_ref().map_or(0, |(_, count)| *count),
        ..Completeness::default()
    };
    let mut modified = settings.and_then(|(meta, _)| meta.modified().ok());
    let mut event = None;
    if let Some((db, data, meta)) = database(&dir) {
        if data == Content::Conversations {
            size.include(&db);
        }
        kind = kind.max(Some(data));
        event = event.max(latest_event(&db));
        modified = modified.max(meta.modified().ok());
    }
    let activity = match event {
        Some(time) => Activity::Event(time),
        None => Activity::Modified(modified),
    };
    let mut kind = kind?;
    if kind == Content::Events && size.settings > 0 {
        // A configured event store can be active even before projections are rebuilt.
        kind = Content::Conversations;
    }
    Some((kind, activity, size))
}

pub fn preferred_home(default: &Path, alternatives: impl IntoIterator<Item = PathBuf>) -> PathBuf {
    // A single populated home needs no event scan, even for a multi-GB legacy store.
    let mut candidates = std::iter::once(default.to_owned())
        .chain(alternatives)
        .filter(|home| has_real_user_data(home))
        .peekable();
    let Some(mut selected) = candidates.next() else {
        return default.to_owned();
    };
    if candidates.peek().is_none() {
        return selected;
    }
    let mut best = rank(&selected);
    for home in candidates {
        let score = rank(&home);
        if score > best {
            selected = home;
            best = score;
        }
    }
    selected
}
