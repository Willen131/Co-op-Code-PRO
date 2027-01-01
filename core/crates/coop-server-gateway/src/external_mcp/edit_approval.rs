//! Bind batch approval to the complete operation list and the prior file contents.
use super::*;

pub(super) async fn approve_edit(
    ctx: &ExternalMcpContext,
    session: &direct::Session,
    mut args: Value,
    prompt: &str,
    deadline: Instant,
) -> Result<Option<Value>, McpError> {
    // Persist the request first. Timing out its creation could lose the retry ID.
    args["waitMs"] = json!(0);
    let Some(pending) = direct::approve(ctx, session, &args, "file-change", prompt).await? else {
        return Ok(None);
    };
    let wait = remaining_ms(deadline, None);
    if wait == 0 {
        return Ok(Some(pending));
    }
    args["requestId"] = pending["requestId"].clone();
    args["waitMs"] = json!(wait);
    let decision = direct::approve(ctx, session, &args, "file-change", prompt);
    timeout_at(deadline, decision)
        .await
        .unwrap_or(Ok(Some(pending)))
}

pub(super) fn approval_prompt(ops: &[ParsedOp]) -> Result<String, McpError> {
    let mut text = format!("Apply {} workspace edit(s):", ops.len());
    for op in ops {
        let line = match &op.kind {
            OpKind::Write(_) => format!("\n- write {}", op.path.trim()),
            OpKind::Patch(_) => format!("\n- patch {}", op.path.trim()),
            OpKind::Move(to) => format!("\n- move {} -> {}", op.path.trim(), to.trim()),
            OpKind::Delete => format!("\n- delete {}", op.path.trim()),
        };
        if text.len() + line.len() > MAX_PROMPT_BYTES {
            return Err(error(
                "Approval summary exceeds 4 KiB limit; split operations into smaller batches",
            ));
        }
        text.push_str(&line);
    }
    Ok(text)
}

pub(super) fn validate_verify(root: &Path, spec: &VerifySpec) -> Result<(), McpError> {
    let c = &spec.command;
    if c.trim().is_empty() || c.len() > 8192 || c.contains('\0') {
        return Err(error("Invalid verify command"));
    }
    let argv = spec.args.as_ref().map(|a| json!(a));
    tools_direct_exec::invocation(c, argv.as_ref())?;
    if let Some(cwd) = &spec.cwd
        && cwd != "."
        && cwd != "./"
    {
        let path = tools_workspace::workspace_access::edit_path(root, cwd)?;
        if path.exists() && !path.is_dir() {
            return Err(error("Expected a workspace directory"));
        }
    }
    Ok(())
}

pub(super) fn hash_file(path: &Path) -> Result<(u64, [u8; 32]), McpError> {
    let meta = fs::symlink_metadata(path).map_err(error)?;
    if is_reparse_or_symlink(&meta) {
        return Err(symlink_err());
    }
    if !meta.is_file() {
        return Err(direct::denied());
    }
    let mut file = edit_transaction::open_source(path)?;
    let (mut hasher, mut total, mut buf) = (Sha256::new(), 0u64, [0u8; 8192]);
    loop {
        let n = file.read(&mut buf).map_err(error)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    Ok((total, hasher.finalize().into()))
}

pub(super) fn prior_content_hash(plan: &[PlannedStep]) -> String {
    let mut hash = Sha256::new();
    for (step, _, _, move_src) in plan {
        match step {
            DiskOp::Write { prev, .. } => {
                hash.update(b"W");
                let prev = prev.as_deref();
                hash.update(prev.map_or(u64::MAX, |b| b.len() as u64).to_le_bytes());
                if let Some(bytes) = prev {
                    hash.update(bytes);
                }
            }
            DiskOp::Delete { prev, .. } => {
                hash.update(b"D");
                hash.update((prev.len() as u64).to_le_bytes());
                hash.update(prev);
            }
            DiskOp::Move { .. } => {
                hash.update(b"M");
                if let Some((len, digest)) = move_src {
                    hash.update(len.to_le_bytes());
                    hash.update(digest);
                }
            }
        }
    }
    format!("{:x}", hash.finalize())
}
