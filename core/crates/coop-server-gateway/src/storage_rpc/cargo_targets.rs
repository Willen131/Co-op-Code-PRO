//! Cargo creates hard links between build outputs. Hold the slot lock across
//! the complete sweep and unlink only entries below that slot, never the lock.
use super::{cache, cleanup, files};
use crate::mobile_files_fs::is_reparse_or_symlink;
use coop_server_runtime::provider_execution::cargo_slots::{CACHE, LOCK, Pools, SLOTS};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, io, path::Path};

pub(super) const ID: &str = "cargoTargets";

pub(super) fn list(home: &Path) -> Value {
    inspect(home, None).unwrap_or_else(|_| {
        json!({
            "id":ID, "directory":home.join(CACHE), "bytes":null, "directoryAvailable":false,
        })
    })
}

pub(super) fn clear(home: &Path, preview: bool) -> io::Result<Value> {
    let eligible = inspect(home, Some(preview))?;
    Ok(if preview { eligible } else { list(home) })
}

fn inspect(home: &Path, clear: Option<bool>) -> io::Result<Value> {
    let pools = Pools::new(home, &cleanup::worktree_settings(home)?);
    let mut dirs = BTreeSet::new();
    let mut bytes = 0u64;
    for (base, relative) in pools.locations() {
        let Some(root) = files::directory(&base, &relative)? else {
            continue;
        };
        if !dirs.insert(root.clone()) {
            continue;
        }
        for entry in fs::read_dir(&root)? {
            let name = entry?.file_name();
            if !name.to_str().is_some_and(cache::digest) {
                continue;
            }
            for n in 0..SLOTS {
                let relative = Path::new(&name).join(format!("slot-{n}"));
                let Some(slot) = files::directory(&root, &relative)? else {
                    continue;
                };
                let lock = slot.join(LOCK);
                if !lock
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && !is_reparse_or_symlink(&m))
                {
                    continue;
                }
                if let Some(preview) = clear {
                    let Some(_guard) = cleanup::lock_existing(&lock) else {
                        continue;
                    };
                    if preview {
                        bytes = bytes.saturating_add(measure(&slot)?);
                    } else {
                        sweep(&slot)?;
                    }
                } else {
                    bytes = bytes.saturating_add(measure(&slot)?);
                }
            }
        }
    }
    let directory = dirs.first().cloned().unwrap_or_else(|| home.join(CACHE));
    let directory =
        coop_primitives::strip_win32_verbatim_prefix(&directory.to_string_lossy()).into_owned();
    Ok(json!({"id":ID,"directory":directory,"bytes":bytes,"directoryAvailable":dirs.len()==1}))
}

fn measure(slot: &Path) -> io::Result<u64> {
    let mut bytes = 0u64;
    files::visit(slot, true, |path, meta| {
        if path.parent() != Some(slot)
            || !path
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(LOCK))
        {
            bytes = bytes.saturating_add(meta.len());
        }
        Ok(())
    })?;
    Ok(bytes)
}

fn sweep(slot: &Path) -> io::Result<()> {
    for entry in fs::read_dir(slot)? {
        let entry = entry?;
        if entry.file_name().eq_ignore_ascii_case(LOCK) {
            continue;
        }
        let path = entry.path();
        let meta = path.symlink_metadata()?;
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        if path.canonicalize()? != path {
            return Err(io::Error::other("Cargo target changed during cleanup"));
        }
        if meta.is_dir() {
            fs::remove_dir_all(path)?;
        } else if meta.is_file() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}
