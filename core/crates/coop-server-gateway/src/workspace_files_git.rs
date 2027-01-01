//! Apply repository ignore rules through guarded Git processes.
use super::{Result, Roots, relative, string};
use coop_process_guard::{GuardedChild, SpawnSpec};
use serde_json::{Value, json};
use std::{collections::HashSet, fs, io, path::Path, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) fn git_name(path: &Path) -> bool {
    path.iter().filter_map(|part| part.to_str()).any(|name| {
        let name = name
            .split(':')
            .next()
            .unwrap_or_default()
            .trim_end_matches(['.', ' ']);
        name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case("git~1")
    })
}

pub(super) fn is_metadata(path: &Path) -> io::Result<bool> {
    if git_name(path) {
        return Ok(true);
    }
    for dir in path.ancestors().skip(1) {
        let entry = |name: &str| match fs::symlink_metadata(dir.join(name)) {
            Ok(m) => Ok(Some(m)),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        };
        if entry("HEAD")?.is_some()
            && (entry("commondir")?.is_some()
                || (entry("objects")?.is_some() && entry("refs")?.is_some()))
        {
            return Ok(true);
        }
        if entry(".git")?.is_some_and(|m| m.is_file()) {
            break;
        }
    }
    Ok(false)
}

fn run(root: &Path, args: &[&str], input: &[u8]) -> Option<Vec<u8>> {
    const CAP: u64 = 4 * 1024 * 1024;
    let operation = async {
        let mut child = GuardedChild::spawn(SpawnSpec {
            program: "git".into(),
            args: [
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
            ]
            .into_iter()
            .chain(args.iter().copied())
            .map(Into::into)
            .collect(),
            cwd: Some(root.to_path_buf()),
            env_clear: false,
            envs: vec![
                ("GIT_OPTIONAL_LOCKS".into(), "0".into()),
                ("GIT_TERMINAL_PROMPT".into(), "0".into()),
                ("GIT_NO_LAZY_FETCH".into(), "1".into()),
            ],
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        })
        .ok()?;
        let mut stdin = child.take_stdin()?;
        let mut stdout = child.take_stdout()?.take(CAP + 1);
        let mut stderr = child.take_stderr()?.take(64 * 1024);
        let mut output = Vec::new();
        let mut errors = Vec::new();
        let write = async move {
            stdin.write_all(input).await?;
            stdin.shutdown().await
        };
        let (sent, read, _, status) = tokio::join!(
            write,
            stdout.read_to_end(&mut output),
            stderr.read_to_end(&mut errors),
            child.wait()
        );
        sent.ok()?;
        read.ok()?;
        let status = status.ok()?;
        if output.len() as u64 > CAP
            || !(status.success()
                || (args.first() == Some(&"check-ignore") && status.code() == Some(1)))
        {
            return None;
        }
        Some(output)
    };
    let timed = async {
        tokio::time::timeout(Duration::from_secs(10), operation)
            .await
            .ok()
            .flatten()
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.block_on(timed)
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?
            .block_on(timed)
    }
}

fn records(raw: &[u8]) -> impl Iterator<Item = &str> {
    raw.split(|b| *b == 0)
        .filter(|v| !v.is_empty())
        .filter_map(|v| std::str::from_utf8(v).ok())
}

pub(super) fn listed_worktree(project: &Path, real: &Path) -> bool {
    let parsed = if let Some(bytes) = run(project, &["worktree", "list", "--porcelain", "-z"], &[])
    {
        std::str::from_utf8(&bytes)
            .ok()
            .map(crate::workspace_roots::parse_worktree_porcelain_nul)
    } else if let Some(bytes) = run(project, &["worktree", "list", "--porcelain"], &[]) {
        std::str::from_utf8(&bytes)
            .ok()
            .map(crate::workspace_roots::parse_worktree_porcelain_lines)
    } else {
        None
    };
    parsed.is_some_and(|entries| {
        entries
            .iter()
            .filter_map(|fields| fields.first()?.strip_prefix("worktree "))
            .any(|path| {
                super::validate_path(path).is_ok()
                    && Path::new(path).canonicalize().is_ok_and(|p| p == real)
            })
    })
}

pub(super) fn check_ignore<'a>(
    root: &Path,
    paths: impl Iterator<Item = &'a str>,
    recursive: bool,
) -> Option<HashSet<String>> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    if input.is_empty() {
        return Some(HashSet::new());
    }
    let mut args = vec!["check-ignore", "-z", "--stdin"];
    if recursive {
        args.push("--no-index");
    }
    let output = run(root, &args, &input)?;
    Some(records(&output).map(str::to_owned).collect())
}

pub(super) fn ignored_files(p: &Value, root: &Path, roots: &Roots) -> Result<Value> {
    let query = if p.get("query").is_some() {
        string(p, "query", 256)?.trim().to_lowercase()
    } else {
        String::new()
    };
    let output = run(
        root,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--no-empty-directory",
            "-z",
        ],
        &[],
    )
    .unwrap_or_default();
    let mut paths = records(&output)
        .filter(|s| !s.ends_with('/') && s.to_lowercase().contains(&query))
        .collect::<Vec<_>>();
    paths.sort_unstable();
    let files = paths
        .iter()
        .take(200)
        .filter_map(|name| {
            let rel = relative(name).ok()?;
            let path = root.join(&rel);
            let opened = super::Regular::open(roots, &path, false).ok()?;
            if !opened.path.starts_with(root) || git_name(&opened.path) {
                return None;
            }
            Some(json!({"path":name,"byteLength":opened.id.size}))
        })
        .collect::<Vec<_>>();
    Ok(json!({"files":files,"truncated":paths.len()>200}))
}

#[cfg(test)]
pub(super) fn init(root: &Path) -> bool {
    run(root, &["init", "--quiet"], &[]).is_some()
}
