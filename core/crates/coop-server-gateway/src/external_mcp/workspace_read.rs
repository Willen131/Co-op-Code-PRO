//! List, search and read registered workspaces
//! Only validated project roots and bounded public data
use super::*;

fn opt_path(args: &Value) -> Result<&str, McpError> {
    match args.get("path") {
        None | Some(Value::Null) => Ok(""),
        Some(v) => v
            .as_str()
            .filter(|s| s.len() <= MAX_REL_PATH_LEN)
            .ok_or_else(|| error("Invalid `path`.")),
    }
}

fn resolve_read_root(ctx: &ExternalMcpContext, args: &Value) -> Result<PathBuf, McpError> {
    let (pid, tid) = (
        opt_str(args, "projectId", 128)?,
        opt_str(args, "threadId", 128)?,
    );
    if pid.is_none() && tid.is_none() {
        return Err(error("Provide `projectId` or `threadId`."));
    }
    let proj = if let Some(tid) = tid {
        let p = super::super::thread(ctx, tid)?;
        let t = p.get("thread").unwrap_or(&p);
        let t_pid = t["projectId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if pid.is_some() && pid != t_pid {
            return Err(error("`threadId` does not belong to `projectId`."));
        }
        if let Some(wt) = t["worktreePath"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return validate_workspace_path(ctx.shell.home_dir(), &[], wt, true);
        }
        project(
            ctx,
            &json!({"projectId": t_pid.ok_or_else(|| error("Thread has no projectId."))?}),
            false,
        )?
    } else {
        project(ctx, &json!({"projectId":pid}), false)?
    };
    let root = proj["workspaceRoot"]
        .as_str()
        .ok_or_else(|| error("Missing workspaceRoot."))?;
    validate_workspace_path(ctx.shell.home_dir(), project_roots(ctx), root, false)
}

fn slice_lines(
    contents: &str,
    start: usize,
    end_arg: Option<usize>,
) -> (usize, usize, usize, String, bool) {
    const MAX_BYTES: usize = 24 * 1024;
    let lines: Vec<&str> = contents.lines().collect();
    let total = lines.len();
    if total == 0 || start > total {
        return (
            if total == 0 { 0 } else { start },
            total,
            total,
            String::new(),
            false,
        );
    }
    let req_end = end_arg.unwrap_or_else(|| start.saturating_add(199));
    let max_end = start.saturating_add(499);
    let clamped = req_end.min(max_end).min(total);
    let mut truncated = req_end > max_end || (end_arg.is_none() && clamped < total);
    let (mut out, mut last) = (String::new(), start.saturating_sub(1));
    for (idx, line) in lines[start - 1..clamped].iter().enumerate() {
        let (row, sep) = (
            format!("{}: {line}", start + idx),
            usize::from(!out.is_empty()),
        );
        if out.len().saturating_add(sep).saturating_add(row.len()) > MAX_BYTES {
            if out.is_empty() {
                let mut cut = MAX_BYTES.min(row.len());
                while cut > 0 && !row.is_char_boundary(cut) {
                    cut -= 1;
                }
                out.push_str(&row[..cut]);
                last = start + idx;
            }
            truncated = true;
            break;
        }
        if sep == 1 {
            out.push('\n');
        }
        out.push_str(&row);
        last = start + idx;
    }
    (start, last, total, out, truncated)
}

pub(super) async fn read_workspace(
    ctx: &Arc<ExternalMcpContext>,
    _scope: &McpInvocationScope,
    args: Value,
) -> ResultValue {
    let mode = opt_str(&args, "mode", 16)?.ok_or_else(|| error("`mode` is required."))?;
    if !matches!(mode, "list" | "search" | "read" | "batch") {
        return Err(error("Invalid `mode`."));
    }
    if mode != "batch" && args.get("requests").is_some_and(|v| !v.is_null()) {
        return Err(error("`requests` is only valid in `batch` mode."));
    }
    let ctx = Arc::clone(ctx);
    let (shell, mode) = (Arc::clone(&ctx.shell), mode.to_owned());
    tokio::task::spawn_blocking(move || {
        let canon_root = resolve_read_root(&ctx, &args)?;
        if mode == "batch" {
            workspace_batch::read_batch(&shell, &canon_root, &args)
        } else {
            inspect(&shell, &canon_root, &mode, &args)
        }
    })
    .await
    .map_err(|_| error("Workspace read failed."))?
}

pub(super) fn inspect(
    shell: &ShellStore,
    canon_root: &Path,
    mode: &str,
    args: &Value,
) -> ResultValue {
    let root_str = strip_verbatim(canon_root).display().to_string();
    let read_file = |rel_path: &str| {
        workspace_files::inspect_external(
            "projects.readFile",
            &json!({"cwd":root_str,"relativePath":rel_path,"allowMissing":false}),
            canon_root,
            shell.sqlite(),
            workspace_access::protected_name,
        )
        .map_err(gateway_err)
    };
    match mode {
        "list" => {
            let (rel, portable) = safe_relative_path(canon_root, opt_path(args)?, true)?;
            let meta = fs::symlink_metadata(canon_root.join(&rel)).map_err(fs_error)?;
            if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                return Err(forbidden("Target must be a non-symlink directory."));
            }
            let limit = opt_usize(args, "limit", 1, 200)?.unwrap_or(200);
            let res = workspace_files::inspect_external(
                "projects.listEntries",
                &json!({"cwd": root_str, "directoryPath": portable}),
                canon_root,
                shell.sqlite(),
                workspace_access::protected_name,
            )
            .map_err(gateway_err)?;
            let mut entries: Vec<Value> = res["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| {
                    e["path"]
                        .as_str()
                        .is_some_and(|p| safe_relative_path(canon_root, p, false).is_ok())
                })
                .cloned()
                .collect();
            let truncated = res["truncated"].as_bool().unwrap_or(false) || entries.len() > limit;
            entries.truncate(limit);
            Ok(
                json!({"mode":"list","workspaceRoot":root_str,"path":portable,"entries":entries,"truncated":truncated}),
            )
        }
        "search" => {
            let query = args["query"]
                .as_str()
                .filter(|s| !s.is_empty() && s.chars().count() <= 256)
                .ok_or_else(|| error("`query` is required for search mode."))?;
            let (use_regex, limit) = (
                opt_bool(args, "regex", false)?,
                opt_usize(args, "limit", 1, 200)?.unwrap_or(50),
            );
            let pat_src = if use_regex {
                query.to_owned()
            } else {
                regex::escape(query)
            };
            let pattern = RegexBuilder::new(&pat_src)
                .case_insensitive(true)
                .size_limit(2 * 1024 * 1024)
                .build()
                .map_err(|e| error(format!("Invalid regex: {e}")))?;
            let (rel, portable) = safe_relative_path(canon_root, opt_path(args)?, true)?;
            let target = if rel.as_os_str().is_empty() {
                canon_root.to_owned()
            } else {
                canon_root.join(&rel)
            };
            let meta = fs::symlink_metadata(&target).map_err(fs_error)?;
            if is_reparse_or_symlink(&meta) {
                return Err(forbidden("Symlinks are not followed."));
            }
            let (matches, truncated) = if meta.is_dir() {
                let target = target.canonicalize().map_err(fs_error)?;
                if !target.starts_with(canon_root) {
                    return Err(forbidden("Search path escapes workspace"));
                }
                let query_args = json!({"query":query, "limit":limit,
                    "caseSensitive":false, "wholeWord":false, "useRegex":use_regex});
                let res = workspace_files::inspect_external(
                    "projects.searchContents",
                    &query_args,
                    &target,
                    shell.sqlite(),
                    workspace_access::protected_name,
                )
                .map_err(gateway_err)?;
                let hits = res["matches"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| {
                        let mp = m["path"].as_str()?;
                        safe_relative_path(&target, mp, false).ok()?;
                        let mut item = m.clone();
                        if !portable.is_empty() {
                            item["path"] = json!(format!("{portable}/{mp}"));
                        }
                        Some(item)
                    })
                    .collect();
                (hits, res["truncated"].as_bool().unwrap_or(false))
            } else if meta.is_file() {
                let res = read_file(&portable)?;
                let (mut hits, mut trunc) =
                    (Vec::new(), res["truncated"].as_bool().unwrap_or(false));
                for (row, line) in res["contents"]
                    .as_str()
                    .unwrap_or_default()
                    .lines()
                    .enumerate()
                {
                    if !pattern.is_match(line) {
                        continue;
                    }
                    if hits.len() == limit {
                        trunc = true;
                        break;
                    }
                    let end = line.char_indices().nth(512).map_or(line.len(), |(i, _)| i);
                    hits.push(
                        json!({"path":portable,"lineNumber":row+1,"lineContent":&line[..end]}),
                    );
                }
                (hits, trunc)
            } else {
                return Err(forbidden("Target is not a regular file or directory."));
            };
            Ok(
                json!({"mode":"search","workspaceRoot":root_str,"path":portable,"query":query,"regex":use_regex,"matches":matches,"truncated":truncated}),
            )
        }
        _ => {
            let (rel, portable) = safe_relative_path(canon_root, opt_path(args)?, false)?;
            let meta = fs::symlink_metadata(canon_root.join(&rel)).map_err(fs_error)?;
            if is_reparse_or_symlink(&meta) || !meta.is_file() {
                return Err(forbidden("Target must be a regular non-symlink file."));
            }
            let (start, end_arg) = (
                opt_usize(args, "startLine", 1, usize::MAX)?.unwrap_or(1),
                opt_usize(args, "endLine", 1, usize::MAX)?,
            );
            if end_arg.is_some_and(|e| e < start) {
                return Err(error("`endLine` must be >= `startLine`."));
            }
            let res = read_file(&portable)?;
            let (s, e, total, content, sliced_trunc) =
                slice_lines(res["contents"].as_str().unwrap_or_default(), start, end_arg);
            Ok(
                json!({"mode":"read","workspaceRoot":root_str,"path":portable,"startLine":s,"endLine":e,"totalLines":total,"byteLength":res["byteLength"],"truncated":res["truncated"].as_bool().unwrap_or(false)||sliced_trunc,"content":content}),
            )
        }
    }
}
