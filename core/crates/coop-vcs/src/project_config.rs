//! @layer L1
//! @purpose Safe parser and loader for repository coop-code.json from worktree or git refs.
//! @invariants Rejects symlinks escaping repo root, option-injected refs, path traversal, and oversized files.
//! @public-surface COOP_PROJECT_FILE_NAME, ThreadEnvMode, WorktreeSubmodules, CoopProjectScript, CoopProjectConfig, parse_coop_project_config, load_coop_project_config, load_sparse_patterns_from_ref

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::VcsError;
use crate::json_parse::{JsonValue, parse_json};
use crate::process::run_git_sync_show_file;

pub const COOP_PROJECT_FILE_NAME: &str = "coop-code.json";
pub const COOP_PROJECT_FILE_MAX_BYTES: usize = 256 * 1024;
pub const COOP_PROJECT_FILE_MAX_SCRIPTS: usize = 50;
pub const COOP_PROJECT_FILE_PATH_MAX_LENGTH: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThreadEnvMode {
    Local,
    Worktree,
}

impl ThreadEnvMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Worktree => "worktree",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "local" => Some(Self::Local),
            "worktree" => Some(Self::Worktree),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorktreeSubmodules {
    Recursive,
    TopLevel,
    None,
}

impl WorktreeSubmodules {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Recursive => "recursive",
            Self::TopLevel => "top-level",
            Self::None => "none",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "recursive" => Some(Self::Recursive),
            "top-level" => Some(Self::TopLevel),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoopProjectScript {
    pub name: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub run_on_worktree_create: bool,
    #[serde(default)]
    pub run_on_settle: bool,
    #[serde(default)]
    pub stop_on_settle: bool,
    #[serde(rename = "async", default, skip_serializing_if = "Option::is_none")]
    pub async_run: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    #[serde(default)]
    pub auto_open_preview: bool,
}

impl CoopProjectScript {
    /// Matches contract default: `runOnWorktreeCreate` scripts run asynchronously unless `"async": false`.
    pub const fn is_async(&self) -> bool {
        match self.async_run {
            Some(v) => v,
            None => true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoopProjectConfig {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_thread_env_mode: Option<ThreadEnvMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_submodules: Option<WorktreeSubmodules>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_sparse_patterns_path: Option<String>,
    #[serde(default)]
    pub scripts: Vec<CoopProjectScript>,
}

impl CoopProjectConfig {
    pub fn worktree_create_scripts(&self) -> impl Iterator<Item = &CoopProjectScript> {
        self.scripts.iter().filter(|s| s.run_on_worktree_create)
    }

    pub fn settle_scripts(&self) -> impl Iterator<Item = &CoopProjectScript> {
        self.scripts.iter().filter(|s| s.run_on_settle)
    }
}

fn invalid_config(reason: impl Into<String>) -> VcsError {
    VcsError::InvalidPath {
        path: COOP_PROJECT_FILE_NAME.to_string(),
        reason: reason.into(),
    }
}

fn opt_string(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    max_len: Option<usize>,
    require_non_empty: bool,
) -> Result<Option<String>, VcsError> {
    let Some(val) = obj.get(key) else {
        return Ok(None);
    };
    let JsonValue::String(raw) = val else {
        return Err(invalid_config(format!("field `{key}` must be a string")));
    };
    let trimmed = raw.trim();
    if require_non_empty && trimmed.is_empty() {
        return Err(invalid_config(format!("field `{key}` must not be empty")));
    }
    if let Some(limit) = max_len
        && trimmed.chars().count() > limit
    {
        return Err(invalid_config(format!(
            "field `{key}` exceeds max length {limit}"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

fn opt_bool(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<Option<bool>, VcsError> {
    let Some(val) = obj.get(key) else {
        return Ok(None);
    };
    let JsonValue::Bool(flag) = val else {
        return Err(invalid_config(format!("field `{key}` must be a boolean")));
    };
    Ok(Some(*flag))
}

pub(crate) fn is_safe_repo_rel_path(rel: &str) -> bool {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.starts_with('\\')
        || rel.contains('\\')
        || rel.contains('\0')
        || rel.contains(':')
    {
        return false;
    }
    rel.split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != ".." && !seg.eq_ignore_ascii_case(".git"))
}

fn parse_script(val: &JsonValue, index: usize) -> Result<CoopProjectScript, VcsError> {
    let JsonValue::Object(obj) = val else {
        return Err(invalid_config(format!("scripts[{index}] must be an object")));
    };
    let name = opt_string(obj, "name", None, true)?
        .ok_or_else(|| invalid_config(format!("scripts[{index}].name is required")))?;
    let command = opt_string(obj, "command", None, true)?
        .ok_or_else(|| invalid_config(format!("scripts[{index}].command is required")))?;
    let icon = opt_string(obj, "icon", Some(64), true)?;
    let run_on_worktree_create = opt_bool(obj, "runOnWorktreeCreate")?.unwrap_or(false);
    let run_on_settle = opt_bool(obj, "runOnSettle")?.unwrap_or(false);
    let stop_on_settle = opt_bool(obj, "stopOnSettle")?.unwrap_or(false);
    let async_run = opt_bool(obj, "async")?;
    let preview_url = opt_string(obj, "previewUrl", Some(2048), true)?;
    let auto_open_preview = opt_bool(obj, "autoOpenPreview")?.unwrap_or(false);
    Ok(CoopProjectScript {
        name,
        command,
        icon,
        run_on_worktree_create,
        run_on_settle,
        stop_on_settle,
        async_run,
        preview_url,
        auto_open_preview,
    })
}

pub fn parse_coop_project_config(raw: &str) -> Result<CoopProjectConfig, VcsError> {
    if raw.len() > COOP_PROJECT_FILE_MAX_BYTES {
        return Err(VcsError::OutputLimitExceeded {
            command: COOP_PROJECT_FILE_NAME.to_string(),
            max_bytes: COOP_PROJECT_FILE_MAX_BYTES,
        });
    }
    let parsed = parse_json(raw).map_err(invalid_config)?;
    let JsonValue::Object(root) = parsed else {
        return Err(invalid_config("root value must be a JSON object"));
    };
    let schema = opt_string(&root, "$schema", Some(1024), false)?;
    let icon_path = opt_string(&root, "iconPath", Some(COOP_PROJECT_FILE_PATH_MAX_LENGTH), true)?;
    if let Some(ref p) = icon_path
        && !is_safe_repo_rel_path(p)
    {
        return Err(invalid_config("iconPath must be a safe repo-relative path"));
    }
    let default_thread_env_mode = match opt_string(&root, "defaultThreadEnvMode", Some(32), true)? {
        Some(raw_mode) => Some(ThreadEnvMode::parse(&raw_mode).ok_or_else(|| {
            invalid_config(format!("unsupported defaultThreadEnvMode `{raw_mode}`"))
        })?),
        None => None,
    };
    let worktree_submodules = match opt_string(&root, "worktreeSubmodules", Some(32), true)? {
        Some(raw_sub) => Some(WorktreeSubmodules::parse(&raw_sub).ok_or_else(|| {
            invalid_config(format!("unsupported worktreeSubmodules `{raw_sub}`"))
        })?),
        None => None,
    };
    let worktree_sparse_patterns_path = opt_string(
        &root,
        "worktreeSparsePatternsPath",
        Some(COOP_PROJECT_FILE_PATH_MAX_LENGTH),
        true,
    )?;
    if let Some(ref p) = worktree_sparse_patterns_path
        && !is_safe_repo_rel_path(p)
    {
        return Err(invalid_config(
            "worktreeSparsePatternsPath must be a safe repo-relative path",
        ));
    }
    let scripts = match root.get("scripts") {
        None => Vec::new(),
        Some(JsonValue::Array(items)) => {
            if items.len() > COOP_PROJECT_FILE_MAX_SCRIPTS {
                return Err(invalid_config(format!(
                    "scripts exceeds max count {COOP_PROJECT_FILE_MAX_SCRIPTS}"
                )));
            }
            items
                .iter()
                .enumerate()
                .map(|(idx, item)| parse_script(item, idx))
                .collect::<Result<Vec<_>, _>>()?
        }
        Some(_) => return Err(invalid_config("field `scripts` must be an array")),
    };
    Ok(CoopProjectConfig {
        schema,
        icon_path,
        default_thread_env_mode,
        worktree_submodules,
        worktree_sparse_patterns_path,
        scripts,
    })
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn validate_git_ref(git_ref: &str) -> Result<&str, VcsError> {
    let trimmed = git_ref.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains(':')
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(VcsError::InvalidPath {
            path: git_ref.to_string(),
            reason: "invalid git ref for coop-code.json lookup".to_string(),
        });
    }
    Ok(trimmed)
}

fn read_worktree_config_file(repo_dir: &Path) -> Result<Option<String>, VcsError> {
    let config_path = repo_dir.join(COOP_PROJECT_FILE_NAME);
    let meta = match fs::symlink_metadata(&config_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(VcsError::io(&config_path, e)),
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(VcsError::InvalidPath {
            path: config_path.display().to_string(),
            reason: "coop-code.json must be a regular non-symlink file".to_string(),
        });
    }
    if meta.len() > COOP_PROJECT_FILE_MAX_BYTES as u64 {
        return Err(VcsError::OutputLimitExceeded {
            command: COOP_PROJECT_FILE_NAME.to_string(),
            max_bytes: COOP_PROJECT_FILE_MAX_BYTES,
        });
    }
    let bytes = fs::read(&config_path).map_err(|e| VcsError::io(&config_path, e))?;
    if bytes.len() > COOP_PROJECT_FILE_MAX_BYTES {
        return Err(VcsError::OutputLimitExceeded {
            command: COOP_PROJECT_FILE_NAME.to_string(),
            max_bytes: COOP_PROJECT_FILE_MAX_BYTES,
        });
    }
    let text = String::from_utf8(bytes).map_err(|_| VcsError::InvalidUtf8 {
        context: COOP_PROJECT_FILE_NAME.to_string(),
    })?;
    Ok(Some(text))
}

/// Loads and validates `coop-code.json` either from the working tree root (`git_ref = None`)
/// or directly from a git commit/ref via `git show <ref>:coop-code.json` (`git_ref = Some(...)`).
/// Returns `Ok(None)` when `coop-code.json` is absent.
pub fn load_coop_project_config(
    repo_dir: &Path,
    git_ref: Option<&str>,
) -> Result<Option<CoopProjectConfig>, VcsError> {
    let raw = match git_ref {
        None => read_worktree_config_file(repo_dir)?,
        Some(ref_name) => {
            let safe_ref = validate_git_ref(ref_name)?;
            match run_git_sync_show_file(
                repo_dir,
                safe_ref,
                COOP_PROJECT_FILE_NAME,
                COOP_PROJECT_FILE_MAX_BYTES,
            )? {
                Some(bytes) => Some(String::from_utf8(bytes).map_err(|_| VcsError::InvalidUtf8 {
                    context: format!("{safe_ref}:{COOP_PROJECT_FILE_NAME}"),
                })?),
                None => None,
            }
        }
    };
    raw.as_deref().map(parse_coop_project_config).transpose()
}

/// Safely loads a repository-relative sparse-checkout pattern file from `git show <ref>:<rel_path>`.
pub fn load_sparse_patterns_from_ref(
    repo_dir: &Path,
    git_ref: &str,
    rel_path: &str,
) -> Result<Option<String>, VcsError> {
    let safe_ref = validate_git_ref(git_ref)?;
    if !is_safe_repo_rel_path(rel_path) {
        return Err(VcsError::InvalidPath {
            path: rel_path.to_string(),
            reason: "sparse patterns path must be a safe repo-relative path".to_string(),
        });
    }
    let Some(bytes) =
        run_git_sync_show_file(repo_dir, safe_ref, rel_path, COOP_PROJECT_FILE_MAX_BYTES)?
    else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).map_err(|_| VcsError::InvalidUtf8 {
        context: format!("{safe_ref}:{rel_path}"),
    })?;
    Ok(Some(text))
}
