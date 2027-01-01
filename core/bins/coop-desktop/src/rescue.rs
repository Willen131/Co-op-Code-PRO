//! Only mounted after the failed primary, server and runtime have torn down.
//! No application bridge, boot credentials, external browser or normal IPC router.
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use coop_desktop::native_host::{NativePlatformWebViewHooks, PlatformPumpSignal};
use coop_desktop::supervisor::generate_random_hex;
use coop_desktop::tray_window::{
    APP_ORIGIN_WIN32, InRamAssetStore, LIGHT_WINDOW_BG_HEX, TrayWindowError, WebViewLifecycleHooks,
};
use coop_desktop::window_bounds::compute_default_window_bounds;
use windows_sys::Win32::Foundation::WAIT_FAILED;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MWMO_INPUTAVAILABLE, MessageBoxW,
    MsgWaitForMultipleObjectsEx, QS_ALLINPUT,
};

#[path = "rescue_log.rs"]
mod log;
pub(super) use log::redacted;

const PAGE: &str = "/offline-rescue.html";
const READY_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Ready,
    Close,
    Logs,
    Retry,
    Restore,
    Folder,
}

struct Session {
    key: String,
    ready: bool,
    restored: bool,
}

impl Session {
    fn new() -> Self {
        Self {
            key: generate_random_hex(32),
            ready: false,
            restored: false,
        }
    }

    fn assets(&self) -> Result<InRamAssetStore, TrayWindowError> {
        let mut assets = InRamAssetStore::default();
        let html = include_str!("offline.html")
            .replace("__NONCE__", &generate_random_hex(16))
            .replace("__SESSION__", &self.key)
            .replace("__URL__", &format!("{APP_ORIGIN_WIN32}{PAGE}"));
        assets.insert(PAGE, html.into_bytes())?;
        Ok(assets)
    }

    fn accept(&mut self, raw: &str) -> Option<Action> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Message<'a> {
            key: &'a str,
            action: &'a str,
        }
        if raw.len() > 160 || !raw.starts_with('{') {
            return None;
        }
        let msg: Message<'_> = serde_json::from_str(raw).ok()?;
        if msg.key != self.key {
            return None;
        }
        match (self.ready, msg.action) {
            (false, "ready") => {
                self.ready = true;
                Some(Action::Ready)
            }
            (true, "close") => Some(Action::Close),
            (true, "logs") => Some(Action::Logs),
            (true, "retry") => Some(Action::Retry),
            (true, "restore") if !self.restored => Some(Action::Restore),
            (true, "folder") => Some(Action::Folder),
            _ => None,
        }
    }
}

pub(super) fn show(
    home: &Path,
    summary: &'static str,
    diagnostics: &str,
) -> Result<bool, TrayWindowError> {
    let mut session = Session::new();
    // Start without an entry URL: the usual initial mount would inject desktopBridge.
    let mut view = NativePlatformWebViewHooks::create_for_profile(
        true,
        None,
        None,
        None,
        &home.join("EBWebView-Rescue"),
        &session.assets()?,
    )?;
    let mut bounds = compute_default_window_bounds();
    let width = bounds.width.min(850);
    let height = bounds.height.min(690);
    bounds.x += ((bounds.width - width) / 2) as i32;
    bounds.y += ((bounds.height - height) / 2) as i32;
    bounds.width = width;
    bounds.height = height;
    let id = view.recreate_controller(
        0,
        bounds,
        LIGHT_WINDOW_BG_HEX,
        "",
        &format!("{APP_ORIGIN_WIN32}{PAGE}"),
    )?;
    // A launcher can override the first ShowWindow with SW_HIDE. WebView2
    // defers navigation while hidden, so reveal the interactive frame now.
    view.activate();
    let result = pump(&mut view, &mut session, home, summary, diagnostics);
    view.destroy_controller(id)?;
    result
}

fn reply(view: &NativePlatformWebViewHooks, status: &str, text: &str) {
    view.post_web_message(&serde_json::json!({"rescue": status, "text": text}).to_string());
}

fn pump(
    view: &mut NativePlatformWebViewHooks,
    session: &mut Session,
    home: &Path,
    summary: &str,
    diagnostics: &str,
) -> Result<bool, TrayWindowError> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        match view.pump_events() {
            PlatformPumpSignal::CloseToTray | PlatformPumpSignal::Quit => return Ok(false),
            PlatformPumpSignal::RestoreFromTray => view.activate(),
            PlatformPumpSignal::Idle => {}
        }
        while let Some(raw) = view.try_recv_web_message() {
            let Some(action) = session.accept(&raw) else {
                continue;
            };
            match action {
                Action::Ready => reply(view, "ready", summary),
                Action::Close => return Ok(false),
                Action::Logs => reply(view, "logs", diagnostics),
                Action::Retry => return Ok(true),
                Action::Folder => {
                    let status = if open_home(home) {
                        "opened"
                    } else {
                        "openFailed"
                    };
                    reply(view, status, "");
                }
                Action::Restore => {
                    if !confirm_restore(view) {
                        reply(view, "cancelled", "");
                        continue;
                    }
                    reply(view, "busy", "");
                    let Some(restored) = restore(view, home)? else {
                        return Ok(false);
                    };
                    session.restored = restored;
                    reply(
                        view,
                        if restored {
                            "restored"
                        } else {
                            "restoreFailed"
                        },
                        "",
                    );
                }
            }
        }
        let timeout = if session.ready {
            u32::MAX
        } else {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(TrayWindowError::Lifecycle {
                    reason: "offline page did not load".into(),
                });
            }
            left.as_millis().max(1) as u32
        };
        wait_for_input(timeout, None)?;
    }
}

fn wait_for_input(timeout: u32, worker: Option<&JoinHandle<bool>>) -> Result<u32, TrayWindowError> {
    let handles = worker.map(AsRawHandle::as_raw_handle);
    // SAFETY: the borrowed thread handle (if present) lives through this wait.
    let result = unsafe {
        MsgWaitForMultipleObjectsEx(
            u32::from(handles.is_some()),
            handles.as_slice().as_ptr(),
            timeout,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        )
    };
    if result == WAIT_FAILED {
        return Err(TrayWindowError::Lifecycle {
            reason: std::io::Error::last_os_error().to_string(),
        });
    }
    Ok(result)
}

fn confirm_restore(view: &NativePlatformWebViewHooks) -> bool {
    let Some(hwnd) = view.active_hwnd_usize() else {
        return false;
    };
    let message = windows_sys::w!(
        "Restore the pre-upgrade database? All changes since that backup will be lost.\n\n确认回滚到升级前的数据库？备份之后的更改将丢失。"
    );
    // SAFETY: the owner is the active frame on this STA, and both strings are static.
    unsafe {
        MessageBoxW(
            hwnd as _,
            message,
            windows_sys::w!("Co-op Code"),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    }
}

fn restore(
    view: &mut NativePlatformWebViewHooks,
    home: &Path,
) -> Result<Option<bool>, TrayWindowError> {
    let home = home.to_owned();
    // The SQLite service acquires its own owner and backup locks. Do not interrupt
    // an in-progress transaction on close, or detach a writer across a retry.
    let Ok(worker) = std::thread::Builder::new()
        .spawn(move || coop_sqlite::restore_upgrade_backup(&home).is_ok())
    else {
        return Ok(Some(false));
    };
    let mut closed = false;
    loop {
        match wait_for_input(u32::MAX, Some(&worker)) {
            Ok(0) => break,
            Ok(_) => {
                closed |= matches!(
                    view.pump_events(),
                    PlatformPumpSignal::CloseToTray | PlatformPumpSignal::Quit
                );
                while view.try_recv_web_message().is_some() {}
            }
            Err(err) => {
                let _ = worker.join();
                return Err(err);
            }
        }
    }
    let restored = worker.join().unwrap_or(false);
    Ok((!closed).then_some(restored))
}

fn local_folder(home: &Path) -> Option<Vec<u16>> {
    use coop_primitives::paths::{explorer_path_argument, strip_win32_verbatim_prefix};
    // Reject UNC paths and shell syntax before resolving the directory, then
    // recheck the destination in case a junction changes the drive or prefix.
    let absolute = std::path::absolute(home).ok()?;
    explorer_path_argument(&strip_win32_verbatim_prefix(absolute.to_str()?), false)?;
    let path = absolute.canonicalize().ok()?;
    let local = strip_win32_verbatim_prefix(path.to_str()?);
    explorer_path_argument(&local, false)?;
    path.is_dir()
        .then(|| local.encode_utf16().chain([0]).collect())
}

fn open_home(home: &Path) -> bool {
    use std::ptr::null;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut std::ffi::c_void,
            verb: *const u16,
            file: *const u16,
            args: *const u16,
            cwd: *const u16,
            show: i32,
        ) -> isize;
    }
    let Some(folder) = local_folder(home) else {
        return false;
    };
    // SAFETY: pass the verified local directory as lpFile, never a command line.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            windows_sys::w!("explore"),
            folder.as_ptr(),
            null(),
            null(),
            1,
        ) > 32
    }
}

#[cfg(test)]
#[path = "rescue_tests.rs"]
mod tests;
