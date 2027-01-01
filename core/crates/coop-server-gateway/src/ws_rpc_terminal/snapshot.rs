use super::*;

pub(super) fn snapshot_event(
    meta: &TerminalMeta,
    handle: &PtyHandle,
    history: &[u8],
    seq: u64,
) -> Value {
    json!({
        "type": "snapshot",
        "snapshot": snapshot_json(meta, handle, String::from_utf8_lossy(history).into_owned(), seq)
    })
}

pub(super) fn snapshot_json(
    meta: &TerminalMeta,
    handle: &PtyHandle,
    history: String,
    seq: u64,
) -> Value {
    let cleared = meta.cleared.borrow();
    let history = history.strip_prefix(cleared.as_str()).unwrap_or_else(|| {
        // When the bounded PTY ring rolls over, locate the previous tail.
        let mut offset = cleared.len().saturating_sub(128);
        while !cleared.is_char_boundary(offset) {
            offset += 1;
        }
        history
            .split_once(&cleared[offset..])
            .map_or(history.as_str(), |(_, rest)| rest)
    });
    let status = if handle.is_alive { "running" } else { "exited" };
    let mut snapshot = json!({
        "threadId": meta.thread_id,
        "terminalId": meta.terminal_id,
        "cwd": meta.cwd,
        "worktreePath": meta.worktree_path,
        "status": status,
        "pid": handle.pid,
        "history": history,
        "exitCode": handle.exit_code,
        "exitSignal": null,
        "label": meta.label,
        "updatedAt": format_unix_secs_rfc3339(unix_now_secs()),
        "sequence": seq,
        "cols": handle.cols,
        "rows": handle.rows,
    });
    append_activity(&mut snapshot, meta);
    snapshot
}

fn append_activity(value: &mut Value, meta: &TerminalMeta) {
    let status = *meta.activity.borrow();
    if let Some(activity) = status.state {
        value["activity"] = json!(activity);
        value["activityRevision"] = json!(format!("{}:{}", meta.activity_session, status.revision));
    }
}

pub(super) fn summary_json(meta: &TerminalMeta, handle: &PtyHandle) -> Value {
    let child = meta.child.borrow();
    let active = child.as_ref().filter(|_| handle.is_alive);
    let status = if handle.is_alive { "running" } else { "exited" };
    let mut summary = json!({
        "threadId": meta.thread_id,
        "terminalId": meta.terminal_id,
        "cwd": meta.cwd,
        "worktreePath": meta.worktree_path,
        "status": status,
        "pid": handle.pid,
        "exitCode": handle.exit_code,
        "exitSignal": null,
        "hasRunningSubprocess": active.is_some(),
        "label": active.unwrap_or(&meta.label),
        "updatedAt": format_unix_secs_rfc3339(unix_now_secs()),
    });
    append_activity(&mut summary, meta);
    summary
}

type Sessions = Mutex<HashMap<(String, String), TerminalMeta>>;
static POOLS: Mutex<Vec<std::sync::Weak<Sessions>>> = Mutex::new(Vec::new());

pub(super) fn track(meta: &Arc<Sessions>) {
    let mut pools = POOLS.lock();
    pools.retain(|weak| weak.strong_count() > 0);
    pools.push(Arc::downgrade(meta));
}

pub(crate) fn terminal_in_use(thread: &str, path: &std::path::Path) -> bool {
    POOLS
        .lock()
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .any(|sessions| {
            sessions.lock().values().any(|meta| {
                !meta.exited
                    && (meta.thread_id == thread
                        || std::iter::once(&meta.cwd)
                            .chain(meta.worktree_path.iter())
                            .any(|cwd| {
                                crate::workspace_roots::path_within(std::path::Path::new(cwd), path)
                            }))
            })
        })
}

impl TerminalRpcHandler {
    pub(super) fn clear(&self, payload: &Value) -> Result<(), GatewayError> {
        let ids = Self::parse_ids(payload)?;
        let _guard = self.lifecycle.lock();
        let history =
            self.pool
                .history_snapshot(&ids.0, &ids.1)
                .map_err(|err| GatewayError::NotFound {
                    reason: err.to_string(),
                })?;
        let entries = self.meta.lock();
        let meta = entries.get(&ids).ok_or_else(|| GatewayError::NotFound {
            reason: "Unknown terminal".into(),
        })?;
        meta.cleared
            .send_replace(String::from_utf8_lossy(&history).into_owned());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage3_terminal_shell_and_missing_pid() {
        let handler = TerminalRpcHandler::new(PtySessionPool::new(1), String::new());
        let payload = json!({"threadId":"t","expectedPid":12,"shell":"pwsh","data":"echo"});
        let (config, _, _) = handler.build_config(&payload);
        assert_eq!(config.requested_shell.as_deref(),Some("pwsh"));
        assert!(matches!(handler.handle("terminal.write",&payload),
            Err(GatewayError::BadRequest{reason}) if reason.contains("process changed")));
        assert!(matches!(handler.handle("terminal.clear",&payload),
            Err(GatewayError::NotFound{..})));
    }
}
