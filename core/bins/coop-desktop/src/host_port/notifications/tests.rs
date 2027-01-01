use super::*;
use crate::ipc_router::{DesktopIpcRouter, IpcSenderContext};
use coop_contracts::generated::ipc_channels::{
    DESKTOP_APP_ACTIVATION_READY_CHANNEL, SHOW_THREAD_NOTIFICATION_CHANNEL, WEB_LINK_READY_CHANNEL,
};
use std::sync::atomic::{AtomicUsize, Ordering};

fn notification() -> Value {
    json!({
        "environmentId": "ssh:dev",
        "threadId": "th_1-2.3",
        "deliveryId": "msg-1",
        "title": "Finished",
        "body": "A & B",
        "source": "Dev",
        "openLabel": "Open",
    })
}

#[test]
fn unavailable_native_identity_requests_fallback_without_touching_windows() -> Result<(), IpcError>
{
    let host = LiveDesktopHostPort::default().with_native_notifications(false);
    let router = DesktopIpcRouter::new(Arc::new(host));
    let sender = IpcSenderContext::main_frame("coop-code://app");
    let show = SHOW_THREAD_NOTIFICATION_CHANNEL;
    let dismiss = DISMISS_THREAD_NOTIFICATION_CHANNEL;
    let input = notification();
    assert_eq!(router.dispatch_invoke(&sender, show, &input)?, false);
    for _ in 0..2 {
        assert_eq!(
            router.dispatch_invoke(&sender, dismiss, &input)?,
            Value::Null
        );
    }
    for key in ["title", "openLabel", "source", "body", "deliveryId"] {
        let mut invalid = notification();
        invalid[key] = Value::Null;
        assert!(matches!(
            router.dispatch_invoke(&sender, show, &invalid),
            Err(IpcError::InvalidPayload { .. })
        ));
    }
    let mut secondary = sender.clone();
    secondary.window_label = "guest".into();
    for channel in [show, dismiss] {
        for untrusted in [
            secondary.clone(),
            IpcSenderContext::subframe("coop-code://app"),
            IpcSenderContext::main_frame("https://foreign.invalid"),
        ] {
            assert!(matches!(
                router.dispatch_invoke(&untrusted, channel, &input),
                Err(IpcError::UntrustedSender { .. })
            ));
        }
        for key in ["threadId", "environmentId"] {
            for bad in ["", "..", "a/b", "a?b", "#", "a\n", "%2f", &"x".repeat(257)] {
                let mut invalid = notification();
                invalid[key] = json!(bad);
                assert!(matches!(
                    router.dispatch_invoke(&sender, channel, &invalid),
                    Err(IpcError::InvalidPayload { .. })
                ));
            }
        }
    }
    for push in [
        THREAD_NOTIFICATION_ACTIVATED_CHANNEL,
        THREAD_NOTIFICATION_FAILED_CHANNEL,
    ] {
        assert!(matches!(
            router.dispatch_invoke(&sender, push, &input),
            Err(IpcError::TransportMismatch { .. })
        ));
    }
    Ok(())
}

#[test]
fn tags_are_stable_and_scope_both_identifiers_and_profile() -> Result<(), &'static str> {
    let target = Target::parse(&notification()).ok_or("target rejected")?;
    let home = Path::new("profile");
    let tag = target.tag(home);
    assert_eq!(tag.len(), 16);
    assert!(tag.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(tag, target.tag(home));
    assert_ne!(tag, target.tag(Path::new("other-profile")));
    for key in ["threadId", "environmentId"] {
        let mut other = notification();
        other[key] = json!("other");
        assert_ne!(
            tag,
            Target::parse(&other)
                .ok_or("other target rejected")?
                .tag(home)
        );
    }
    Ok(())
}

#[derive(Default)]
struct Window(AtomicUsize);

impl WindowActionSink for Window {
    fn reveal_window(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    fn close_to_tray(&self) {}
    fn set_fullscreen(&self, _: bool) {}
    fn set_theme(&self, _: bool) {}
    fn notify_outbound(&self) {}
}

#[test]
fn asynchronous_failure_requests_web_fallback_without_stealing_focus()
-> Result<(), Box<dyn std::error::Error>> {
    let host = LiveDesktopHostPort::default().with_native_notifications(true);
    let window = Arc::new(Window::default());
    *host.window_actions.write() = window.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    *host.outbound_tx.lock() = Some(tx);
    let target = Target::parse(&notification()).ok_or("target rejected")?;
    let failed = host
        .failure_callback(&target, "msg-1".into())
        .ok_or("missing callback")?;
    failed();
    let event = rx.try_recv()?;
    assert_eq!(event.channel, THREAD_NOTIFICATION_FAILED_CHANNEL);
    assert_eq!(
        event.payload,
        json!({"environmentId":"ssh:dev", "threadId":"th_1-2.3", "deliveryId":"msg-1"})
    );
    assert_eq!(window.0.load(Ordering::Relaxed), 0);
    drop(host);
    failed();
    assert!(rx.is_closed());
    assert!(rx.is_empty());
    Ok(())
}

#[test]
fn activation_survives_renderer_recreation_and_only_sends_route_fields()
-> Result<(), Box<dyn std::error::Error>> {
    let window = Arc::new(Window::default());
    let host = Arc::new(LiveDesktopHostPort::default().with_native_notifications(true));
    let callback = |payload: Value| -> Result<_, &'static str> {
        let target = Target::parse(&payload).ok_or("target rejected")?;
        let active = host
            .notifications
            .as_ref()
            .ok_or("missing notification state")?;
        Ok(active.callback(target, window.clone()))
    };
    let first = callback(json!({"environmentId":"local", "threadId":"other"}))?;
    let latest = callback(notification())?;
    let router = DesktopIpcRouter::new(host.clone());
    let sender = IpcSenderContext::main_frame("coop-code://app");
    let ready =
        || router.dispatch_invoke(&sender, DESKTOP_APP_ACTIVATION_READY_CHANNEL, &json!(true));
    ready()?;
    host.reset_renderer_subscriptions();
    first();
    latest();
    assert_eq!(window.0.load(Ordering::Relaxed), 2);
    assert!(host.take_thread_activation().is_none());
    ready()?;
    let event = host
        .take_thread_activation()
        .ok_or("activation lost during restore")?;
    assert_eq!(event.channel, THREAD_NOTIFICATION_ACTIVATED_CHANNEL);
    assert_eq!(
        event.payload,
        json!({"environmentId":"ssh:dev", "threadId":"th_1-2.3"})
    );
    assert!(host.take_thread_activation().is_none());
    host.reset_renderer_subscriptions();
    first();
    router.dispatch_invoke(&sender, WEB_LINK_READY_CHANNEL, &json!(true))?;
    let remote_only = host
        .take_thread_activation()
        .ok_or("remote-only activation lost")?;
    assert_eq!(remote_only.payload["threadId"], "other");
    drop(router);
    drop(host);
    latest();
    assert_eq!(window.0.load(Ordering::Relaxed), 3);
    Ok(())
}
