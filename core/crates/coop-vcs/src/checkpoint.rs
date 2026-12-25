use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::error::VcsError;
use crate::process::{GitRunner, format_alternate_entry};
use crate::types::CapturedCheckpoint;

const CHECKPOINT_REFS_PREFIX: &str = "refs/coop/orchestration-v2/checkpoints";
const AUTHOR_NAME: &str = "Co-op Code";
const AUTHOR_EMAIL: &str = "coop@users.noreply.github.com";
const PACK_COMPANION_ORDER: &[&str] = &[".keep", ".promisor", ".rev", ".idx", ".pack"];

static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn checkpoint_ref_for_scope(scope_id: &str, ordinal: u64) -> String {
    let digest = Sha256::digest(scope_id.as_bytes());
    let hex_full = hex_lower(&digest);
    let scope_key = &hex_full[..32];
    let encoded = URL_SAFE_NO_PAD.encode(scope_key.as_bytes());
    format!("{CHECKPOINT_REFS_PREFIX}/{encoded}/ordinal/{ordinal}")
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn unique_token() -> String {
    let pid = std::process::id();
    let seq = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{pid}-{seq}-{nanos}")
}

struct QuarantineGuard {
    temp_index: PathBuf,
    temp_objdir: PathBuf,
}

impl Drop for QuarantineGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.temp_index);
        let lock_path = PathBuf::from(format!("{}.lock", self.temp_index.to_string_lossy()));
        let _ = fs::remove_file(&lock_path);
        let _ = fs::remove_dir_all(&self.temp_objdir);
    }
}

pub(crate) async fn capture_checkpoint(
    runner: &GitRunner,
    cwd: &Path,
    scope_id: &str,
    ordinal: u64,
) -> Result<CapturedCheckpoint, VcsError> {
    if !runner.is_git_repository(cwd).await? {
        return Err(VcsError::NotAGitRepository {
            path: cwd.to_path_buf(),
        });
    }

    let checkpoint_ref = checkpoint_ref_for_scope(scope_id, ordinal);
    let (git_dir, common_dir) = query_repo_dirs(runner, cwd).await?;
    let head_oid = runner.rev_parse_opt(cwd, "HEAD^{commit}", &[]).await?;

    let token = unique_token();
    let temp_index = common_dir.join(format!("coop-checkpoint-index-{token}"));
    let shared_objects = common_dir.join("objects");
    let temp_objdir = shared_objects.join(format!("tmp_objdir-coop-checkpoint-{token}"));
    fs::create_dir_all(&temp_objdir).map_err(|e| VcsError::io(&temp_objdir, e))?;

    let _guard = QuarantineGuard {
        temp_index: temp_index.clone(),
        temp_objdir: temp_objdir.clone(),
    };

    // Seed temp index read-only from the real index when present so user's index is never touched.
    let real_index = git_dir.join("index");
    if real_index.is_file() {
        fs::copy(&real_index, &temp_index).map_err(|e| VcsError::io(&temp_index, e))?;
    }

    let alternates = build_alternates_env(&shared_objects)?;
    let env = vec![
        ("GIT_INDEX_FILE", temp_index.to_string_lossy().to_string()),
        ("GIT_OBJECT_DIRECTORY", temp_objdir.to_string_lossy().to_string()),
        ("GIT_QUARANTINE_PATH", temp_objdir.to_string_lossy().to_string()),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", alternates),
        ("GIT_AUTHOR_NAME", AUTHOR_NAME.to_string()),
        ("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL.to_string()),
        ("GIT_COMMITTER_NAME", AUTHOR_NAME.to_string()),
        ("GIT_COMMITTER_EMAIL", AUTHOR_EMAIL.to_string()),
    ];

    let iso_cfg = vec![
        "-c".to_string(),
        "core.splitIndex=false".to_string(),
        "-c".to_string(),
        "core.ignorestat=false".to_string(),
        "-c".to_string(),
        "core.sharedIndexExpire=never".to_string(),
        "-c".to_string(),
        "core.safecrlf=false".to_string(),
    ];

    if let Some(ref head) = head_oid {
        let mut rt_args = iso_cfg.clone();
        rt_args.extend(["read-tree".to_string(), "--reset".to_string(), head.clone()]);
        runner.run_git(cwd, &rt_args, &env, false).await?;
    }

    let mut add_args = iso_cfg.clone();
    add_args.extend(["add".to_string(), "-A".to_string(), "--".to_string(), ".".to_string()]);
    let add_out = runner.run_git(cwd, &add_args, &env, true).await?;
    if add_out.code != Some(0) {
        let mut fallback_add = iso_cfg.clone();
        fallback_add.extend(["add".to_string(), "-u".to_string(), "--".to_string(), ".".to_string()]);
        runner.run_git(cwd, &fallback_add, &env, false).await?;
    }

    let mut wt_args = iso_cfg.clone();
    wt_args.push("write-tree".to_string());
    let tree_oid = runner
        .run_git(cwd, &wt_args, &env, false)
        .await?
        .stdout_str("git write-tree")?
        .trim()
        .to_string();
    if tree_oid.is_empty() {
        return Err(VcsError::CheckpointFailed {
            reason: "git write-tree returned an empty tree oid".to_string(),
        });
    }

    let mut ct_args = iso_cfg;
    ct_args.extend(["commit-tree".to_string(), tree_oid.clone()]);
    if let Some(ref head) = head_oid {
        ct_args.extend(["-p".to_string(), head.clone()]);
    }
    ct_args.extend(["-m".to_string(), format!("coop checkpoint ref={checkpoint_ref}")]);
    let commit_oid = runner
        .run_git(cwd, &ct_args, &env, false)
        .await?
        .stdout_str("git commit-tree")?
        .trim()
        .to_string();
    if commit_oid.is_empty() {
        return Err(VcsError::CheckpointFailed {
            reason: "git commit-tree returned an empty commit oid".to_string(),
        });
    }

    publish_quarantine_objects(&temp_objdir, &shared_objects)?;

    let update_args = vec![
        "update-ref".to_string(),
        checkpoint_ref.clone(),
        commit_oid.clone(),
    ];
    runner.run_git(cwd, &update_args, &[], false).await?;

    Ok(CapturedCheckpoint {
        checkpoint_ref,
        commit_oid,
        tree_oid,
        head_oid,
    })
}

async fn query_repo_dirs(runner: &GitRunner, cwd: &Path) -> Result<(PathBuf, PathBuf), VcsError> {
    if let Ok(layout) = crate::fast_read::resolve_git_dir_layout(cwd) {
        return Ok((layout.git_dir, layout.common_dir));
    }
    let args = vec![
        "rev-parse".to_string(),
        "--path-format=absolute".to_string(),
        "--git-dir".to_string(),
        "--git-common-dir".to_string(),
    ];
    let out = runner.run_git(cwd, &args, &[], false).await?;
    let mut lines = out.stdout_str("git rev-parse dirs")?.lines();
    let git_dir = lines.next().ok_or_else(|| VcsError::CheckpointFailed {
        reason: "missing git-dir from rev-parse".to_string(),
    })?;
    let common_dir = lines.next().unwrap_or(git_dir);
    Ok((PathBuf::from(git_dir.trim()), PathBuf::from(common_dir.trim())))
}

fn build_alternates_env(shared_objects: &Path) -> Result<String, VcsError> {
    let mut entries = vec![format_alternate_entry(shared_objects)];
    let alt_file = shared_objects.join("info").join("alternates");
    if let Ok(content) = fs::read_to_string(&alt_file) {
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let path = PathBuf::from(trimmed);
            let abs = if path.is_absolute() {
                path
            } else {
                shared_objects.join(path)
            };
            entries.push(format_alternate_entry(&abs));
        }
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    Ok(entries.join(sep))
}

fn is_hex_lower(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_fanout_bucket(name: &str) -> bool {
    name.len() == 2 && is_hex_lower(name)
}

fn is_loose_object_name(name: &str) -> bool {
    (name.len() == 38 || name.len() == 62) && is_hex_lower(name)
}

fn parse_pack_base(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("pack-")?;
    let hex = rest.strip_suffix(".pack")?;
    if (hex.len() == 40 || hex.len() == 64) && is_hex_lower(hex) {
        Some(&name[..name.len() - 5])
    } else {
        None
    }
}

pub(crate) fn publish_quarantine_objects(
    private_objects: &Path,
    shared_objects: &Path,
) -> Result<Vec<String>, VcsError> {
    let mut published = Vec::new();
    let entries = fs::read_dir(private_objects).map_err(|e| VcsError::io(private_objects, e))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| VcsError::io(private_objects, e))?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name != "pack" && !is_fanout_bucket(name) {
            continue;
        }
        let src_dir = entry.path();
        if !src_dir.is_dir() {
            continue;
        }
        let dst_dir = shared_objects.join(name);
        if !dst_dir.exists() {
            match fs::create_dir(&dst_dir) {
                Ok(()) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if let Ok(meta) = fs::metadata(&src_dir) {
                            let mode = meta.permissions().mode() & 0o7777;
                            let _ = fs::set_permissions(&dst_dir, fs::Permissions::from_mode(mode));
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(VcsError::io(&dst_dir, e)),
            }
        }
        let files = collect_dir_names(&src_dir)?;
        if name != "pack" {
            for fname in files {
                if is_loose_object_name(&fname) {
                    link_or_rename(&src_dir.join(&fname), &dst_dir.join(&fname))?;
                    published.push(format!("{name}/{fname}"));
                }
            }
        } else {
            for fname in &files {
                let Some(base) = parse_pack_base(fname) else {
                    continue;
                };
                if !files.contains(&format!("{base}.idx")) {
                    continue;
                }
                for ext in PACK_COMPANION_ORDER {
                    let companion = format!("{base}{ext}");
                    if files.contains(&companion) {
                        link_or_rename(&src_dir.join(&companion), &dst_dir.join(&companion))?;
                        published.push(format!("pack/{companion}"));
                    }
                }
            }
        }
    }
    Ok(published)
}

fn collect_dir_names(dir: &Path) -> Result<BTreeSet<String>, VcsError> {
    let mut names = BTreeSet::new();
    for entry_res in fs::read_dir(dir).map_err(|e| VcsError::io(dir, e))? {
        let entry = entry_res.map_err(|e| VcsError::io(dir, e))?;
        if let Some(name) = entry.file_name().to_str() {
            names.insert(name.to_string());
        }
    }
    Ok(names)
}

fn link_or_rename(from: &Path, to: &Path) -> Result<(), VcsError> {
    match fs::hard_link(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => {
            if to.exists() {
                return Ok(());
            }
            if matches!(
                e.kind(),
                std::io::ErrorKind::PermissionDenied
                    | std::io::ErrorKind::CrossesDevices
                    | std::io::ErrorKind::Unsupported
                    | std::io::ErrorKind::Other
            ) {
                return fs::rename(from, to).map_err(|re| VcsError::io(to, re));
            }
            Err(VcsError::io(to, e))
        }
    }
}
