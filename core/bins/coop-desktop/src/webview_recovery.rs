//! Recover on the STA after returning from ProcessFailed. A browser failure
//! supersedes renderer failures from the same generation.
use super::*;

pub(super) static WEBVIEW_RECOVERY: AtomicU8 = AtomicU8::new(0);

#[derive(Default)]
pub(super) struct PendingEvents {
    topology: bool,
    pub(super) power: bool,
    suspended: bool,
}

impl PendingEvents {
    #[cfg(not(windows))]
    pub(super) fn flush(&mut self, hooks: &NativePlatformWebViewHooks) {
        self.deliver(
            || true,
            |message| {
                hooks.post_web_message(message);
                true
            },
        );
    }

    #[cfg(windows)]
    pub(super) fn flush(&mut self, hooks: &NativePlatformWebViewHooks) {
        let Some(view) = &hooks.webview else { return };
        self.suspended |= view.take_suspend_resume();
        self.deliver(
            || {
                view.document_ready()
                    && win32_window::is_foreground_visible(hooks.active_hwnd_usize())
            },
            |message| view.post_message(message).is_ok(),
        );
    }

    fn deliver(&mut self, ready: impl Fn() -> bool, mut post: impl FnMut(&str) -> bool) {
        // Invalidate credentials before waking reconnect logic. Re-check after
        // each COM call, which can dispatch a hide or navigation on this STA.
        if self.topology {
            let channel = LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANGED_CHANNEL;
            if !ready() || !post(&encode_event_message(channel, &serde_json::Value::Null)) {
                return;
            }
            self.topology = false;
        }
        if (self.power || self.suspended) && ready() {
            let reason = if self.power { "power" } else { "suspend" };
            if post(&encode_event_message(NATIVE_RESUME_CHANNEL, &reason.into())) {
                self.power = false;
                self.suspended = false;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Recovery {
    Controller = 1,
    Browser = 2,
}

#[cfg(windows)]
impl Recovery {
    pub(super) fn for_kind(kind: i32) -> Option<Self> {
        // COREWEBVIEW2_PROCESS_FAILED_KIND. Subframes, utility processes, GPU
        // and unknown future process types cannot invalidate the main bridge.
        match kind {
            0 => Some(Self::Browser),
            1 | 2 => Some(Self::Controller),
            _ => None,
        }
    }
}

#[cfg(windows)]
pub(super) fn request(kind: i32) {
    if let Some(action) = Recovery::for_kind(kind) {
        WEBVIEW_RECOVERY.fetch_max(action as u8, Ordering::Release);
        signal_ui_wake();
    } else {
        tracing::warn!(
            kind,
            "WebView2 auxiliary process exited, keeping the main document"
        );
    }
}

pub(super) fn take_pending() -> Option<Recovery> {
    match WEBVIEW_RECOVERY.swap(0, Ordering::AcqRel) {
        0 => None,
        1 => Some(Recovery::Controller),
        _ => Some(Recovery::Browser),
    }
}

pub(super) fn refresh(
    tray: &mut TrayWindowController<NativePlatformWebViewHooks>,
    port: &LiveDesktopHostPort,
    action: Recovery,
) -> Result<(), TrayWindowError> {
    let boot = tray.boot_snapshot_mut();
    let script = boot.render_init_script()?;
    let url = format!(
        "{}/{}",
        boot.platform_origin.trim_end_matches('/'),
        boot.last_route_hash
    );
    port.reset_renderer_subscriptions();
    port.bind_hwnd(None);
    let result = tray.hooks_mut().refresh_document(&url, &script, action);
    port.bind_hwnd(tray.hooks().active_hwnd_usize());
    result
}

impl PendingEvents {
    pub(super) fn backend_restarted(
        &mut self,
        tray: &mut TrayWindowController<NativePlatformWebViewHooks>,
        port: &LiveDesktopHostPort,
        state: &DesktopRuntimeState,
        gateway: bool,
    ) -> Result<(), TrayWindowError> {
        let boot = tray.boot_snapshot_mut();
        let endpoints = state.bootstraps_json();
        let changed = boot.local_environment_bootstraps != endpoints;
        boot.local_environment_bootstraps = endpoints;
        if gateway {
            tray.set_entry_base_url(Some(state.entry_origin.clone()));
        }
        // A tray restore already installs the latest snapshot. Never create a visible
        // window for a background restart.
        if (gateway || changed) && tray.hooks().active_hwnd_usize().is_some() {
            refresh(tray, port, Recovery::Controller)?;
        }
        // The bearer rotates even when the URL and bootstrap are unchanged.
        self.topology = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_only_restart_notifies_existing_bridge_before_resume()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let hooks = NativePlatformWebViewHooks::create_initial(false, None, None)?;
        let mut tray = TrayWindowController::new(
            HostPlatform::current(),
            1,
            1,
            InRamAssetStore::with_minimal_shell(),
            hooks,
        );
        let mut state = DesktopRuntimeState::from_started(
            1,
            "127.0.0.1",
            41234,
            "env".into(),
            "bootstrap".into(),
            "first-bearer".into(),
            "http://127.0.0.1:41234".into(),
        );
        let boot = tray.boot_snapshot_mut();
        boot.local_environment_bootstraps = state.bootstraps_json();
        let script = boot.render_init_script()?;
        let mut events = PendingEvents::default();
        let port = LiveDesktopHostPort::default();
        for bearer in ["second-bearer", "third-bearer"] {
            state.bearer_token = bearer.into();
            events.backend_restarted(&mut tray, &port, &state, false)?;
            assert_eq!(tray.boot_snapshot_mut().render_init_script()?, script);
            assert!(events.topology);
        }
        events.suspended = true;
        let mut messages = Vec::new();
        events.deliver(
            || true,
            |json| {
                messages.push(json.to_owned());
                true
            },
        );
        assert_eq!(messages.len(), 2);
        assert!(!messages.concat().contains("bearer"));
        let mut child = Command::new("node")
            .args(["--input-type=module", "-"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut input = child.stdin.take().ok_or("missing Node stdin")?;
        input.write_all(br#"
import assert from "node:assert/strict";
let receive;
const document={readyState:"loading",fullscreenElement:null,addEventListener(){}};
const window={addEventListener(){},chrome:{webview:{
  postMessage(message){
    if(message.kind==="invoke")queueMicrotask(()=>receive({data:{kind:"reply",id:message.id,ok:true,result:[]}}));
  },
  addEventListener(_,handler){receive=handler;}
}}};
"#)?;
        input.write_all(script.as_bytes())?;
        writeln!(
            input,
            "\nconst [changed,resume]=[{},{}];",
            messages[0], messages[1]
        )?;
        input.write_all(
            br#"
const bridge=window.desktopBridge, seen=[];
const unsub=bridge.onNativeResume(reason=>seen.push(reason));
bridge.onLocalEnvironmentBootstrapsChanged(()=>seen.push("changed"));
receive({data:changed});
receive({data:resume});
receive({data:{...resume,args:["other"]}});
receive({data:{...resume,args:["power"]}});
unsub();
receive({data:resume});
assert.deepEqual(seen,["changed","suspend","power"]);
await bridge.readLocalEnvironmentBootstraps();
assert.deepEqual(bridge.getLocalEnvironmentBootstraps(),[]);
"#,
        )?;
        drop(input);
        let result = child.wait_with_output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(())
    }

    #[test]
    fn hidden_or_navigating_document_keeps_latest_restart_and_resume()
    -> Result<(), serde_json::Error> {
        let mut events = PendingEvents {
            topology: true,
            power: true,
            suspended: true,
        };
        let messages = std::cell::RefCell::new(Vec::new());
        let post = |message: &str| {
            messages.borrow_mut().push(message.to_owned());
            true
        };
        events.deliver(|| false, post);
        assert!(messages.borrow().is_empty());
        events.deliver(|| true, |_| false);
        assert!(events.topology && events.power);
        events.deliver(|| messages.borrow().is_empty(), post);
        assert!(!events.topology && events.power);
        events.deliver(|| true, post);
        events.deliver(|| true, post);
        assert_eq!(messages.borrow().len(), 2);
        let parse =
            |index: usize| serde_json::from_str::<serde_json::Value>(&messages.borrow()[index]);
        assert_eq!(
            parse(0)?["channel"],
            LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANGED_CHANNEL
        );
        assert_eq!(parse(1)?["channel"], NATIVE_RESUME_CHANNEL);
        assert_eq!(parse(1)?["args"][0], "power");
        events.suspended = true;
        events.deliver(|| true, post);
        assert_eq!(parse(2)?["args"][0], "suspend");
        Ok(())
    }

    #[test]
    fn fallback_port_replaces_bootstrap_and_route_without_leaving_tray()
    -> Result<(), TrayWindowError> {
        let hooks = NativePlatformWebViewHooks::create_initial(false, None, None)?;
        let mut tray = TrayWindowController::new(
            HostPlatform::current(),
            1,
            1,
            InRamAssetStore::with_minimal_shell(),
            hooks,
        );
        let port = LiveDesktopHostPort::default();
        tray.suspend_to_tray("#/threads/test".into(), Vec::new())?;
        for bound in [41234, 41235] {
            let state = DesktopRuntimeState::from_started(
                1,
                "127.0.0.1",
                bound,
                "env".into(),
                "test-token".into(),
                "bearer".into(),
                format!("http://127.0.0.1:{bound}"),
            );
            let mut events = PendingEvents::default();
            events.backend_restarted(&mut tray, &port, &state, true)?;
            assert!(events.topology);
            assert_eq!(tray.boot_snapshot_mut().platform_origin, state.entry_origin);
        }
        assert!(tray.hooks().active_hwnd_usize().is_none());
        let script = tray.boot_snapshot_mut().render_init_script()?;
        assert!(script.contains("ws://127.0.0.1:41235"));
        assert!(!script.contains("127.0.0.1:41234"));
        assert_eq!(tray.current_route_hash(), "#/threads/test");
        Ok(())
    }
}
