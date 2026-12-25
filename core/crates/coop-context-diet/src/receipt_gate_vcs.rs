//! @layer L2
//! @purpose Allowed-path glob matching, exported symbol summary, receipt formatting and VCS net diff
//! @invariants [Verified Receipt] capped at 220 chars; realpath containment and 256 KiB symbol read cap
//! @public-surface glob_pattern_to_regex, find_out_of_scope_files, format_verified_receipt_text, capture_workspace_baseline_snapshot, compute_net_workspace_changes

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

use coop_vcs::{BaselineFileEntry, VcsEngine};
use regex::{Regex, RegexBuilder};
use sha2::{Digest, Sha256};

use crate::briefing_pack::{
    MAX_FILE_READ_BYTES, extract_exported_signatures, is_within_workspace_root, read_bounded_file,
};
use crate::error::ContextDietError;
use crate::receipt_gate::{
    MAX_RECEIPT_TEXT_CHARS, NetWorkspaceChanges, ScopeStatus, SubagentVerifiedReceipt,
    VerifyStatus, WorkspaceBaselineSnapshot,
};

pub fn glob_pattern_to_regex(pattern: &str) -> Option<Regex> {
    let normalized = pattern.trim().replace('\\', "/");
    let norm = normalized.strip_prefix("./").unwrap_or(&normalized);
    if norm.is_empty() {
        return None;
    }
    if norm.ends_with('/') {
        let escaped = regex::escape(norm);
        return RegexBuilder::new(&format!("^{escaped}.*$"))
            .case_insensitive(true)
            .build()
            .ok();
    }
    let chars: Vec<char> = norm.chars().collect();
    let mut regex_str = String::from("^");
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '*' && chars.get(i + 1) == Some(&'*') {
            regex_str.push_str(".*");
            i += if chars.get(i + 2) == Some(&'/') { 3 } else { 2 };
            continue;
        }
        match ch {
            '*' => regex_str.push_str("[^/]*"),
            '?' => regex_str.push_str("[^/]"),
            other => {
                let mut buf = [0u8; 4];
                regex_str.push_str(&regex::escape(other.encode_utf8(&mut buf)));
            }
        }
        i += 1;
    }
    regex_str.push_str("(?:/.*)?$");
    RegexBuilder::new(&regex_str).case_insensitive(true).build().ok()
}

pub fn find_out_of_scope_files(changed_files: &[String], allowed_paths: &[String]) -> Vec<String> {
    if allowed_paths.is_empty() {
        return Vec::new();
    }
    let matchers: Vec<Regex> = allowed_paths
        .iter()
        .filter_map(|p| glob_pattern_to_regex(p))
        .collect();
    if matchers.is_empty() {
        return Vec::new();
    }
    changed_files
        .iter()
        .filter(|file| {
            let normalized = file.replace('\\', "/");
            let norm = normalized.strip_prefix("./").unwrap_or(&normalized);
            !matchers.iter().any(|re| re.is_match(norm))
        })
        .cloned()
        .collect()
}

pub(crate) fn summarize_exported_symbols(
    workspace_root: &Path,
    changed_files: &[String],
) -> Option<String> {
    static EXT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static NAME_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let ext_re = EXT_RE.get_or_init(|| Regex::new(r"\.(?:ts|tsx|js|mjs)$").ok());
    let name_re = NAME_RE.get_or_init(|| {
        Regex::new(r"^export\s+(?:async\s+)?(?:function|class|interface|type|const|enum)\s+(\w+)")
            .ok()
    });
    let real_root = fs::canonicalize(workspace_root).ok()?;
    let mut names = Vec::new();
    for rel in changed_files.iter().take(4) {
        if !ext_re.as_ref().is_some_and(|re| re.is_match(rel)) {
            continue;
        }
        let abs = workspace_root.join(rel);
        let Ok(lstat) = fs::symlink_metadata(&abs) else {
            continue;
        };
        if lstat.file_type().is_symlink()
            || !lstat.is_file()
            || lstat.len() > MAX_FILE_READ_BYTES as u64
        {
            continue;
        }
        let Ok(real_abs) = fs::canonicalize(&abs) else {
            continue;
        };
        if !is_within_workspace_root(&real_abs, &real_root) {
            continue;
        }
        let Ok(source) = read_bounded_file(&real_abs) else {
            continue;
        };
        for sig in extract_exported_signatures(&source).into_iter().take(2) {
            if names.len() >= 4 {
                break;
            }
            if let Some(name) = name_re
                .as_ref()
                .and_then(|re| re.captures(&sig))
                .and_then(|cap| cap.get(1))
                .map(|m| m.as_str().to_owned())
            {
                names.push(name);
            }
        }
    }
    if names.is_empty() {
        None
    } else {
        Some(names.join(", "))
    }
}

pub fn format_verified_receipt_text(receipt: &SubagentVerifiedReceipt) -> String {
    let mut parts = vec![format!(
        "files={} (+{}/-{})",
        receipt.changed_file_count, receipt.insertions, receipt.deletions
    )];
    match receipt.scope_status {
        ScopeStatus::Violation => {
            let listed = receipt
                .out_of_scope_files
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let more = if receipt.out_of_scope_files.len() > 3 {
                format!(" +{}", receipt.out_of_scope_files.len() - 3)
            } else {
                String::new()
            };
            parts.push(format!("[SCOPE_VIOLATION] out-of-scope: {listed}{more}"));
        }
        ScopeStatus::Clean => parts.push(String::from("scope=clean")),
        ScopeStatus::Unchecked => {}
    }
    match receipt.verify_status {
        VerifyStatus::Passed => parts.push(String::from("verify=pass(0)")),
        VerifyStatus::Failed => {
            parts.push(format!("verify=FAIL(exit={})", receipt.verify_exit_code.unwrap_or(1)));
        }
        VerifyStatus::Skipped => {}
    }
    if receipt.folded_estimated_tokens_saved > 0 {
        parts.push(format!("diet=~{}tok saved", receipt.folded_estimated_tokens_saved));
    }
    if let Some(exports) = receipt.exported_symbol_summary.as_deref() {
        parts.push(format!("exports={exports}"));
    }
    let line = format!("[Verified Receipt] {}", parts.join(" | "));
    if line.chars().count() <= MAX_RECEIPT_TEXT_CHARS {
        line
    } else {
        let clipped: String = line.chars().take(MAX_RECEIPT_TEXT_CHARS - 3).collect();
        format!("{}...", clipped.trim_end())
    }
}

fn hash_workspace_file(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push(HEX[usize::from(b >> 4)] as char);
        hex.push(HEX[usize::from(b & 0x0f)] as char);
    }
    Some(hex)
}

pub async fn capture_workspace_baseline_snapshot(
    vcs: &VcsEngine,
    workspace_root: &Path,
) -> Result<WorkspaceBaselineSnapshot, ContextDietError> {
    let status = vcs.read_porcelain_status(workspace_root).await?;
    let mut files = BTreeMap::new();
    for entry in status.entries {
        let sha256 = if entry.deleted {
            None
        } else {
            hash_workspace_file(&workspace_root.join(&entry.rel_path))
        };
        files.insert(
            entry.rel_path,
            BaselineFileEntry {
                status: entry.status,
                sha256,
            },
        );
    }
    Ok(WorkspaceBaselineSnapshot {
        head_oid: status.head_oid,
        files,
    })
}

pub async fn compute_net_workspace_changes(
    vcs: &VcsEngine,
    baseline: &WorkspaceBaselineSnapshot,
    workspace_root: &Path,
) -> Result<NetWorkspaceChanges, ContextDietError> {
    let current = capture_workspace_baseline_snapshot(vcs, workspace_root).await?;
    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut deleted = Vec::new();
    let mut all_set = BTreeSet::new();

    for (path, cur) in &current.files {
        match baseline.files.get(path) {
            None => {
                if cur.status.contains('D') {
                    deleted.push(path.clone());
                } else if cur.status == "??" || cur.status.contains('A') {
                    added.push(path.clone());
                } else {
                    modified.push(path.clone());
                }
                all_set.insert(path.clone());
            }
            Some(base) if base.status != cur.status || base.sha256 != cur.sha256 => {
                if cur.status.contains('D') {
                    deleted.push(path.clone());
                } else {
                    modified.push(path.clone());
                }
                all_set.insert(path.clone());
            }
            Some(_) => {}
        }
    }

    for (path, base) in &baseline.files {
        if !current.files.contains_key(path) {
            if base.status == "??" {
                deleted.push(path.clone());
            } else {
                modified.push(path.clone());
            }
            all_set.insert(path.clone());
        }
    }

    let (insertions, deletions) =
        collect_net_line_stats(workspace_root, baseline.head_oid.as_deref(), &all_set, &added)
            .await;

    Ok(NetWorkspaceChanges {
        added,
        modified,
        deleted,
        all_changed: all_set.into_iter().collect(),
        insertions,
        deletions,
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangedFileStat {
    pub path: String,
    pub insertions: u64,
    pub deletions: u64,
    pub binary: bool,
}

pub fn parse_git_numstat(raw: &str) -> Vec<ChangedFileStat> {
    let mut stats = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(3, '\t');
        let (Some(ins_s), Some(del_s), Some(path_s)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = path_s.trim().replace('\\', "/");
        if path.is_empty() {
            continue;
        }
        let binary = ins_s == "-" || del_s == "-";
        let insertions = if binary { 0 } else { ins_s.parse::<u64>().unwrap_or(0) };
        let deletions = if binary { 0 } else { del_s.parse::<u64>().unwrap_or(0) };
        stats.push(ChangedFileStat {
            path,
            insertions,
            deletions,
            binary,
        });
    }
    stats
}

async fn collect_net_line_stats(
    workspace_root: &Path,
    baseline_head_oid: Option<&str>,
    all_changed: &BTreeSet<String>,
    added: &[String],
) -> (u64, u64) {
    if all_changed.is_empty() {
        return (0, 0);
    }
    let mut cmd = tokio::process::Command::new("git");
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args([
        "-c",
        "core.quotepath=false",
        "diff",
        "--numstat",
        "--no-renames",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
    ]);
    if let Some(head) = baseline_head_oid.filter(|h| !h.trim().is_empty()) {
        cmd.arg(head);
    } else {
        cmd.arg("--cached");
    }
    cmd.arg("--").current_dir(workspace_root);

    let mut insertions = 0u64;
    let mut deletions = 0u64;
    let mut seen_paths = BTreeSet::new();
    if let Ok(output) = cmd.output().await
        && output.status.success()
    {
        let raw = String::from_utf8_lossy(&output.stdout);
        for stat in parse_git_numstat(&raw) {
            if all_changed.contains(&stat.path) {
                insertions = insertions.saturating_add(stat.insertions);
                deletions = deletions.saturating_add(stat.deletions);
                seen_paths.insert(stat.path);
            }
        }
    }
    for rel in added {
        if seen_paths.contains(rel) {
            continue;
        }
        if let Some(lines) = count_untracked_text_lines(&workspace_root.join(rel)) {
            insertions = insertions.saturating_add(lines);
        }
    }
    (insertions, deletions)
}

fn count_untracked_text_lines(path: &Path) -> Option<u64> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_FILE_READ_BYTES as u64 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    if bytes.is_empty() {
        return Some(0);
    }
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count() as u64;
    Some(if bytes.last() == Some(&b'\n') {
        newlines
    } else {
        newlines.saturating_add(1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_git_numstat_handles_text_and_binary_rows() {
        let sample = "12\t3\tsrc/lib.rs\n-\t-\tassets/logo.png\n0\t5\tREADME.md\n";
        let stats = parse_git_numstat(sample);
        assert_eq!(stats.len(), 3);
        assert_eq!(stats[0], ChangedFileStat { path: String::from("src/lib.rs"), insertions: 12, deletions: 3, binary: false });
        assert_eq!(stats[1], ChangedFileStat { path: String::from("assets/logo.png"), insertions: 0, deletions: 0, binary: true });
        assert_eq!(stats[2], ChangedFileStat { path: String::from("README.md"), insertions: 0, deletions: 5, binary: false });
    }
}
