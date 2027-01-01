//! Server control channel and process shutdown.
use super::*;

pub(super) fn spawn_heartbeat_task(
    port: u16,
    state: Arc<GatewayState>,
    mut active: watch::Receiver<usize>,
    mut stop_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let emit_idle_fast = std::env::var("COOP_HEARTBEAT_IDLE")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    tokio::spawn(async move {
        let mut seq = 0u64;
        loop {
            tokio::select! {
                biased;
                _ = stop_rx.changed() => return,
                enabled = next_heartbeat(&mut active, emit_idle_fast) => {
                    if !enabled {
                        return;
                    }
                    seq = seq.saturating_add(1);
                    emit_control_frame(&ControlFrame::Heartbeat {
                        pid: std::process::id(),
                        port,
                        seq,
                        active_sessions: state.ws_rpc.active_connections(),
                        ts_unix_secs: unix_now_secs_u64(),
                    });
                }
            }
        }
    })
}

async fn next_heartbeat(active: &mut watch::Receiver<usize>, force: bool) -> bool {
    let interval = Duration::from_secs(HEARTBEAT_INTERVAL_SECS);
    if force {
        tokio::time::sleep(interval).await;
        return true;
    }
    loop {
        if active.wait_for(|n| *n > 0).await.is_err() {
            return false;
        }
        tokio::select! {
            biased;
            idle = active.wait_for(|n| *n == 0) => {
                if idle.is_err() {
                    return false;
                }
            }
            () = tokio::time::sleep(interval) => return true,
        }
    }
}

pub(super) async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        if let Err(error) = tokio::signal::ctrl_c().await {
            // DETACHED_PROCESS can run without a console.
            tracing::debug!(%error, "console shutdown signal unavailable");
            std::future::pending::<()>().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn heartbeat_only_runs_while_active_or_forced() {
    let (tx, mut rx) = watch::channel(0);
    let interval = Duration::from_secs(HEARTBEAT_INTERVAL_SECS);
    let mut next = Box::pin(next_heartbeat(&mut rx, false));
    assert!(tokio::select! {
        biased;
        _ = &mut next => false,
        () = tokio::time::sleep(Duration::from_secs(3600)) => true,
    });
    tx.send_replace(1);
    assert!(tokio::select! {
        biased;
        _ = &mut next => false,
        () = tokio::time::sleep(interval / 2) => true,
    });
    tx.send_replace(0);
    assert!(tokio::select! {
        biased;
        _ = &mut next => false,
        () = tokio::time::sleep(Duration::from_secs(3600)) => true,
    });
    tx.send_replace(1);
    assert!(next.await);
    tx.send_replace(0);
    assert!(next_heartbeat(&mut rx, true).await);
}
