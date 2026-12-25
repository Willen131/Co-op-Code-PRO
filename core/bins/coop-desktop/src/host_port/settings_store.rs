//! @layer L4
//! @purpose Atomic JSON settings persistence for desktop userdata files.
//! @invariants Unique temp file + fsync + retry rename on Windows sharing violations; zero unwrap/expect.
//! @public-surface read_client_settings_file, write_client_settings_atomic

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

static SETTINGS_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Reads `<path>` (`client-settings.json`), returning `Value::Null` if absent or malformed.
pub fn read_client_settings_file(path: &Path) -> Value {
    for attempt in 0..2 {
        match fs::read_to_string(path) {
            Ok(raw) => {
                let Ok(Value::Object(mut document)) = serde_json::from_str(&raw) else {
                    return Value::Null;
                };
                return match document.remove("settings") {
                    None => Value::Object(document),
                    Some(settings @ Value::Object(_)) => settings,
                    Some(_) => Value::Null,
                };
            }
            Err(err) if attempt == 0 && err.raw_os_error() == Some(32) => {
                std::thread::yield_now();
            }
            Err(_) => return Value::Null,
        }
    }
    Value::Null
}

/// Atomically writes `payload` to `<path>` using a unique temp file + `sync_all` + rename.
/// On rename failure, removes the temp file and returns `Err` without clobbering existing data.
pub fn write_client_settings_atomic(path: &Path, payload: &Value) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("create settings dir: {e}"))?;
    let encoded = serde_json::to_vec_pretty(payload).map_err(|e| e.to_string())?;
    let seq = SETTINGS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("client-settings.json");
    let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(&encoded)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write temp settings: {err}"));
    }
    let mut last_err = None;
    for attempt in 0..3 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(err) if attempt < 2 && err.raw_os_error() == Some(32) => {
                last_err = Some(err);
                std::thread::yield_now();
            }
            Err(err) => {
                last_err = Some(err);
                break;
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!(
        "replace settings atomically: {}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}
