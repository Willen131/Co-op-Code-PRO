//! Stale pending/partial attachment GC and tombstoned checkpoint ref GC (`--no-deref`).

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::UNIX_EPOCH;

use coop_vcs::checkpoint_ref_for_scope;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::SandboxError;
use crate::fs_util::is_symlink_or_reparse_point;

pub const PENDING_ATTACHMENT_MAX_AGE_MS: u64 = 24 * 60 * 60 * 1_000;
pub const PARTIAL_UPLOAD_MAX_AGE_MS: u64 = 60 * 60 * 1_000;
const PENDING_PREFIX: &str = "pending-";
pub const CHECKPOINT_INDEX_DIR: &str = "coop-checkpoint-indexes";

fn local_directory(path: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return None;
    }
    if !path.is_absolute() || path.parent().is_none() {
        return None;
    }
    let mut current = PathBuf::new();
    for part in path.components() {
        if matches!(part, Component::ParentDir) {
            return None;
        }
        current.push(part);
        if let Component::Normal(name) = part {
            #[cfg(windows)]
            if name.to_str()?.ends_with([' ', '.']) || name.to_str()?.contains(':') {
                return None;
            }
            #[cfg(not(windows))]
            let _ = name;
            let meta = current.symlink_metadata().ok()?;
            if !meta.is_dir() || is_symlink_or_reparse_point(&meta) {
                return None;
            }
        }
    }
    current.canonicalize().ok()
}

fn control_target(base: &Path, value: &str) -> Option<PathBuf> {
    let raw = value.trim_end_matches(['\r', '\n']);
    if raw.is_empty() || raw.contains(['\r', '\n', '\0']) {
        return None;
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Some(path.to_owned());
    }
    // Only leading parents are safe to fold: base was checked component by component.
    let mut target = base.to_owned();
    let mut leading = true;
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if leading && target.pop() => {}
            Component::Normal(name) => {
                leading = false;
                target.push(name);
            }
            _ => return None,
        }
    }
    Some(target)
}

fn project_root(path: &Path) -> Option<PathBuf> {
    let root = local_directory(path)?;
    if root
        .components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return None;
    }
    Some(root)
}

fn valid_head(raw: &str) -> bool {
    let head = raw.trim_end_matches(['\r', '\n']);
    if let Some(reference) = head.strip_prefix("ref: refs/") {
        return !reference.contains("..")
            && !reference.chars().any(char::is_control)
            && reference
                .split('/')
                .all(|part| !part.is_empty() && !part.starts_with('.'));
    }
    matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Accept only a project checkout or a linked worktree with reciprocal Git control files.
/// The caller supplies bounded, no-follow reads with platform-specific file identity checks.
pub fn checkpoint_index_directory(
    registered: &Path,
    read: impl Fn(&Path) -> Option<String>,
) -> Option<PathBuf> {
    let mut project = project_root(registered)?;
    let (marker, meta) = loop {
        project.parent()?;
        let marker = project.join(".git");
        match marker.symlink_metadata() {
            Ok(meta) => break (marker, meta),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                project.pop();
            }
            Err(_) => return None,
        }
    };
    if is_symlink_or_reparse_point(&meta) {
        return None;
    }
    let common = if meta.is_dir() {
        marker
    } else if meta.is_file() {
        let pointer = read(&marker)?;
        let admin = local_directory(&control_target(
            &project,
            pointer.strip_prefix("gitdir: ")?,
        )?)?;
        let worktrees = admin.parent()?;
        let common = worktrees.parent()?;
        if !worktrees.ends_with("worktrees") || !common.ends_with(".git") {
            return None;
        }
        project_root(common.parent()?)?;
        let relative = control_target(&admin, &read(&admin.join("commondir"))?)?;
        let backlink = control_target(&admin, &read(&admin.join("gitdir"))?)?;
        if !valid_head(&read(&admin.join("HEAD"))?)
            || local_directory(&relative)? != common
            || !backlink.ends_with(".git")
            || project_root(backlink.parent()?)? != project
        {
            return None;
        }
        common.to_owned()
    } else {
        return None;
    };
    if !matches!(common.join("commondir").symlink_metadata(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound)
    {
        return None;
    }
    if !valid_head(&read(&common.join("HEAD"))?) {
        return None;
    }
    for child in ["objects", "refs", CHECKPOINT_INDEX_DIR] {
        let path = common.join(child);
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_dir() || is_symlink_or_reparse_point(&meta) || path.canonicalize().ok()? != path
        {
            return None;
        }
    }
    Some(common.join(CHECKPOINT_INDEX_DIR))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachmentSweepReport {
    pub deleted_pending: usize,
    pub deleted_partial: usize,
    pub bytes_freed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TombstonedCheckpointTarget {
    pub repo_cwd: PathBuf,
    pub thread_id: String,
    pub scope_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointRefSweepReport {
    pub deleted_refs: Vec<String>,
}

fn is_hex_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (idx, &ch) in b.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_valid_pending_attachment_name(entry: &str) -> bool {
    let lower = entry.to_ascii_lowercase();
    if !lower.starts_with(PENDING_PREFIX) || entry.contains(['/', '\\']) {
        return false;
    }
    let without_sidecar_txt = if let Some(stem) = lower.strip_suffix(".txt")
        && stem.contains('.')
    {
        stem
    } else {
        lower.as_str()
    };
    let Some((id, _ext)) = without_sidecar_txt.rsplit_once('.') else {
        return false;
    };
    if id.is_empty() || id.contains('.') {
        return false;
    }
    let Some(after_prefix) = id.strip_prefix(PENDING_PREFIX) else {
        return false;
    };
    if after_prefix.len() == 36 {
        return is_hex_uuid(after_prefix);
    }
    if after_prefix.len() > 37 && after_prefix.as_bytes()[36] == b'-' {
        let uuid = &after_prefix[..36];
        let ext_suffix = &after_prefix[37..];
        return is_hex_uuid(uuid)
            && !ext_suffix.is_empty()
            && ext_suffix.len() <= 10
            && ext_suffix.bytes().all(|c| c.is_ascii_alphanumeric());
    }
    false
}

fn mtime_millis(meta: &fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| u64::try_from(d.as_millis()).ok())
}

pub fn sweep_stale_pending_attachments(
    attachments_dir: &Path,
    now_ms: u64,
) -> Result<AttachmentSweepReport, SandboxError> {
    let mut report = AttachmentSweepReport::default();
    let rd = match fs::read_dir(attachments_dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(source) => {
            return Err(SandboxError::Io {
                operation: "read_dir",
                path: attachments_dir.to_path_buf(),
                source,
            });
        }
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_partial = name.ends_with(".part");
        if !is_partial && !is_valid_pending_attachment_name(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_symlink_or_reparse_point(&meta) || !meta.is_file() {
            continue;
        }
        let Some(mtime) = mtime_millis(&meta) else {
            continue;
        };
        let max_age = if is_partial {
            PARTIAL_UPLOAD_MAX_AGE_MS
        } else {
            PENDING_ATTACHMENT_MAX_AGE_MS
        };
        if now_ms.saturating_sub(mtime) > max_age && fs::remove_file(&path).is_ok() {
            if is_partial {
                report.deleted_partial += 1;
            } else {
                report.deleted_pending += 1;
            }
            report.bytes_freed = report.bytes_freed.saturating_add(meta.len());
        }
    }
    Ok(report)
}

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode_no_pad(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64URL_ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(BASE64URL_ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64URL_ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(BASE64URL_ALPHABET[(triple & 0x3f) as usize] as char);
        }
    }
    out
}

pub fn tombstoned_ref_prefixes(thread_id: &str, scope_ids: &[String]) -> HashSet<String> {
    let mut prefixes = HashSet::new();
    prefixes.insert(format!(
        "refs/coop/checkpoints/{}/turn/",
        base64url_encode_no_pad(thread_id.as_bytes())
    ));
    for scope_id in scope_ids {
        let zero_ref = checkpoint_ref_for_scope(scope_id, 0);
        if let Some(prefix) = zero_ref.strip_suffix('0') {
            prefixes.insert(prefix.to_owned());
        }
    }
    prefixes
}

pub fn is_valid_checkpoint_ordinal(segment: &str) -> bool {
    if segment == "0" {
        return true;
    }
    let bytes = segment.as_bytes();
    !bytes.is_empty() && matches!(bytes[0], b'1'..=b'9') && bytes.iter().all(u8::is_ascii_digit)
}

fn clean_git_command(cwd: &Path) -> Command {
    let mut cmd = coop_process_guard::silent_tokio_command("git");
    cmd.args(["-c", "core.hooksPath=/dev/null"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1");
    cmd.arg("-C").arg(cwd);
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(var);
    }
    cmd
}

pub async fn clean_tombstoned_checkpoint_refs(
    target: &TombstonedCheckpointTarget,
) -> Result<CheckpointRefSweepReport, SandboxError> {
    if !target.repo_cwd.exists() {
        return Ok(CheckpointRefSweepReport::default());
    }
    let prefixes = tombstoned_ref_prefixes(&target.thread_id, &target.scope_ids);
    let list_out = clean_git_command(&target.repo_cwd)
        .args([
            "for-each-ref",
            "--format=%(refname)",
            "refs/coop/checkpoints/",
            "refs/coop/orchestration-v2/checkpoints/",
        ])
        .output()
        .await
        .map_err(|source| SandboxError::Io {
            operation: "git for-each-ref",
            path: target.repo_cwd.clone(),
            source,
        })?;
    if !list_out.status.success() {
        return Err(SandboxError::GitCommandFailed {
            command: String::from("git for-each-ref"),
            detail: String::from_utf8_lossy(&list_out.stderr).trim().to_owned(),
        });
    }
    let stdout = String::from_utf8_lossy(&list_out.stdout);
    let matched: Vec<String> = stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let slash = trimmed.rfind('/')?;
            let prefix = &trimmed[..=slash];
            let ordinal = &trimmed[slash + 1..];
            (prefixes.contains(prefix) && is_valid_checkpoint_ordinal(ordinal))
                .then(|| trimmed.to_owned())
        })
        .collect();
    if matched.is_empty() {
        return Ok(CheckpointRefSweepReport::default());
    }
    let mut child = clean_git_command(&target.repo_cwd)
        .args(["update-ref", "--no-deref", "-z", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| SandboxError::Io {
            operation: "git update-ref",
            path: target.repo_cwd.clone(),
            source,
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        let mut payload = Vec::new();
        for r in &matched {
            payload.extend_from_slice(b"delete ");
            payload.extend_from_slice(r.as_bytes());
            payload.extend_from_slice(b"\0\0");
        }
        stdin
            .write_all(&payload)
            .await
            .map_err(|source| SandboxError::Io {
                operation: "git update-ref stdin",
                path: target.repo_cwd.clone(),
                source,
            })?;
    }
    let update_out = child
        .wait_with_output()
        .await
        .map_err(|source| SandboxError::Io {
            operation: "git update-ref wait",
            path: target.repo_cwd.clone(),
            source,
        })?;
    if !update_out.status.success() {
        return Err(SandboxError::GitCommandFailed {
            command: String::from("git update-ref --no-deref"),
            detail: String::from_utf8_lossy(&update_out.stderr)
                .trim()
                .to_owned(),
        });
    }
    Ok(CheckpointRefSweepReport {
        deleted_refs: matched,
    })
}
