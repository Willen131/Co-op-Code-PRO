//! External listener shutdown and readiness checks.
use super::*;
impl Runtime {
    pub(super) fn running(&self) -> bool {
        self.listener
            .as_ref()
            .is_some_and(|l| !l.task.is_finished())
    }

    pub(super) async fn stop(&mut self) {
        self.checks.listener = "disabled";
        self.checks.https = "disabled";
        if let Some(Listener { stop, mut task }) = self.listener.take() {
            let _ = stop.send(());
            if tokio::time::timeout(std::time::Duration::from_secs(2), &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
    }

    pub(super) async fn probe_listener(&mut self, port: u16) {
        if self.running() {
            self.checks.listener = if listener_ready(port).await {
                "ready"
            } else {
                "failed"
            };
        } else if self.listener.is_some() {
            self.checks.listener = "failed";
        }
    }
}
