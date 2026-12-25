use crate::{host_port::LiveDesktopHostPort, ipc_router::DesktopHostPort};
use coop_contracts::generated::ipc_channels::*;
use serde_json::json;

#[cfg(windows)]
#[test]
fn snapshot_shortcut_registration_conflict_suppression_retry_and_shutdown()
-> Result<(), Box<dyn std::error::Error>> {
    use super::SnapShot;
    let service = SnapShot::default();
    let competitor = SnapShot::default();
    let key = json!({"key":"F24","altKey":true,"shiftKey":true,"ctrlKey":true,"metaKey":false,"modKey":false});
    let config = json!({"snapShotEnabled":true,"snapShotShortcut":key});
    let available = || -> Result<bool, crate::ipc_router::IpcError> {
        Ok(
            competitor.invoke(None, &config, CHECK_SNAP_SHOT_SHORTCUT_CHANNEL, &key)?["available"]
                == true,
        )
    };
    // Only exercise binding ownership. No input is synthesized and no host consumes captures.
    assert!(available()?);
    service.keys.lock().active = true;
    service.configure(&config);
    assert_eq!(service.state(&config)["shortcutRegistered"], true);
    assert!(!available()?);
    competitor.keys.lock().active = true;
    competitor.configure(&config);
    assert_eq!(competitor.state(&config)["shortcutCanRetry"], true);
    service.invoke(
        None,
        &config,
        SET_SNAP_SHOT_SHORTCUT_SUPPRESSED_CHANNEL,
        &json!(true),
    )?;
    assert!(available()?);
    competitor.invoke(
        None,
        &config,
        SETUP_SNAP_SHOT_CHANNEL,
        &json!("retry-shortcut"),
    )?;
    assert_eq!(competitor.state(&config)["shortcutRegistered"], true);
    competitor.configure(&json!({"snapShotEnabled":false}));
    service.invoke(
        None,
        &config,
        SET_SNAP_SHOT_SHORTCUT_SUPPRESSED_CHANNEL,
        &json!(false),
    )?;
    assert_eq!(service.state(&config)["shortcutRegistered"], true);
    service.configure(&json!({"snapShotEnabled":false}));
    assert!(available()?);
    Ok(())
}

#[cfg(windows)]
#[test]
fn snapshot_offscreen_crop_recovers_the_png_after_restart_and_acknowledges_both_files()
-> Result<(), Box<dyn std::error::Error>> {
    use super::{CaptureRect, SnapShot, Target, windows};
    use base64::Engine;
    use std::{
        ffi::c_void,
        fs,
        num::NonZeroUsize,
        path::{Path, PathBuf},
        ptr::null_mut,
    };
    type Hwnd = *mut c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateWindowExW(
            ex: u32,
            class: *const u16,
            title: *const u16,
            style: u32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            parent: Hwnd,
            menu: Hwnd,
            instance: Hwnd,
            params: Hwnd,
        ) -> Hwnd;
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
    }
    struct Fixture(PathBuf, Hwnd);
    impl Drop for Fixture {
        fn drop(&mut self) {
            // SAFETY: destroy only this fixture's HWND on its creating thread.
            unsafe {
                DestroyWindow(self.1);
            }
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.tmp");
    fs::create_dir_all(&root)?;
    let home = root.join(format!("snap-test-{:032x}", rand::random::<u128>()));
    fs::create_dir(&home)?;
    let class = "STATIC\0".encode_utf16().collect::<Vec<_>>();
    let label = "Isolated snapshot fixture\0"
        .encode_utf16()
        .collect::<Vec<_>>();
    // SAFETY: a non-activating offscreen STATIC control with synthetic content. No desktop DC is opened.
    let window = unsafe {
        CreateWindowExW(
            0x08000080,
            class.as_ptr(),
            label.as_ptr(),
            0x80000201,
            -20000,
            -20000,
            400,
            200,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    let fixture = Fixture(home, window);
    let hwnd = NonZeroUsize::new(fixture.1 as usize).ok_or("missing fixture window")?;
    // SAFETY: PrintWindow requires a shown window, SW_SHOWNOACTIVATE leaves the user's focus alone.
    unsafe {
        ShowWindow(fixture.1, 4);
    }
    let target = Target {
        hwnd,
        pid: std::process::id(),
    };
    assert_eq!(windows::owner(hwnd), Some(target.pid));
    let config = json!({"snapShotEnabled":true,"snapShotIncludeAccessibility":false});
    let service = SnapShot::default();
    let state = service.state(&config);
    assert_eq!(state["mode"], "direct");
    assert_eq!(state["shortcutRegistered"], false);
    service.invoke(
        Some(&fixture.0),
        &config,
        REQUEST_SNAP_SHOT_PERMISSIONS_CHANNEL,
        &json!(false),
    )?;
    let id = "aaaa-0001";
    let selected = CaptureRect {
        x: 60,
        y: 60,
        width: 280,
        height: 80,
    };
    assert!(
        service
            .capture(&fixture.0, id, &json!({}), target, Some(selected))
            .is_err()
    );
    assert!(
        service
            .capture(
                &fixture.0,
                id,
                &config,
                Target { pid: 0, ..target },
                Some(selected)
            )
            .is_err()
    );
    let call = |channel, payload| service.invoke(Some(&fixture.0), &config, channel, payload);
    call(SET_SNAP_SHOT_SHORTCUT_SUPPRESSED_CHANNEL, &json!(true))?;
    assert!(
        service
            .capture(&fixture.0, id, &config, target, Some(selected))
            .is_err()
    );
    call(SET_SNAP_SHOT_SHORTCUT_SUPPRESSED_CHANNEL, &json!(false))?;
    assert!(
        service
            .capture(
                &fixture.0,
                id,
                &config,
                target,
                Some(CaptureRect { x: 300, ..selected })
            )
            .is_err()
    );
    assert_eq!(
        call(LIST_PENDING_SNAP_SHOTS_CHANNEL, &json!(null))?,
        json!([])
    );
    service.capture(&fixture.0, id, &config, target, Some(selected))?;
    let folder = fixture.0.join("userdata/snap-shots");
    let image = folder.join(format!("{id}.png"));
    let meta = folder.join(format!("{id}.json"));
    let png = fs::read(&image)?;
    assert_eq!(png[16..24], [0, 0, 1, 24, 0, 0, 0, 80]);
    let expected: serde_json::Value = serde_json::from_slice(&fs::read(&meta)?)?;
    assert_eq!(
        expected["source"]["windowTitle"],
        "Isolated snapshot fixture"
    );
    assert!(expected["source"].get("accessibleText").is_none());
    assert_eq!(expected["sizeBytes"], png.len());
    drop(service);
    let reopened = SnapShot::default();
    let pending = reopened.invoke(
        Some(&fixture.0),
        &config,
        LIST_PENDING_SNAP_SHOTS_CHANNEL,
        &json!(null),
    )?;
    assert_eq!(pending, json!([expected]));
    let data = reopened.invoke(
        Some(&fixture.0),
        &config,
        READ_SNAP_SHOT_CHANNEL,
        &json!(id),
    )?;
    let raw = data["dataUrl"]
        .as_str()
        .and_then(|v| v.strip_prefix("data:image/png;base64,"))
        .ok_or("missing png")?;
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(raw)?, png);
    if std::env::var("COOP_SNAPSHOT_EVIDENCE").as_deref() == Ok("1") {
        let evidence = root.join(format!("snapshot-proof-{:016x}", rand::random::<u64>()));
        fs::create_dir(&evidence)?;
        fs::copy(&image, evidence.join("aaaa-0001.png"))?;
        fs::copy(&meta, evidence.join("aaaa-0001.json"))?;
        eprintln!(
            "snapshot evidence={} bytes={}",
            evidence.display(),
            png.len()
        );
    }
    for _ in 0..2 {
        reopened.invoke(
            Some(&fixture.0),
            &config,
            ACKNOWLEDGE_SNAP_SHOT_CHANNEL,
            &json!(id),
        )?;
    }
    assert!(!image.exists() && !meta.exists());
    let (host, mut events) = isolated_port(&fixture.0);
    host.invoke_host(SET_CLIENT_SETTINGS_CHANNEL, &config)?;
    host.deliver_snapshot(target);
    let started = events.try_recv()?;
    let ready = events.try_recv()?;
    assert_eq!(started.channel, SNAP_SHOT_EVENT_CHANNEL);
    assert_eq!(started.payload["type"], "started");
    assert_eq!(ready.channel, SNAP_SHOT_EVENT_CHANNEL);
    assert_eq!(ready.payload["type"], "ready");
    assert_eq!(started.payload["id"], ready.payload["id"]);
    let sender = crate::ipc_router::IpcSenderContext::main_frame("coop-code://app");
    let router = crate::ipc_router::DesktopIpcRouter::new(std::sync::Arc::new(host));
    let latest = router.dispatch_invoke(&sender, LIST_PENDING_SNAP_SHOTS_CHANNEL, &json!(null))?;
    assert_eq!(latest[0]["id"], ready.payload["id"]);
    let read = router.dispatch_invoke(&sender, READ_SNAP_SHOT_CHANNEL, &ready.payload["id"])?;
    assert_eq!(read["source"]["windowTitle"], "Isolated snapshot fixture");
    router.dispatch_invoke(&sender, ACKNOWLEDGE_SNAP_SHOT_CHANNEL, &ready.payload["id"])?;
    assert_eq!(
        router.dispatch_invoke(&sender, LIST_PENDING_SNAP_SHOTS_CHANNEL, &json!(null))?,
        json!([])
    );
    Ok(())
}

#[cfg(windows)]
fn isolated_port(
    home: &std::path::Path,
) -> (
    LiveDesktopHostPort,
    tokio::sync::mpsc::Receiver<crate::host_port::HostOutboundEvent>,
) {
    use crate::host_port::{HostPortContext, WindowActionSink};
    use crate::keyring_store::{DesktopKeyringStore, InMemoryKeyringBackend, OsCredentialPlatform};
    use std::sync::Arc;
    struct Hidden;
    impl WindowActionSink for Hidden {
        fn reveal_window(&self) {}
        fn close_to_tray(&self) {}
        fn set_fullscreen(&self, _: bool) {}
        fn set_theme(&self, _: bool) {}
        fn notify_outbound(&self) {}
    }
    let (outbound_tx, rx) = tokio::sync::mpsc::channel(64);
    let host = LiveDesktopHostPort::default().with_context(HostPortContext {
        home_dir: home.to_owned(),
        active_hwnd: Default::default(),
        runtime_state: Default::default(),
        keyring: DesktopKeyringStore::with_backend(
            None,
            OsCredentialPlatform::WindowsCredentialManager,
            Arc::new(InMemoryKeyringBackend::default()),
        ),
        outbound_tx,
        window_actions: Arc::new(Hidden),
    });
    (host, rx)
}

#[test]
fn snapshot_invalid_shortcuts_and_missing_ids_fail_closed() -> Result<(), Box<dyn std::error::Error>>
{
    let host = LiveDesktopHostPort::default();
    use crate::ipc_router::{DesktopIpcRouter, IpcError, IpcSenderContext};
    let invalid = host.invoke_desktop_os(CHECK_SNAP_SHOT_SHORTCUT_CHANNEL, &json!({"key":"k"}))?;
    assert_eq!(invalid["available"], false);
    assert!(
        host.invoke_desktop_os(READ_SNAP_SHOT_CHANNEL, &json!("../abc"))
            .is_err()
    );
    assert!(
        host.invoke_desktop_os(ACKNOWLEDGE_SNAP_SHOT_CHANNEL, &json!("C:/other"))
            .is_err()
    );
    let router = DesktopIpcRouter::new(std::sync::Arc::new(host));
    let mut other = IpcSenderContext::main_frame("coop-code://app");
    other.window_label = "thread-popout".into();
    assert!(
        router
            .dispatch_invoke(&other, GET_SNAP_SHOT_STATE_CHANNEL, &json!(null))
            .is_ok()
    );
    for key in [
        CHECK_SNAP_SHOT_SHORTCUT_CHANNEL,
        READ_SNAP_SHOT_CHANNEL,
        LIST_PENDING_SNAP_SHOTS_CHANNEL,
        ACKNOWLEDGE_SNAP_SHOT_CHANNEL,
    ] {
        assert!(matches!(
            router.dispatch_invoke(&other, key, &json!("abc")),
            Err(IpcError::UntrustedSender { .. })
        ));
    }
    Ok(())
}
