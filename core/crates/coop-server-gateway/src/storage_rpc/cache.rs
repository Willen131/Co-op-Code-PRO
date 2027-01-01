//! Inspect known application caches and clear eligible entries.
use super::{cargo_targets, files, invalid, unavailable};
use crate::GatewayError;
use crate::mobile_files_fs::{open_regular_nofollow, verify_post_read_toctou};
use coop_server_runtime::coop_sandbox::cleanup::{
    CHECKPOINT_INDEX_DIR, checkpoint_index_directory,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

struct Cache {
    id: &'static str,
    relative: &'static str,
    matches: fn(&str) -> bool,
}

pub(super) fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn index_key(path: &Path) -> Option<&str> {
    path.file_name()?
        .to_str()?
        .strip_suffix(".index")
        .filter(|key| digest(key))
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
            // Scratch projects can themselves be registered checkouts.
            if recursive
                && index_key(path).is_some()
                && path
                    .parent()
                    .is_some_and(|p| p.ends_with(".git/coop-checkpoint-indexes"))
            {
                return Ok(());
            }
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

fn git_control(path: &Path) -> Option<String> {
    let (file, id) = open_regular_nofollow(path).ok()?;
    if id.size > 8192 {
        return None;
    }
    let mut text = String::new();
    (&file).take(8193).read_to_string(&mut text).ok()?;
    verify_post_read_toctou(path.parent()?, path, &file, &id).ok()?;
    (text.len() <= 8192).then_some(text)
}

pub(super) fn projects(db: &Connection) -> rusqlite::Result<Vec<PathBuf>> {
    let mut query = db.prepare(
        "SELECT DISTINCT workspace_root FROM projection_projects WHERE deleted_at IS NULL",
    )?;
    query
        .query_map([], |row| row.get::<_, String>(0).map(PathBuf::from))?
        .collect()
}

pub(super) struct IndexDirectory {
    pub path: PathBuf,
    project: PathBuf,
}

impl IndexDirectory {
    pub fn current(&self) -> bool {
        checkpoint_index_directory(&self.project, git_control).as_ref() == Some(&self.path)
    }

    pub fn visit(
        &self,
        mut handle: impl FnMut(&str, &Path, &fs::Metadata) -> io::Result<()>,
    ) -> io::Result<()> {
        if !self.current() {
            return Err(io::Error::other("Checkpoint directory changed"));
        }
        files::visit(&self.path, false, |path, meta| {
            let Some(key) = index_key(path) else {
                return Ok(());
            };
            let Ok((file, id)) = open_regular_nofollow(path) else {
                return Ok(());
            };
            if id.size == meta.len()
                && verify_post_read_toctou(&self.path, path, &file, &id).is_ok()
            {
                handle(key, path, meta)?;
            }
            Ok(())
        })
    }
}

pub(super) fn index_directories(roots: Vec<PathBuf>) -> Vec<IndexDirectory> {
    let mut unique = BTreeMap::new();
    for project in roots {
        if let Some(path) = checkpoint_index_directory(&project, git_control) {
            unique.entry(path).or_insert(project);
        }
    }
    unique
        .into_iter()
        .map(|(path, project)| IndexDirectory { path, project })
        .collect()
}

fn index_bytes(sqlite: &coop_sqlite::SqliteKernel) -> io::Result<Option<u64>> {
    let roots = sqlite
        .read(|db| Ok(projects(db)?))
        .map_err(io::Error::other)?;
    let dirs = index_directories(roots);
    let mut bytes = 0u64;
    for dir in &dirs {
        dir.visit(|_, _, meta| {
            bytes = bytes.saturating_add(meta.len());
            Ok(())
        })?;
    }
    Ok((!dirs.is_empty()).then_some(bytes))
}

pub(super) fn list(home: &Path, sqlite: &coop_sqlite::SqliteKernel) -> Value {
    let mut items: Vec<_> = CACHES
        .iter()
        .map(|cache| cache.item(home, cache.scan(home, false, false)))
        .collect();
    let measured = index_bytes(sqlite);
    if !matches!(measured, Ok(None)) {
        // A cross-project total has no single folder to open or clear.
        items.push(json!({
            "id":"scratchSessions","directory":CHECKPOINT_INDEX_DIR,
            "bytes":measured.ok().flatten(),"directoryAvailable":false
        }));
    }
    items.push(cargo_targets::list(home));
    Value::Array(items)
}

pub(super) fn clear(home: &Path, id: &Value, preview: bool) -> Result<Value, GatewayError> {
    if id == cargo_targets::ID {
        return cargo_targets::clear(home, preview)
            .map_err(|_| unavailable("CacheStorageError: cannot safely clear Cargo targets"));
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_rpc::StorageRpc;
    use crate::ws_rpc::WsRpcOutcome;
    use coop_sqlite::SqliteKernel;
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct TempHome(PathBuf);

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn home() -> io::Result<TempHome> {
        let root = std::env::temp_dir().canonicalize()?;
        let path = root.join(format!(".checkpoint-test-{}", crate::auth::random_hex(12)));
        fs::create_dir(&path)?;
        Ok(TempHome(path))
    }

    fn checkout(home: &Path) -> io::Result<PathBuf> {
        let common = home.join("repo/.git");
        let dir = common.join(CHECKPOINT_INDEX_DIR);
        let admin = common.join("worktrees/linked");
        let marker = home.join("linked/.git");
        fs::create_dir_all(&admin)?;
        fs::create_dir_all(&dir)?;
        fs::create_dir(common.join("refs"))?;
        fs::create_dir(common.join("objects"))?;
        fs::create_dir(home.join("linked"))?;
        fs::write(common.join("HEAD"), "ref: refs/heads/main\n")?;
        fs::write(common.join("index"), b"real")?;
        fs::write(&marker, format!("gitdir: {}\n", admin.display()))?;
        fs::write(admin.join("HEAD"), "ref: refs/heads/linked\n")?;
        fs::write(admin.join("gitdir"), format!("{}\n", marker.display()))?;
        fs::write(admin.join("commondir"), "../..\n")?;
        Ok(dir)
    }

    fn index(dir: &Path, scope: &str, age_days: u64) -> io::Result<PathBuf> {
        let path = dir.join(format!("{:x}.index", Sha256::digest(scope.as_bytes())));
        fs::write(&path, scope)?;
        let time = SystemTime::now() - Duration::from_secs(age_days * 86400);
        fs::File::options()
            .write(true)
            .open(&path)?
            .set_times(fs::FileTimes::new().set_modified(time).set_accessed(time))?;
        Ok(path)
    }

    fn unary(rpc: &StorageRpc, method: &str, payload: Value) -> Result<Value, GatewayError> {
        match rpc.dispatch(method, &payload)? {
            WsRpcOutcome::Unary(value) => Ok(value),
            _ => Err(invalid("expected unary storage result")),
        }
    }

    #[test]
    fn shared_indexes_are_counted_once_and_preview_matches_deletion() -> TestResult {
        let temp = home()?;
        let home = &temp.0;
        let dir = checkout(home)?;
        fs::create_dir(home.join("userdata"))?;
        let db = Arc::new(SqliteKernel::open(&home.join("userdata/statev2.sqlite"))?);
        let roots = [home.join("repo"), home.join("linked")];
        db.submit_write(move |tx| {
            for (id, root) in ["p", "wt"].into_iter().zip(roots) {
                tx.execute(
                    "INSERT INTO projection_projects
                     (project_id,title,workspace_root,scripts_json,created_at,updated_at)
                     VALUES (?1,'title',?2,'[]','now','now')",
                    (id, root.to_string_lossy().as_ref()),
                )?;
            }
            tx.execute_batch(
                "INSERT INTO orchestration_v2_projection_threads
                 (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                  created_at,updated_at,payload_json)
                 VALUES ('t','p','title','codex','full-access','default','now','now','{}');
                 INSERT INTO orchestration_v2_projection_checkpoint_scopes
                 (scope_id,thread_id,node_id,kind,ordinal_within_parent,advances_app_run_count,
                  created_at,payload_json) VALUES ('live','t','n','root_run',0,1,'now','{}');
                 INSERT INTO orchestration_v2_deleted_thread_ids(thread_id) VALUES ('deleted');
                 INSERT INTO orchestration_events
                 (event_id,aggregate_kind,stream_id,stream_version,event_type,occurred_at,
                  actor_kind,payload_json,metadata_json,application_event_version)
                 VALUES ('evt','thread','deleted',1,'checkpoint-scope.created','now','provider',
                         json_object('id','gone'),'{}',2),
                        ('evt2','thread','deleted',2,'checkpoint-scope.created','now','provider',
                         json_object('id','live'),'{}',2),
                        ('evt3','thread','deleted',3,'checkpoint-scope.created','now','provider',
                         json_object('id','new'),'{}',2);",
            )?;
            Ok(())
        })?;
        let rpc = StorageRpc::new(home.clone(), db.clone());
        let live = index(&dir, "live", 30)?;
        let fresh = index(&dir, "fresh", 1)?;
        let gone = index(&dir, "gone", 2)?;
        let recent = index(&dir, "new", 0)?;
        let orphan = index(&dir, "orphan", 30)?;
        let touched = index(&dir, "used", 30)?;
        fs::File::options()
            .write(true)
            .open(&touched)?
            .set_times(fs::FileTimes::new().set_accessed(SystemTime::now()))?;
        let locked = index(&dir, "busy", 30)?;
        let lock = fs::File::create_new(locked.with_extension("scope.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let git = index(&dir, "git", 30)?;
        fs::write(git.with_extension("index.lock"), b"git")?;
        fs::write(dir.join(format!("{}.index", "A".repeat(64))), b"ignore")?;
        fs::hard_link(
            home.join("repo/.git/index"),
            dir.join(format!("{}.index", "b".repeat(64))),
        )?;
        let cache = || -> Result<Value, GatewayError> {
            let list = unary(&rpc, "server.listCaches", json!({}))?;
            Ok(list[5].clone())
        };
        let total = cache()?;
        assert_eq!(total["id"], "scratchSessions");
        assert_eq!(total["directory"], CHECKPOINT_INDEX_DIR);
        assert_eq!(total["directoryAvailable"], false);
        assert_eq!(total["bytes"], 33);
        let sweep =
            |preview: bool| unary(&rpc, "server.runStorageCleanup", json!({"dryRun":preview}));
        let preview = sweep(true)?;
        assert_eq!(preview["entries"][0]["path"], CHECKPOINT_INDEX_DIR);
        assert_eq!(preview["entries"][0]["outcome"], "kept");
        assert_eq!(preview["entries"][0]["bytes"], 10);
        assert_eq!(preview["entries"][0]["files"], 2);
        assert_eq!(preview["bytesFreed"], 0);
        assert!(gone.exists() && orphan.exists() && !dir.join(".catalog").exists());
        let catalog = fs::File::create_new(dir.join(".catalog"))?;
        catalog.try_lock().map_err(io::Error::from)?;
        assert_eq!(sweep(true)?["entries"][0]["files"], 0);
        assert_eq!(sweep(false)?["bytesFreed"], 0);
        drop(catalog);
        let actual = sweep(false)?;
        assert_eq!(actual["entries"][0]["outcome"], "removed");
        assert_eq!(actual["entries"][0]["files"], 2);
        assert_eq!(actual["bytesFreed"], 10);
        assert_eq!(cache()?["bytes"], 23);
        assert!(!gone.exists() && !orphan.exists());
        assert!(
            [live, fresh, recent, touched, locked, git]
                .iter()
                .all(|p| p.exists())
        );
        assert_eq!(fs::read(home.join("repo/.git/index"))?, b"real");
        assert_eq!(sweep(false)?["bytesFreed"], 0);
        db.shutdown()?;
        Ok(())
    }

    #[test]
    fn unverified_git_layouts_cannot_redirect_index_cleanup() -> TestResult {
        let temp = home()?;
        let dir = checkout(&temp.0)?;
        let project = temp.0.join("repo");
        let linked = temp.0.join("linked");
        let resolve = |root: &Path| checkpoint_index_directory(root, git_control);
        assert_eq!(resolve(&linked), Some(dir.clone()));
        let nested = project.join("src/subdirectory");
        fs::create_dir_all(&nested)?;
        assert_eq!(resolve(&nested), Some(dir.clone()));
        fs::write(nested.join(".git"), "not a valid Git control file")?;
        assert!(resolve(&nested).is_none());
        fs::write(project.join(".git/worktrees/linked/gitdir"), "../../HEAD")?;
        assert!(resolve(&linked).is_none());
        fs::write(
            linked.join(".git"),
            format!("gitdir: {}", project.join(".git").display()),
        )?;
        assert!(resolve(&linked).is_none());
        fs::write(project.join(".git/commondir"), "..")?;
        assert!(resolve(&project).is_none());
        fs::remove_file(project.join(".git/commondir"))?;
        #[cfg(any(unix, windows))]
        {
            #[cfg(unix)]
            use std::os::unix::fs::symlink as symlink_dir;
            #[cfg(windows)]
            use std::os::windows::fs::symlink_dir;
            let alias = temp.0.join("alias");
            if let Err(err) = symlink_dir(&project, &alias) {
                if cfg!(windows) && err.raw_os_error() == Some(1314) {
                    return Ok(());
                }
                return Err(err.into());
            }
            assert!(resolve(&alias).is_none());
            fs::remove_dir(&dir)?;
            symlink_dir(&linked, &dir)?;
            assert!(resolve(&project).is_none());
        }
        Ok(())
    }
}
