//! Relay changes independently of output viewers and foreground process sampling.
use super::*;
use tokio::runtime::Handle;
use tokio::task::JoinSet;

// Coalesce brief working -> done -> working bursts. Requests for attention
// and cancellations bypass the quiet window. No timer survives an idle relay.
async fn next_activity(activity: &mut watch::Receiver<ActivityStatus>) -> bool {
    use tokio::time::{Duration, Instant, sleep_until};
    if activity.changed().await.is_err() {
        return true;
    }
    while matches!(
        activity.borrow_and_update().state,
        Some(TerminalActivity::Completed | TerminalActivity::Failed)
    ) {
        tokio::select! {
            biased;
            result = activity.changed() => if result.is_err() { return true; },
            () = sleep_until(Instant::now() + Duration::from_millis(80)) => break,
        }
    }
    false
}

pub(super) struct Relays {
    runtime: Handle,
    tasks: Mutex<JoinSet<()>>,
}

impl Relays {
    fn start(&self, handler: &TerminalRpcHandler, meta: &TerminalMeta) {
        let key = (meta.thread_id.clone(), meta.terminal_id.clone());
        let mut activity = meta.activity.clone();
        activity.mark_unchanged();
        let entries = Arc::downgrade(&handler.meta);
        let sender = handler.meta_tx.downgrade();
        let pool = handler.pool.clone();
        let mut tasks = self.tasks.lock();
        while tasks.try_join_next().is_some() {}
        tasks.spawn_on(
            async move {
                loop {
                    let closed = next_activity(&mut activity).await;
                    let (Some(entries), Some(sender)) = (entries.upgrade(), sender.upgrade())
                    else {
                        break;
                    };
                    let mut entries = entries.lock();
                    let Some(meta) = entries.get_mut(&key) else {
                        break;
                    };
                    // A close/reopen may reuse both the logical id and the OS pid.
                    if !meta.activity.same_channel(&activity) {
                        break;
                    }
                    let Some(handle) = pool.get(&key.0, &key.1) else {
                        break;
                    };
                    if closed && (meta.exited || handle.is_alive) {
                        break;
                    }
                    meta.exited = !handle.is_alive;
                    let _ = sender.send(json!({
                        "type": "upsert", "terminal": summary_json(meta, &handle),
                    }));
                    if closed {
                        break;
                    }
                }
            },
            &self.runtime,
        );
    }
}

impl TerminalRpcHandler {
    pub(super) fn ensure_activity_relays(&self) {
        // Serialize startup with registration so each PTY has exactly one relay.
        let entries = self.meta.lock();
        self.relays.get_or_init(|| {
            let relays = Relays {
                runtime: Handle::current(),
                tasks: Mutex::new(JoinSet::new()),
            };
            for meta in entries.values() {
                relays.start(self, meta);
            }
            relays
        });
    }

    pub(super) fn register(
        &self,
        handle: &PtyHandle,
        cwd: String,
        worktree_path: Option<String>,
    ) -> Result<TerminalMeta, GatewayError> {
        let thread_id = &handle.key.thread_id;
        let terminal_id = &handle.key.terminal_id;
        let mut entries = self.meta.lock();
        let activity = self
            .pool
            .subscribe_activity(thread_id, terminal_id)
            .map_err(|err| GatewayError::NotFound {
                reason: err.to_string(),
            })?;
        let key = (thread_id.clone(), terminal_id.clone());
        if entries
            .get(&key)
            .is_some_and(|m| !m.activity.same_channel(&activity))
        {
            entries.remove(&key);
        }
        let meta = entries.entry(key).or_insert_with(|| {
            let meta = TerminalMeta {
                thread_id: thread_id.clone(),
                terminal_id: terminal_id.clone(),
                cwd,
                worktree_path,
                label: std::path::Path::new(&handle.shell)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("shell")
                    .chars()
                    .take(128)
                    .collect(),
                child: watch::channel(None).0,
                activity,
                activity_session: crate::auth::random_hex(12),
                exited: !handle.is_alive,
                cleared: watch::channel(String::new()).0,
            };
            if let Some(relays) = self.relays.get() {
                relays.start(self, &meta);
            }
            meta
        });
        let _ = self.meta_tx.send(json!({
            "type": "upsert",
            "terminal": summary_json(meta, handle),
        }));
        self.wake_monitor();
        Ok(meta.clone())
    }
}
