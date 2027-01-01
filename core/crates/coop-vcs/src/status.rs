use std::path::Path;

use crate::error::VcsError;
use crate::process::GitRunner;
use crate::types::{StatusEntry, WorkspaceStatus};

pub(crate) async fn read_porcelain_status(
    runner: &GitRunner,
    cwd: &Path,
) -> Result<WorkspaceStatus, VcsError> {
    let args = vec![
        "status".to_string(),
        "--porcelain=v2".to_string(),
        "--branch".to_string(),
        "-z".to_string(),
        "--untracked-files=all".to_string(),
    ];
    let env = [("GIT_OPTIONAL_LOCKS", "0".to_string())];
    let out = runner.run_git(cwd, &args, &env, false).await?;
    let raw = out.stdout_str("git status --porcelain=v2")?;
    Ok(parse_porcelain_v2_z(raw))
}

pub(crate) fn to_posix_relative(raw_path: &str) -> Option<String> {
    let normalized = raw_path.replace('\\', "/");
    let stripped = normalized.strip_prefix("./").unwrap_or(&normalized);
    if stripped.is_empty() || stripped.starts_with('/') {
        return None;
    }
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return None;
    }
    if stripped
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == ".." || seg.eq_ignore_ascii_case(".git"))
    {
        return None;
    }
    Some(stripped.to_string())
}

pub(crate) fn parse_porcelain_v2_z(raw: &str) -> WorkspaceStatus {
    let mut head_oid = None;
    let mut branch = None;
    let mut upstream = None;
    let mut ahead = 0u64;
    let mut behind = 0u64;
    let mut entries = Vec::new();

    let tokens: Vec<&str> = raw.split('\0').collect();
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i];
        i += 1;
        if token.is_empty() {
            continue;
        }
        if let Some(oid) = token.strip_prefix("# branch.oid ") {
            head_oid = if oid == "(initial)" {
                None
            } else {
                Some(oid.to_string())
            };
            continue;
        }
        if let Some(head) = token.strip_prefix("# branch.head ") {
            branch = if head == "(detached)" {
                None
            } else {
                Some(head.to_string())
            };
            continue;
        }
        if let Some(up) = token.strip_prefix("# branch.upstream ") {
            upstream = Some(up.to_string());
            continue;
        }
        if let Some(ab) = token.strip_prefix("# branch.ab ") {
            for part in ab.split_whitespace() {
                if let Some(n) = part.strip_prefix('+') {
                    ahead = n.parse::<u64>().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    behind = n.parse::<u64>().unwrap_or(0);
                }
            }
            continue;
        }

        let Some(entry) = parse_status_record(token, &tokens, &mut i) else {
            continue;
        };
        entries.push(entry);
    }

    WorkspaceStatus {
        head_oid,
        branch,
        upstream,
        ahead,
        behind,
        entries,
    }
}

fn parse_status_record(token: &str, tokens: &[&str], idx: &mut usize) -> Option<StatusEntry> {
    let kind = token.as_bytes().first().copied()?;
    let fields = match kind {
        b'1' => 8,
        b'2' => 9,
        b'u' => 10,
        b'?' => 1,
        _ => return None,
    };
    let offset = find_nth_space_end(token, fields)?;
    let path_raw = &token[offset..];
    // Git -z uses slash separators. A literal backslash must never select another file.
    let git_path = |raw: &str| {
        (!raw.contains('\\'))
            .then(|| to_posix_relative(raw))
            .flatten()
    };
    let orig = if kind == b'2' {
        let original = tokens.get(*idx)?;
        *idx += 1;
        Some(git_path(original)?)
    } else {
        None
    };
    let rel_path = git_path(path_raw)?;

    let (status, untracked, staged, unstaged, deleted, orig_path) = if kind == b'?' {
        ("??".to_string(), true, false, true, false, None)
    } else {
        let xy = token.get(2..4).unwrap_or("..");
        let status = xy.replace('.', " ");
        let bytes = xy.as_bytes();
        let x = bytes.first().copied().unwrap_or(b'.');
        let y = bytes.get(1).copied().unwrap_or(b'.');
        let is_del = x == b'D' || y == b'D';
        (status, false, x != b'.', y != b'.', is_del, orig)
    };

    Some(StatusEntry {
        rel_path,
        orig_path,
        status,
        deleted,
        untracked,
        staged,
        unstaged,
    })
}

fn find_nth_space_end(text: &str, n: usize) -> Option<usize> {
    let mut offset = 0;
    for _ in 0..n {
        let pos = text[offset..].find(' ')?;
        offset += pos + 1;
    }
    Some(offset)
}

#[test]
fn porcelain_never_reinterprets_literal_backslashes() {
    let parsed = parse_porcelain_v2_z(
        "? dir\\secret\x002 R. N... 100644 100644 100644 a b R100 bad\\file\0? hidden\0? ok\0",
    );
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].rel_path, "ok");
}
