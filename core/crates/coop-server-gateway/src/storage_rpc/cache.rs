//! Inspect known application caches and clear eligible entries.
use super::{files, invalid, unavailable};
use crate::GatewayError;
use serde_json::{Value, json};
use std::{io, path::Path};

struct Cache {
    id: &'static str,
    relative: &'static str,
    matches: fn(&str) -> bool,
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

const CACHES: [Cache; 5] = [
    Cache {
        id: "modelPrices",
        relative: "userdata",
        matches: |n| n == "usage-model-rates.json",
    },
    Cache {
        id: "pullRequests",
        relative: "caches/pull-requests",
        matches: |n| {
            n.strip_prefix("pr-v2")
                .is_some_and(|k| digest(k.strip_prefix("%3A").unwrap_or(k)))
        },
    },
    Cache {
        id: "registryIndex",
        relative: "caches/acp-registry",
        matches: |n| n == "registry.json",
    },
    Cache {
        id: "appIcons",
        relative: "caches/native-app-icons",
        matches: |n| {
            n.strip_suffix(".png")
                .and_then(|s| s.split_once('-'))
                .is_some_and(|(key, size)| {
                    digest(key) && !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit())
                })
        },
    },
    Cache {
        id: "scratchSessions",
        relative: "scratch",
        matches: |_| true,
    },
];

impl Cache {
    fn scan(&self, home: &Path, clear: bool, preview: bool) -> io::Result<(u64, bool)> {
        let Some(dir) = files::directory(home, Path::new(self.relative))? else {
            return Ok((0, false));
        };
        let recursive = self.id == "scratchSessions";
        let mut bytes = 0;
        files::visit(&dir, recursive, |path, meta| {
            if recursive
                || path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(self.matches)
            {
                if clear {
                    files::remove(&dir, path, meta, preview)?;
                }
                bytes += meta.len();
            }
            Ok(())
        })?;
        Ok((bytes, true))
    }

    fn item(&self, home: &Path, measured: io::Result<(u64, bool)>) -> Value {
        let (bytes, available) = match measured {
            Ok((size, available)) => (Some(size), available),
            Err(_) => (None, false),
        };
        let directory = Path::new(self.relative)
            .iter()
            .fold(home.to_path_buf(), |p, s| p.join(s));
        json!({"id":self.id,"directory":directory,"bytes":bytes,"directoryAvailable":available})
    }
}

pub(super) fn list(home: &Path) -> Value {
    Value::Array(
        CACHES
            .iter()
            .map(|cache| cache.item(home, cache.scan(home, false, false)))
            .collect(),
    )
}

pub(super) fn clear(home: &Path, id: &Value, preview: bool) -> Result<Value, GatewayError> {
    let cache = CACHES
        .iter()
        .find(|c| id == c.id && c.id != "scratchSessions")
        .ok_or_else(|| invalid("CacheStorageError: unknown or protected cache"))?;
    let measured = cache
        .scan(home, true, preview)
        .map_err(|_| unavailable("CacheStorageError: cannot safely clear selected cache"))?;
    Ok(cache.item(
        home,
        if preview {
            Ok(measured)
        } else {
            cache.scan(home, false, false)
        },
    ))
}
