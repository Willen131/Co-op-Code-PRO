use super::*;
use crate::host_port::WindowActionSink;
use crate::ipc_router::DesktopHostPort;
use crate::web_message::encode_event_message;
use coop_contracts::generated::ipc_channels::{
    DESKTOP_APP_ACTIVATION_READY_CHANNEL, SYNC_HTML_FULLSCREEN_CHANNEL, WEB_LINK_READY_CHANNEL,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Default)]
struct WakeCounter(AtomicUsize);

impl WindowActionSink for WakeCounter {
    fn reveal_window(&self) {}
    fn close_to_tray(&self) {}
    fn set_fullscreen(&self, _: bool) {}
    fn set_theme(&self, _: bool) {}
    fn notify_outbound(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn host() -> (
    LiveDesktopHostPort,
    mpsc::Receiver<HostOutboundEvent>,
    Arc<WakeCounter>,
) {
    let host = LiveDesktopHostPort::default();
    let (tx, rx) = mpsc::channel(1);
    let wakes = Arc::new(WakeCounter::default());
    *host.outbound_tx.lock() = Some(tx);
    *host.window_actions.write() = wakes.clone();
    (host, rx, wakes)
}

fn check_event(event: HostOutboundEvent, hidden: bool) -> TestResult {
    let wire = encode_event_message(&event.channel, &event.payload);
    let frame: Value = serde_json::from_str(&wire)?;
    assert_eq!(frame["kind"], "event");
    assert_eq!(frame["channel"], WINDOW_HIDDEN_STATE_CHANNEL);
    assert_eq!(frame["args"], serde_json::json!([hidden]));
    Ok(())
}

#[test]
fn restore_wakes_the_host_once_after_the_full_queue_drains() -> TestResult {
    let (host, mut rx, wakes) = host();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?;
    #[cfg(windows)]
    host.set_cef_preview(rt.handle(), None);
    #[cfg(not(windows))]
    host.visibility.runtime.get_or_init(|| rt.handle().clone());

    // The STA receives visibility changes outside an entered runtime.
    host.invoke_host(SYNC_HTML_FULLSCREEN_CHANNEL, &Value::Bool(false))?;
    host.set_window_visible(false);
    check_event(rx.try_recv()?, true)?;
    host.emit_event("busy", &Value::Null)?;
    host.set_window_visible(true);
    assert_eq!(wakes.0.load(Ordering::Relaxed), 2);
    assert_eq!(rx.try_recv()?.channel, "busy");
    let restored =
        rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), rx.recv()).await })?;
    check_event(restored.ok_or("missing restore")?, false)?;
    host.set_window_visible(true);
    host.invoke_host(WEB_LINK_READY_CHANNEL, &Value::Bool(true))?;
    assert_eq!(wakes.0.load(Ordering::Relaxed), 3);
    assert!(rx.is_empty());
    Ok(())
}

#[tokio::test]
async fn full_queue_coalesces_changes_before_capacity_returns() -> TestResult {
    let (host, mut rx, wakes) = host();
    host.invoke_host(WEB_LINK_READY_CHANNEL, &Value::Bool(true))?;
    host.emit_event("busy", &Value::Null)?;
    host.set_window_visible(false);
    host.set_window_visible(true);
    assert_eq!(rx.try_recv()?.channel, "busy");
    let event = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await?;
    check_event(event.ok_or("missing latest visibility")?, false)?;
    assert_eq!(wakes.0.load(Ordering::Relaxed), 2);
    assert!(rx.is_empty());
    Ok(())
}

#[test]
fn new_renderer_receives_latest_visibility_once_when_ready() -> TestResult {
    let (host, mut rx, wakes) = host();
    host.set_window_visible(false);
    assert!(rx.is_empty());
    host.invoke_host(SYNC_HTML_FULLSCREEN_CHANNEL, &Value::Bool(false))?;
    check_event(rx.try_recv()?, true)?;
    host.reset_renderer_subscriptions();
    host.set_window_visible(true);
    host.set_window_visible(false);
    host.invoke_host(WEB_LINK_READY_CHANNEL, &Value::Bool(false))?;
    assert!(rx.is_empty());
    host.invoke_host(DESKTOP_APP_ACTIVATION_READY_CHANNEL, &Value::Bool(true))?;
    check_event(rx.try_recv()?, true)?;
    host.invoke_host(WEB_LINK_READY_CHANNEL, &Value::Bool(true))?;
    host.invoke_host(SYNC_HTML_FULLSCREEN_CHANNEL, &Value::Bool(false))?;
    assert!(rx.is_empty());
    assert_eq!(wakes.0.load(Ordering::Relaxed), 2);
    Ok(())
}
