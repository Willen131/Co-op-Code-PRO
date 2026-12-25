//! Plan and apply expiration rules for owned storage.
use super::{files, unavailable, worktree_cleanup};
use crate::GatewayError;
use crate::auth::unix_now_secs;
use crate::auth_schema::format_unix_secs_rfc3339;
use crate::mobile_files_fs::{open_regular_nofollow, verify_post_read_toctou};
use coop_sqlite::SqliteKernel;
use regex::Regex;
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Default, PartialEq)]
struct Policy {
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
    let mut freed = 0;
    if settings.worktrees {
        let raw_settings = crate::ws_rpc_settings::SettingsStore::open(home).snapshot();
        let now_ms = now
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let (wt_entries, wt_freed) =
            worktree_cleanup::run(home, sqlite, &raw_settings, preview, now_ms);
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
