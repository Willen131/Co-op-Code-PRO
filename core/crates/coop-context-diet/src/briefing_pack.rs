//! @layer L2
//! @purpose Workspace-contained briefing context packer with exported symbol and 1-hop contract extraction
//! @invariants 2,500-char default cap, 12 focus files, 6 1-hop contracts, 256 KiB read cap, realpath containment
//! @public-surface MAX_BRIEFING_CONTEXT_CHARS, MAX_FOCUS_FILES, MAX_ONE_HOP_FILES, MAX_FILE_READ_BYTES, BuildBriefingContextInput, BriefingPackResult, BriefingPackBuilder, extract_exported_signatures, is_within_workspace_root

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use coop_primitives::strip_win32_verbatim_prefix;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::ContextDietError;

pub const MAX_BRIEFING_CONTEXT_CHARS: usize = 2_500;
pub const MIN_BRIEFING_CONTEXT_CHARS: usize = 400;
pub const MAX_FOCUS_FILES: usize = 12;
pub const MAX_ONE_HOP_FILES: usize = 6;
pub const MAX_FILE_READ_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct BuildBriefingContextInput {
    pub workspace_root: PathBuf,
    pub focus_files: Vec<String>,
    pub allowed_paths: Vec<String>,
    pub max_chars: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefingPackResult {
    pub text: String,
    pub included_files: Vec<String>,
    pub one_hop_files: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BriefingPackBuilder;

fn normalize_comparable_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = strip_win32_verbatim_prefix(&raw);
    let slashed = stripped.replace('\\', "/");
    let trimmed = if slashed.len() > 1 && !(slashed.len() == 3 && slashed.ends_with(":/")) {
        slashed.trim_end_matches('/')
    } else {
        slashed.as_str()
    };
    if cfg!(windows) || is_windows_drive_path(trimmed) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}

fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub fn is_within_workspace_root(candidate: &Path, real_root: &Path) -> bool {
    let norm_cand = normalize_comparable_path(candidate);
    let norm_root = normalize_comparable_path(real_root);
    if norm_cand == norm_root {
        return true;
    }
    let prefix = if norm_root.ends_with('/') {
        norm_root
    } else {
        format!("{norm_root}/")
    };
    norm_cand.starts_with(&prefix)
}

fn relative_posix_path(real_root: &Path, abs_file: &Path) -> String {
    let norm_cand = normalize_comparable_path(abs_file);
    let norm_root = normalize_comparable_path(real_root);
    let raw_cand = strip_win32_verbatim_prefix(&abs_file.to_string_lossy()).replace('\\', "/");
    let root_prefix_len = if norm_root.ends_with('/') {
        norm_root.len()
    } else {
        norm_root.len() + 1
    };
    if norm_cand.len() >= root_prefix_len && raw_cand.is_char_boundary(root_prefix_len) {
        raw_cand[root_prefix_len..].to_owned()
    } else {
        abs_file
            .strip_prefix(real_root)
            .unwrap_or(abs_file)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

fn assert_workspace_relative_file(real_root: &Path, raw_file: &str) -> Result<PathBuf, ContextDietError> {
    let trimmed = raw_file.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || is_windows_drive_path(trimmed)
        || Path::new(trimmed).is_absolute()
    {
        return Err(ContextDietError::WorkspaceEscape {
            message: format!("Focus file \"{raw_file}\" must be a workspace-relative path."),
        });
    }
    if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(ContextDietError::WorkspaceEscape {
            message: format!("Focus file \"{raw_file}\" escapes workspace root."),
        });
    }
    let candidate = real_root.join(trimmed);
    let real_candidate = fs::canonicalize(&candidate).map_err(|_| ContextDietError::InvalidRequest {
        message: format!("Focus file \"{raw_file}\" does not exist in workspace."),
    })?;
    if !is_within_workspace_root(&real_candidate, real_root) {
        return Err(ContextDietError::WorkspaceEscape {
            message: format!("Focus file \"{raw_file}\" resolves outside workspace root."),
        });
    }
    let meta = fs::metadata(&real_candidate)?;
    if !meta.is_file() {
        return Err(ContextDietError::InvalidRequest {
            message: format!("Focus file \"{raw_file}\" is not a regular file."),
        });
    }
    Ok(real_candidate)
}

pub(crate) fn read_bounded_file(abs_path: &Path) -> Result<String, ContextDietError> {
    let file = File::open(abs_path)?;
    let mut buf = Vec::new();
    file.take(MAX_FILE_READ_BYTES as u64).read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn clean_signature_line(line: &str) -> String {
    static BRACE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static ARROW_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let trimmed = line.trim();
    let step1 = BRACE_RE
        .get_or_init(|| Regex::new(r"\s*\{\s*$").ok())
        .as_ref()
        .map_or_else(|| trimmed.to_owned(), |re| re.replace(trimmed, "").into_owned());
    let step2 = ARROW_RE
        .get_or_init(|| Regex::new(r"\s*=>\s*\{.*$").ok())
        .as_ref()
        .map_or(step1.clone(), |re| re.replace(&step1, " => ...").into_owned());
    step2.chars().take(140).collect()
}

pub fn extract_exported_signatures(source: &str) -> Vec<String> {
    static METHOD_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static KEYWORD_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static CLASS_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static DECL_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static CONST_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let method_re = METHOD_RE.get_or_init(|| {
        Regex::new(r"^(?:readonly\s+|public\s+|async\s+|static\s+|get\s+|set\s+)?[a-zA-Z_]\w*\s*(?:<[^>]+>)?\s*\(").ok()
    });
    let keyword_re = KEYWORD_RE
        .get_or_init(|| Regex::new(r"^(?:if|for|while|switch|catch|constructor)\b").ok());
    let class_re = CLASS_RE
        .get_or_init(|| Regex::new(r"^export\s+(?:default\s+)?(?:abstract\s+)?class\s+").ok());
    let decl_re = DECL_RE.get_or_init(|| {
        Regex::new(r"^export\s+(?:(?:async\s+)?function|interface|type|enum)\s+").ok()
    });
    let const_re = CONST_RE.get_or_init(|| {
        Regex::new(r"^export\s+const\s+[A-Za-z_]\w*(?:\s*:\s*[^=]+)?\s*=\s*(?:Schema\.|Effect\.fn|Context\.|Layer\.|\(|async\s*\()").ok()
    });

    let mut signatures = Vec::new();
    let mut in_export_class = false;
    let mut brace_depth: isize = 0;

    for raw in source.lines() {
        if signatures.len() >= 28 {
            break;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('*') {
            continue;
        }
        let opens = raw.matches('{').count() as isize;
        let closes = raw.matches('}').count() as isize;

        if in_export_class {
            if brace_depth == 1
                && method_re.as_ref().is_some_and(|re| re.is_match(trimmed))
                && !keyword_re.as_ref().is_some_and(|re| re.is_match(trimmed))
            {
                signatures.push(format!("  {}", clean_signature_line(trimmed)));
            }
            brace_depth += opens - closes;
            if brace_depth <= 0 {
                in_export_class = false;
            }
            continue;
        }

        if class_re.as_ref().is_some_and(|re| re.is_match(trimmed)) {
            signatures.push(clean_signature_line(trimmed));
            if opens > closes {
                in_export_class = true;
                brace_depth = opens - closes;
            }
            continue;
        }

        if decl_re.as_ref().is_some_and(|re| re.is_match(trimmed))
            || const_re.as_ref().is_some_and(|re| re.is_match(trimmed))
        {
            signatures.push(clean_signature_line(trimmed));
        }
    }
    signatures
}

fn resolve_one_hop_import(from_file: &Path, specifier: &str, real_root: &Path) -> Option<PathBuf> {
    let parent_dir = from_file.parent()?;
    let base = parent_dir.join(specifier);
    let mut candidates = vec![base.clone()];
    if let Some(base_str) = base.to_str() {
        candidates.push(PathBuf::from(format!("{base_str}.ts")));
        candidates.push(PathBuf::from(format!("{base_str}.tsx")));
    }
    candidates.push(base.join("index.ts"));

    for candidate in candidates {
        let Ok(real) = fs::canonicalize(&candidate) else {
            continue;
        };
        if is_within_workspace_root(&real, real_root)
            && fs::metadata(&real).is_ok_and(|m| m.is_file())
        {
            return Some(real);
        }
    }
    None
}

impl BriefingPackBuilder {
    pub fn build(input: &BuildBriefingContextInput) -> Result<BriefingPackResult, ContextDietError> {
        static LOCAL_IMPORT_RE: OnceLock<Option<Regex>> = OnceLock::new();
        static CONTRACT_RE: OnceLock<Option<Regex>> = OnceLock::new();

        let max_chars = input
            .max_chars
            .unwrap_or(MAX_BRIEFING_CONTEXT_CHARS)
            .max(MIN_BRIEFING_CONTEXT_CHARS);
        let focus_list: Vec<&str> = input
            .focus_files
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .take(MAX_FOCUS_FILES)
            .collect();
        let allowed_list: Vec<&str> = input
            .allowed_paths
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();

        if focus_list.is_empty() && allowed_list.is_empty() {
            return Ok(BriefingPackResult {
                text: String::new(),
                included_files: Vec::new(),
                one_hop_files: Vec::new(),
                truncated: false,
            });
        }

        let real_root = fs::canonicalize(&input.workspace_root).map_err(|err| {
            ContextDietError::InvalidRequest {
                message: format!(
                    "Workspace root \"{}\" could not be resolved: {err}",
                    input.workspace_root.display()
                ),
            }
        })?;

        let import_re = LOCAL_IMPORT_RE.get_or_init(|| {
            Regex::new(r#"(?m)^\s*import\s+(?:type\s+)?[\s\S]*?\s+from\s+["'](\.\.?/[^"']+)["']"#).ok()
        });
        let contract_re = CONTRACT_RE.get_or_init(|| {
            Regex::new(r"^export\s+(?:interface|type|enum|const\s+\w+\s*=\s*Schema\.)").ok()
        });

        let mut included_files = Vec::new();
        let mut primary_blocks = Vec::new();
        let mut seen_files = HashSet::new();
        let mut one_hop_queue: Vec<PathBuf> = Vec::new();

        for raw_file in focus_list {
            let abs_file = assert_workspace_relative_file(&real_root, raw_file)?;
            let rel = relative_posix_path(&real_root, &abs_file);
            if !seen_files.insert(rel.clone()) {
                continue;
            }
            included_files.push(rel.clone());
            let source = read_bounded_file(&abs_file)?;
            let sigs = extract_exported_signatures(&source);
            let body = if sigs.is_empty() {
                String::from("(no top-level exported symbols)")
            } else {
                sigs.join("\n")
            };
            primary_blocks.push(format!("### {rel}\n{body}"));

            if let Some(re) = import_re.as_ref() {
                for cap in re.captures_iter(&source) {
                    if one_hop_queue.len() >= MAX_ONE_HOP_FILES {
                        break;
                    }
                    let Some(spec) = cap.get(1).map(|m| m.as_str()) else {
                        continue;
                    };
                    let Some(resolved) = resolve_one_hop_import(&abs_file, spec, &real_root) else {
                        continue;
                    };
                    let hop_rel = relative_posix_path(&real_root, &resolved);
                    if !seen_files.contains(&hop_rel) && !one_hop_queue.contains(&resolved) {
                        one_hop_queue.push(resolved);
                    }
                }
            }
        }

        let mut one_hop_files = Vec::new();
        let mut one_hop_blocks = Vec::new();
        for hop_abs in one_hop_queue {
            let hop_rel = relative_posix_path(&real_root, &hop_abs);
            let source = read_bounded_file(&hop_abs)?;
            let sigs: Vec<String> = extract_exported_signatures(&source)
                .into_iter()
                .filter(|line| contract_re.as_ref().is_some_and(|re| re.is_match(line)))
                .take(8)
                .collect();
            if sigs.is_empty() {
                continue;
            }
            one_hop_files.push(hop_rel.clone());
            one_hop_blocks.push(format!(
                "### {hop_rel} (referenced contract)\n{}",
                sigs.join("\n")
            ));
        }

        let mut sections = Vec::new();
        if !allowed_list.is_empty() {
            sections.push(format!(
                "Allowed edit paths (do NOT modify files outside these patterns): {}",
                allowed_list.join(", ")
            ));
        }
        sections.extend(primary_blocks);
        sections.extend(one_hop_blocks);

        let header = "<briefing_context>";
        let footer = "</briefing_context>";
        let budget = max_chars.saturating_sub(header.len() + footer.len() + 32);
        let mut body = String::new();
        let mut body_chars = 0usize;
        let mut truncated = false;

        for section in sections {
            let sep = if body.is_empty() { "" } else { "\n\n" };
            let sep_chars = sep.len();
            let sec_chars = section.chars().count();
            if body_chars + sep_chars + sec_chars <= budget {
                body.push_str(sep);
                body.push_str(&section);
                body_chars += sep_chars + sec_chars;
            } else {
                let remaining = budget.saturating_sub(body_chars + sep_chars);
                if remaining > 60 {
                    let clipped: String = section.chars().take(remaining).collect();
                    body.push_str(sep);
                    body.push_str(clipped.trim_end());
                    body.push_str("\n... [truncated]");
                } else {
                    body.push_str("\n... [truncated]");
                }
                truncated = true;
                break;
            }
        }

        Ok(BriefingPackResult {
            text: format!("{header}\n{body}\n{footer}"),
            included_files,
            one_hop_files,
            truncated,
        })
    }
}
