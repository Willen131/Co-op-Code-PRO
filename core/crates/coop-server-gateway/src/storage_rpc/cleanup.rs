//! Plan and apply expiration rules for owned storage.
use super::{cache, files, unavailable, worktree_cleanup};
use crate::GatewayError;
use crate::auth::unix_now_secs;
use crate::auth_schema::format_unix_secs_rfc3339;
use crate::mobile_files_fs::{open_regular_nofollow, verify_post_read_toctou};
use coop_server_runtime::coop_sandbox::cleanup::{CHECKPOINT_INDEX_DIR, CheckpointIndexOwner};
use coop_sqlite::SqliteKernel;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Default, PartialEq)]
struct Policy {
    settings: Value,
    browser: Option<u64>,
    logs: Option<u64>,
    worktrees: bool,
}

fn days(value: &Value) -> io::Result<Option<u64>> {
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_u64()
        .filter(|days| (1..=3650).contains(days))
        .map(Some)
        .ok_or_else(|| io::Error::other("Invalid storage retention period"))
}

fn worktrees_enabled(setting: &Value, fallback: &Value) -> bool {
    let rules = match setting["mode"].as_str() {
        Some("off") => return false,
        Some("custom") => &setting["rules"],
        _ => fallback,
    };
    !rules["worktreeAfterDays"].is_null()
        || !rules["worktreeSettledAfterDays"].is_null()
        || ["worktreeOnDelete", "worktreeOnMerge", "worktreeUnchanged"]
            .iter()
            .any(|key| rules[key] == true)
}

fn policy(home: &Path) -> io::Result<Policy> {
    let Some(root) = files::directory(home, Path::new("userdata"))? else {
        return Ok(Policy::default());
    };
    let path = root.join("settings.json");
    if let Err(err) = fs::symlink_metadata(&path) {
        if err.kind() == io::ErrorKind::NotFound {
            return Ok(Policy::default());
        }
        return Err(err);
    }
    let invalid = || io::Error::other("Unsafe or invalid storage settings");
    let (file, id) = open_regular_nofollow(&path).map_err(|_| invalid())?;
    let settings: Value = serde_json::from_reader(io::BufReader::new(&file))?;
    verify_post_read_toctou(&root, &path, &file, &id).map_err(|_| invalid())?;
    let cleanup = &settings["storageCleanup"];
    if !settings.is_object() || (!cleanup.is_null() && !cleanup.is_object()) {
        return Err(invalid());
    }
    let validate = |rules: &Value| -> io::Result<()> {
        days(&rules["worktreeAfterDays"])?;
        if rules["worktreeSettledAfterDays"] != 0 {
            days(&rules["worktreeSettledAfterDays"])?;
        }
        Ok(())
    };
    validate(cleanup)?;
    validate(&settings["worktreeCleanup"]["rules"])?;
    if let Some(projects) = settings["projectSettingsOverrides"].as_object() {
        for project in projects.values() {
            validate(&project["worktreeCleanup"]["rules"])?;
        }
    }
    let worktrees = worktrees_enabled(&settings["worktreeCleanup"], cleanup)
        || settings["projectSettingsOverrides"]
            .as_object()
            .is_some_and(|projects| {
                projects
                    .values()
                    .any(|project| worktrees_enabled(&project["worktreeCleanup"], &Value::Null))
            });
    Ok(Policy {
        browser: days(&cleanup["browserArtifactsAfterDays"])?,
        logs: days(&cleanup["logsAfterDays"])?,
        worktrees,
        settings: crate::vcs_rpc::sanitize_worktree_settings(settings),
    })
}

#[derive(Default)]
struct Tally {
    bytes: u64,
    files: u64,
}

fn sweep(
    home: &Path,
    logs: bool,
    cutoff: SystemTime,
    expected: &Policy,
    preview: bool,
    tally: &mut Tally,
) -> io::Result<()> {
    let relative = if logs {
        "userdata/logs"
    } else {
        "userdata/browser-artifacts"
    };
    let Some(root) = files::directory(home, Path::new(relative))? else {
        return Ok(());
    };
    let pattern = if logs {
        r"^(?:(?:server|boot-service|server-child)\.log|(?:server\.trace|event-loop-stalls)\.ndjson|provider/events(?:\.[A-Za-z0-9_-]+)?\.log)\.[0-9]+$"
    } else {
        r"^browser-screenshot-[a-z0-9-]{1,40}-[a-z0-9]+-[0-9a-f]{8}\.png$"
    };
    let names = Regex::new(pattern).map_err(io::Error::other)?;
    files::visit(&root, logs, |path, meta| {
        let relative = path.strip_prefix(&root).map_err(io::Error::other)?;
        let Some(name) = relative.to_str() else {
            return Ok(());
        };
        if !names.is_match(&name.replace(std::path::MAIN_SEPARATOR, "/"))
            || meta.modified()? >= cutoff
        {
            return Ok(());
        }
        if policy(home)? != *expected {
            return Err(io::Error::other(
                "Storage settings changed during the sweep",
            ));
        }
        files::remove(&root, path, meta, preview)?;
        tally.files += 1;
        tally.bytes += meta.len();
        Ok(())
    })
}

fn entry(kind: &str, outcome: &str, reason: &str, tally: &Tally) -> Value {
    json!({
        "kind":kind,"outcome":outcome,"reason":reason,
        "path":null,"projectPath":null,"threadId":null,"threadTitle":null,
        "bytes":(tally.files>0).then_some(tally.bytes),
        "files":(tally.files>0).then_some(tally.files),
    })
}

fn index_owners(
    sqlite: &SqliteKernel,
    owners: &mut HashMap<String, CheckpointIndexOwner>,
) -> Result<(), GatewayError> {
    use CheckpointIndexOwner::{Deleted, Live};
    if owners.is_empty() {
        return Ok(());
    }
    // thread.deleted drops the scope rows in the same transaction as the tombstone.
    // Recover only scope IDs from those streams. Never use event paths as filesystem roots.
    sqlite
        .read(|db| {
            let mut stmt = db.prepare(
                "SELECT s.scope_id, (t.deleted_at IS NOT NULL OR t.thread_id IS NULL) AND NOT EXISTS (
                    SELECT 1 FROM orchestration_v2_projection_runs r
                    WHERE r.thread_id=s.thread_id AND r.status NOT IN
                        ('completed','failed','interrupted','cancelled','rolled_back')
                 )
                 FROM orchestration_v2_projection_checkpoint_scopes s
                 LEFT JOIN orchestration_v2_projection_threads t USING(thread_id)
                 WHERE t.thread_id IS NOT NULL OR EXISTS (
                     SELECT 1 FROM orchestration_v2_deleted_thread_ids d WHERE d.thread_id=s.thread_id
                 )
                 UNION ALL
                 SELECT DISTINCT c.scope_id, 0 FROM orchestration_v2_projection_checkpoints c
                 JOIN orchestration_v2_projection_threads t USING(thread_id)
                 WHERE t.deleted_at IS NULL AND NOT EXISTS (
                     SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes s
                     WHERE s.scope_id=c.scope_id AND s.thread_id=c.thread_id
                 )
                 UNION ALL
                 SELECT json_extract(e.payload_json,'$.id'), 1
                 FROM orchestration_v2_deleted_thread_ids d
                 CROSS JOIN orchestration_events e
                 WHERE e.aggregate_kind='thread' AND e.stream_id=d.thread_id
                   AND e.application_event_version=2 AND e.event_type='checkpoint-scope.created'
                   AND json_type(e.payload_json,'$.id')='text'
                   AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_threads t
                                   WHERE t.thread_id=d.thread_id AND t.deleted_at IS NULL)",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let scope: String = row.get(0)?;
                let key = format!("{:x}", Sha256::digest(scope.as_bytes()));
                if let Some(owner) = owners.get_mut(&key)
                    && *owner != Live
                {
                    *owner = if row.get::<_, bool>(1)? {
                        Deleted
                    } else {
                        Live
                    };
                }
            }
            Ok(())
        })
        .map_err(|_| unavailable("Could not verify checkpoint index ownership"))
}

fn absent(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(err) if err.kind() == io::ErrorKind::NotFound)
}

pub(super) fn worktree_settings(home: &Path) -> io::Result<Value> {
    Ok(policy(home)?.settings)
}

pub(super) fn lock_existing(path: &Path) -> Option<fs::File> {
    let (file, id) = open_regular_nofollow(path).ok()?;
    file.try_lock().ok()?;
    verify_post_read_toctou(path.parent()?, path, &file, &id).ok()?;
    Some(file)
}

fn collect_index(
    unchanged: impl FnOnce() -> bool,
    dir: &cache::IndexDirectory,
    key: &str,
    path: &Path,
    owner: CheckpointIndexOwner,
    now: SystemTime,
    preview: bool,
) -> io::Result<Option<u64>> {
    if !dir.current() {
        return Ok(None);
    }
    // Match coop-vcs acquisition order. The catalog excludes new scope leases while
    // we check for an existing holder and unlink. Preview never creates lock files.
    let catalog = dir.path.join(".catalog");
    let catalog_guard = if preview && absent(&catalog) {
        None
    } else {
        if !preview && absent(&catalog) {
            match fs::File::create_new(&catalog) {
                Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
                _ => {}
            }
        }
        let Some(lock) = lock_existing(&catalog) else {
            return Ok(None);
        };
        Some(lock)
    };
    let scope = dir.path.join(format!("{key}.scope.lock"));
    let _scope = if absent(&scope) {
        None
    } else {
        let Some(lock) = lock_existing(&scope) else {
            return Ok(None);
        };
        Some(lock)
    };
    if !absent(&dir.path.join(format!("{key}.index.lock"))) || !dir.current() {
        return Ok(None);
    }
    let meta = path.symlink_metadata()?;
    if !owner.eligible(&meta, now) || (catalog_guard.is_none() && !absent(&catalog)) {
        return Ok(None);
    }
    if !unchanged() {
        return Ok(None);
    }
    files::remove(&dir.path, path, &meta, preview)?;
    Ok(Some(meta.len()))
}

fn checkpoint_indexes(
    sqlite: &SqliteKernel,
    now: SystemTime,
    preview: bool,
    entries: &mut Vec<Value>,
) -> Result<u64, GatewayError> {
    let sequence = crate::projection_sql_shell::read_application_sequence(sqlite)?;
    let unchanged =
        || crate::projection_sql_shell::read_application_sequence(sqlite).ok() == Some(sequence);
    let roots = sqlite
        .read(|db| Ok(cache::projects(db)?))
        .map_err(|_| unavailable("Could not read registered projects"))?;
    let dirs = cache::index_directories(roots);
    if dirs.is_empty() {
        return Ok(0);
    }
    let mut owners = HashMap::new();
    let mut candidates = Vec::new();
    let mut tally = Tally::default();
    let mut failed = false;
    for dir in &dirs {
        let result = dir.visit(|key, path, meta| {
            if CheckpointIndexOwner::Deleted.eligible(meta, now) {
                owners.insert(key.to_owned(), CheckpointIndexOwner::Orphan);
                candidates.push((dir, key.to_owned(), path.to_owned(), meta.clone()));
            }
            Ok(())
        });
        failed |= result.is_err();
    }
    index_owners(sqlite, &mut owners)?;
    for (dir, key, path, meta) in candidates {
        let Some(&owner) = owners.get(&key) else {
            continue;
        };
        if !owner.eligible(&meta, now) {
            continue;
        }
        match collect_index(unchanged, dir, &key, &path, owner, now, preview) {
            Ok(Some(bytes)) => {
                tally.files += 1;
                tally.bytes = tally.bytes.saturating_add(bytes);
            }
            Ok(None) => {}
            Err(_) => failed = true,
        }
    }
    let (outcome, reason) = if tally.files == 0 {
        ("kept", "No eligible checkpoint indexes".to_owned())
    } else if preview {
        (
            "kept",
            format!("Dry run: would remove {} checkpoint indexes", tally.files),
        )
    } else {
        (
            "removed",
            format!("Removed {} checkpoint indexes", tally.files),
        )
    };
    let mut item = entry("worktree", outcome, &reason, &tally);
    item["path"] = json!(CHECKPOINT_INDEX_DIR);
    item["bytes"] = json!(tally.bytes);
    item["files"] = json!(tally.files);
    entries.push(item);
    if failed {
        let mut error = entry(
            "worktree",
            "failed",
            "Some checkpoint indexes were inaccessible",
            &Tally::default(),
        );
        error["path"] = json!(CHECKPOINT_INDEX_DIR);
        entries.push(error);
    }
    Ok(if preview { 0 } else { tally.bytes })
}

pub(super) fn run(
    home: &Path,
    sqlite: &SqliteKernel,
    preview: bool,
) -> Result<Value, GatewayError> {
    let started = format_unix_secs_rfc3339(unix_now_secs());
    let now = SystemTime::now();
    let settings = policy(home).map_err(|_| {
        unavailable("ServerSettingsError: could not validate storage cleanup settings")
    })?;
    let mut entries = Vec::new();
    let mut freed = checkpoint_indexes(sqlite, now, preview, &mut entries)?;
    if settings.worktrees {
        let now_ms = now
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let (wt_entries, wt_freed) =
            worktree_cleanup::run(home, sqlite, &settings.settings, preview, now_ms);
        entries.extend(wt_entries);
        if !preview {
            freed += wt_freed;
        }
    }
    for (kind, days) in [
        ("browser-artifacts", settings.browser),
        ("logs", settings.logs),
    ] {
        let Some(days) = days else { continue };
        let cutoff = now
            .checked_sub(Duration::from_secs(days * 86400))
            .ok_or_else(|| unavailable("Invalid storage cutoff"))?;
        let mut tally = Tally::default();
        let result = sweep(home, kind == "logs", cutoff, &settings, preview, &mut tally);
        let (outcome, reason) = match result {
            Err(err) => ("failed", err.to_string()),
            Ok(()) if tally.files == 0 => ("kept", "No expired managed files".into()),
            Ok(()) if preview => (
                "kept",
                format!("Dry run: would remove {} files", tally.files),
            ),
            Ok(()) => ("removed", format!("Removed {} files", tally.files)),
        };
        entries.push(entry(kind, outcome, &reason, &tally));
        if !preview {
            freed += tally.bytes;
        }
    }
    entries.sort_by_key(|entry| match entry["outcome"].as_str() {
        Some("failed") => 0,
        Some("removed") => 1,
        _ => 2,
    });
    let count = |outcome: &str| entries.iter().filter(|e| e["outcome"] == outcome).count();
    Ok(json!({
        "trigger":"manual","startedAt":started,"finishedAt":format_unix_secs_rfc3339(unix_now_secs()),
        "entries":entries,"omittedCount":0,"bytesFreed":freed,
        "counts":{"removed":count("removed"),"kept":count("kept"),"failed":count("failed")},
    }))
}
