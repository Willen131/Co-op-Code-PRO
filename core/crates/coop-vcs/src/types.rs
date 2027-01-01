use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDirLayout {
    pub worktree_root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub is_linked_worktree: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadSnapshot {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub head_oid: Option<String>,
    pub head_ref: Option<String>,
    pub target_ref: Option<String>,
    pub target_oid: Option<String>,
    pub used_fallback: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusEntry {
    pub rel_path: String,
    pub orig_path: Option<String>,
    pub status: String,
    pub deleted: bool,
    pub untracked: bool,
    pub staged: bool,
    pub unstaged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceStatus {
    pub head_oid: Option<String>,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u64,
    pub behind: u64,
    pub entries: Vec<StatusEntry>,
}

impl WorkspaceStatus {
    pub fn is_dirty(&self) -> bool {
        !self.entries.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedCheckpoint {
    pub checkpoint_ref: String,
    pub commit_oid: String,
    pub tree_oid: String,
    pub head_oid: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffFileKind {
    Added,
    Deleted,
    Modified,
    Renamed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFileStat {
    pub path: String,
    pub old_path: Option<String>,
    pub kind: DiffFileKind,
    pub insertions: Option<u64>,
    pub deletions: Option<u64>,
    pub binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointDiff {
    pub from_ref: String,
    pub to_ref: String,
    pub files: Vec<DiffFileStat>,
    pub total_insertions: u64,
    pub total_deletions: u64,
    pub raw_numstat: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineFileEntry {
    pub status: String,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirtySyncReport {
    pub synced_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub skipped_large_files: Vec<String>,
    pub skipped_unsafe_files: Vec<String>,
    pub baseline_head_oid: Option<String>,
    pub baseline_files: BTreeMap<String, BaselineFileEntry>,
}
