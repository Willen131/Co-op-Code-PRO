//! 60-round Win32 main-window, native HMENU/clipboard fuzz & GDI/USER/kernel handle/memory zero-leak stress test.
//! Sandbox isolated under the test process temporary directory

#![cfg(windows)]

use std::{
    error::Error, ffi::c_void, fs, path::{Path, PathBuf},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::{SystemTime, UNIX_EPOCH},
};
use coop_contracts::generated::ipc_channels::*;
use coop_desktop::{
    boot_paths::DesktopRuntimeState, bridge_script::INTERNAL_WINDOW_SET_ZOOM_CMD,
    host_port::{HostOutboundEvent, HostPortContext, LiveDesktopHostPort},
    ipc_router::{DesktopHostPort, DesktopIpcRouter},
    keyring_store::{DesktopKeyringStore, InMemoryKeyringBackend, OsCredentialPlatform},
    native_host::{DesktopWindowActions, NativePlatformWebViewHooks},
    remote_push::RemotePushController, tray_icon::{TrayIconHandle, set_tray_dark_theme},
    tray_window::{
        APP_ORIGIN_WIN32, ActivationTrigger, BootSnapshot, DARK_WINDOW_BG_HEX, HostPlatform,
        InRamAssetStore, LIGHT_WINDOW_BG_HEX, TrayWindowController, WindowBounds,
    },
    web_message::dispatch_web_message, win32_dialogs, window_bounds,
};
use parking_lot::RwLock;
use serde_json::{Value, json};
use tokio::sync::mpsc;

const GR_GDIOBJECTS: u32 = 0;
const GR_USEROBJECTS: u32 = 1;
const WM_CANCELMODE: u32 = 0x001F;
const GMEM_MOVEABLE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const CANCEL_TIMER_ID: usize = 0xC00F_57E5;
const TOTAL_ROUNDS: usize = 60;
const BASELINE_ROUND: usize = 10;
const MIDPOINT_ROUND: usize = 35;

static MENU_CANCEL_MODE: AtomicUsize = AtomicUsize::new(0);
static MENU_CANCEL_TICKS: AtomicUsize = AtomicUsize::new(0);
static TOTAL_CANCEL_FIRES: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCountersEx {
    cb: u32, page_fault_count: u32, peak_working_set_size: usize, working_set_size: usize,
    quota_peak_paged_pool_usage: usize, quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize, quota_non_paged_pool_usage: usize,
    pagefile_usage: usize, peak_pagefile_usage: usize, private_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn GetProcessId(process: *mut c_void) -> u32;
    fn OpenProcess(access: u32, inherit: i32, id: u32) -> *mut c_void;
    fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
    fn QueryFullProcessImageNameW(process: *mut c_void, flags: u32, name: *mut u16, size: *mut u32) -> i32;
    fn GetProcessHandleCount(process: *mut c_void, count: *mut u32) -> i32;
    fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut ProcessMemoryCountersEx, cb: u32) -> i32;
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    fn GlobalSize(mem: *mut c_void) -> usize;
    fn GlobalLock(mem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(mem: *mut c_void) -> i32;
    fn GlobalFree(mem: *mut c_void) -> *mut c_void;
}

#[link(name = "imm32")]
unsafe extern "system" {
    fn ImmDisableIME(thread_id: u32) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetGuiResources(process: *mut c_void, flags: u32) -> u32;
    fn MsgWaitForMultipleObjectsEx(count: u32, handles: *const *mut c_void, ms: u32, mask: u32, flags: u32) -> u32;
    fn SetTimer(hwnd: *mut c_void, id: usize, elapse: u32, func: Option<unsafe extern "system" fn(*mut c_void, u32, usize, u32)>) -> usize;
    fn KillTimer(hwnd: *mut c_void, id: usize) -> i32;
    fn EndMenu() -> i32;
    fn PostMessageW(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> i32;
    fn SetWindowPos(hwnd: *mut c_void, after: *mut c_void, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(proc: *mut c_void, class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
    fn NtQueryObject(handle: *mut c_void, class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
}

fn process_handles(mut visit: impl FnMut(u32)) -> Result<(u32, u32), Box<dyn Error>> {
    #[repr(C)]
    struct Entry { handle: usize, _hc: usize, _pc: usize, _acc: u32, _ti: u32, _attr: u32, _res: u32 }
    #[repr(C)]
    struct UniStr { len: u16, _max: u16, buf: *const u16 }
    let mut buf = vec![0usize; 32 * 1024];
    let bytes = std::mem::size_of_val(buf.as_slice());
    let mut ret = 0u32;
    let mut wv2_proc = 0u32;
    let mut processes = 0u32;
    // SAFETY: inspects own process handle table (ProcessHandleInformation=51) to isolate upstream WebView2 #5838 handles.
    unsafe {
        let proc = GetCurrentProcess();
        if NtQueryInformationProcess(proc, 51, buf.as_mut_ptr().cast(), u32::try_from(bytes)?, &mut ret) != 0 {
            return Err("cannot sample the process handle table".into());
        }
        let count = buf[0];
        let entries = buf.as_ptr().add(2).cast::<Entry>();
        if count > std::mem::size_of_val(&buf[2..]) / std::mem::size_of::<Entry>() {
            return Err("truncated process handle table".into());
        }
        let (mut tbuf, mut ibuf) = ([0usize; 64], [0u16; 260]);
        let type_bytes = u32::try_from(std::mem::size_of_val(&tbuf))?;
        for i in 0..count {
            let h = (*entries.add(i)).handle as *mut c_void;
            let mut tret = 0u32;
            if NtQueryObject(h, 2, tbuf.as_mut_ptr().cast(), type_bytes, &mut tret) != 0 { continue; }
            let us = &*(tbuf.as_ptr().cast::<UniStr>());
            if us.buf.is_null() || us.len != 14 { continue; }
            let ty = std::slice::from_raw_parts(us.buf, 7);
            if ty != [b'P' as u16, b'r' as u16, b'o' as u16, b'c' as u16, b'e' as u16, b's' as u16, b's' as u16] { continue; }
            let mut ilen = ibuf.len() as u32;
            processes += 1;
            if QueryFullProcessImageNameW(h, 0, ibuf.as_mut_ptr(), &mut ilen) != 0
                && String::from_utf16_lossy(&ibuf[..ilen as usize]).to_ascii_lowercase().ends_with("msedgewebview2.exe")
            {
                wv2_proc = wv2_proc.saturating_add(1);
                visit(GetProcessId(h));
            }
        }
    }
    Ok((processes, wv2_proc))
}

#[derive(Debug, Clone, Copy)]
struct ProcessMetrics {
    handles: u32,
    process_handles: u32,
    host_handles: u32,
    wv2_proc_handles: u32,
    gdi: u32,
    user: u32,
    working_set_kb: u64,
    private_usage_kb: u64,
}

impl ProcessMetrics {
    fn sample() -> Result<Self, Box<dyn Error>> {
        let mut handles = 0u32;
        let mut mem = ProcessMemoryCountersEx {
            cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
            ..ProcessMemoryCountersEx::default()
        };
        // SAFETY: queries current process handle, GUI resource, and memory counters.
        let (gdi, user) = unsafe {
            let proc = GetCurrentProcess();
            if GetProcessHandleCount(proc, &mut handles) == 0 {
                return Err("GetProcessHandleCount failed".into());
            }
            if K32GetProcessMemoryInfo(proc, &mut mem, mem.cb) == 0 {
                return Err("K32GetProcessMemoryInfo failed".into());
            }
            (GetGuiResources(proc, GR_GDIOBJECTS), GetGuiResources(proc, GR_USEROBJECTS))
        };
        let (process_handles, wv2_proc_handles) = process_handles(|_| {})?;
        Ok(Self {
            handles,
            process_handles,
            host_handles: handles.saturating_sub(wv2_proc_handles),
            wv2_proc_handles,
            gdi,
            user,
            working_set_kb: (mem.working_set_size / 1024) as u64,
            private_usage_kb: (mem.private_usage / 1024) as u64,
        })
    }
}

struct StressSandbox { root: PathBuf }

impl StressSandbox {
    fn new() -> Result<Self, Box<dyn Error>> {
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let root = std::env::temp_dir()
            .join(format!("coop-desktop-stress-{}-{ts}", std::process::id()));
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }
    fn path(&self) -> &Path { &self.root }
}

impl Drop for StressSandbox {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); }
}

unsafe extern "system" fn cancel_menu_timer(hwnd: *mut c_void, _msg: u32, id: usize, _time: u32) {
    let mode = MENU_CANCEL_MODE.load(Ordering::Acquire);
    let tick = MENU_CANCEL_TICKS.fetch_add(1, Ordering::AcqRel);
    TOTAL_CANCEL_FIRES.fetch_add(1, Ordering::Relaxed);
    // SAFETY: runs on STA thread inside TrackPopupMenuEx modal loop.
    unsafe {
        if mode == 0 || tick > 0 { let _ = EndMenu(); } else { let _ = PostMessageW(hwnd, WM_CANCELMODE, 0, 0); }
        if tick >= 2 { let _ = EndMenu(); let _ = KillTimer(hwnd, id); }
    }
}

fn show_and_cancel_menu(hwnd: usize, payload: &Value, dark: bool, round: usize) -> Result<Value, String> {
    MENU_CANCEL_MODE.store(round % 2, Ordering::Release);
    MENU_CANCEL_TICKS.store(0, Ordering::Release);
    let raw = hwnd as *mut c_void;
    // SAFETY: installs a short UI-thread timer on owned HWND and always kills it after menu returns.
    let timer = unsafe { SetTimer(raw, CANCEL_TIMER_ID, 15, Some(cancel_menu_timer)) };
    let res = win32_dialogs::menu::show(hwnd, payload, dark);
    if timer != 0 { unsafe { let _ = KillTimer(raw, CANCEL_TIMER_ID); } }
    res
}

fn build_rich_menu_payload(round: usize, pos: Value) -> Value {
    json!({
        "source": if round.is_multiple_of(2) { "mouse" } else { "keyboard" },
        "position": pos,
        "items": [
            { "id": "hdr-0", "label": "Leading Header", "header": true, "separatorBefore": true },
            { "id": "open", "label": "Open & Inspect", "detail": "Ctrl+\tO\r\n", "checked": true, "separatorBefore": true },
            { "id": "disabled-act", "label": "Disabled Action", "disabled": true },
            { "id": "empty-sub", "label": "Empty Submenu", "children": [] },
            { "id": "hdr-sub", "label": "Header Only", "children": [{ "id": "h", "label": "H", "header": true }] },
            { "id": "nested-1", "label": "Workspace & Tools", "separatorBefore": true, "children": [
                { "id": "sub-checked", "label": "Pin Tab", "checked": round.is_multiple_of(3) },
                { "id": "nested-2", "label": "Deep Actions", "children": [
                    { "id": "deep-a", "label": "Copy & Paste", "detail": "Ctrl+Shift+C" },
                    { "id": "deep-b", "label": "Muted Item", "disabled": true }
                ]}
            ]},
            { "id": "dup-sep", "label": "Duplicate Sep", "separatorBefore": true },
            { "id": "del-1", "label": "Delete Thread", "destructive": true },
            { "id": "del-2", "label": "Purge Cache", "destructive": true },
            { "id": "tail-hdr", "label": "Trailing", "header": true, "separatorBefore": true }
        ]
    })
}

fn build_deep_fuzz_payload(depth: usize) -> Value {
    let mut node = json!({ "id": "leaf", "label": "Deep Leaf" });
    for level in 0..depth {
        node = json!({ "id": format!("lvl-{level}"), "label": format!("Nested & Level {level}"), "children": [node] });
    }
    json!({ "items": [node] })
}

fn build_wide_fuzz_payload(count: usize) -> Value {
    let items: Vec<Value> = (0..count).map(|i| json!({ "id": format!("item-{i}"), "label": format!("Item #{i}") })).collect();
    json!({ "items": items })
}

fn fuzz_clipboard_buffers(round: usize) -> Result<(), Box<dyn Error>> {
    for &units in &[0usize, 1, 1024, 65_536 + (round % 4) * 16_384] {
        let bytes = units.saturating_mul(2).saturating_add(usize::from(units > 0 && (round + units) % 2 == 1));
        if bytes == 0 {
            assert_eq!(win32_dialogs::decode_utf16_bounded(&[]), "");
            continue;
        }
        // SAFETY: allocates isolated GMEM_MOVEABLE buffer (no global clipboard lock contention) and always frees it.
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if mem.is_null() { return Err("GlobalAlloc returned null".into()); }
            let actual_units = GlobalSize(mem) / std::mem::size_of::<u16>();
            let locked = GlobalLock(mem);
            if locked.is_null() { let _ = GlobalFree(mem); return Err("GlobalLock returned null".into()); }
            let slice = std::slice::from_raw_parts_mut(locked.cast::<u16>(), actual_units);
            for (idx, slot) in slice.iter_mut().enumerate() {
                *slot = match idx % 4 { 0 => b'A' as u16 + (idx % 26) as u16, 1 => 0x4E2D, 2 => 0xD800, _ => 0xDC00 };
            }
            assert!(!win32_dialogs::decode_utf16_bounded(slice).is_empty());
            if actual_units >= 4 {
                slice[3] = 0;
                assert_eq!(win32_dialogs::decode_utf16_bounded(slice).chars().count(), 3);
            }
            let _ = GlobalUnlock(mem);
            assert!(GlobalFree(mem).is_null(), "isolated clipboard buffer still locked");
        }
    }
    Ok(())
}

fn pump_sta(tray: &mut TrayWindowController<NativePlatformWebViewHooks>, rounds: usize) {
    for _ in 0..rounds { let _ = tray.hooks_mut().pump_events(); }
}

// The preview and chat pools create WebView2 controllers asynchronously. A successful
// create only queues work. Slot::report emits zoom state only after attaching the view.
fn await_surface_controllers(
    tray: &mut TrayWindowController<NativePlatformWebViewHooks>, host: &LiveDesktopHostPort,
    events: &mut mpsc::Receiver<HostOutboundEvent>,
) -> Result<(), Box<dyn Error>> {
    const TABS: [&str; 2] = ["preview-warmup", "webchat:warmup"];
    const QS_ALLINPUT: u32 = 0x04FF;
    const MWMO_INPUTAVAILABLE: u32 = 0x0004;
    let mut pending = TABS.to_vec();
    for id in TABS {
        host.invoke_host(PREVIEW_CREATE_TAB_CHANNEL, &json!({"tabId":id,"nativeSlot":true,"profileId":"default"}))?;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        pump_sta(tray, 1);
        for id in &pending {
            host.invoke_host(PREVIEW_SET_ZOOM_FACTOR_CHANNEL, &json!({"tabId":id,"nativeSlot":true,"zoomFactor":1.25}))?;
        }
        host.flush_surface_events();
        while let Ok(event) = events.try_recv() {
            if event.channel != PREVIEW_STATE_CHANGE_CHANNEL { continue; }
            if event.payload["navStatus"]["kind"] == "LoadFailed" { return Err(format!("surface startup failed: {}", event.payload).into()); }
            if event.payload["zoomFactor"] == 1.25 { pending.retain(|id| event.payload["tabId"] != *id); }
        }
        if pending.is_empty() { break; }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() { return Err(format!("WebView2 controllers not ready: {pending:?}").into()); }
        // SAFETY: zero handles; wait only for this STA's queued messages, including already-seen input.
        let result = unsafe { MsgWaitForMultipleObjectsEx(0, std::ptr::null(), u32::try_from(left.as_millis())?, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if result == u32::MAX { return Err(std::io::Error::last_os_error().into()); }
    }
    for id in TABS {
        host.invoke_host(PREVIEW_CLOSE_TAB_CHANNEL, &json!({"tabId":id,"nativeSlot":true}))?;
    }
    Ok(())
}

fn exercise_menu_and_zoom_round(
    round: usize, hwnd: usize, dark: bool, home: &Path,
    tray: &mut TrayWindowController<NativePlatformWebViewHooks>,
    router: &DesktopIpcRouter, fuzz: (&Value, &Value),
) -> Result<(), Box<dyn Error>> {
    let (deep_fuzz, wide_fuzz) = fuzz;
    let rect = Some((0, 0, 1200, 900));
    let pos = json!({ "x": 100.0, "y": 80.0 });
    assert_eq!(win32_dialogs::menu::resolve_client_point(&pos, 0, 0.0, rect), Some((100, 80)));
    assert_eq!(win32_dialogs::menu::resolve_client_point(&pos, 96, f64::NAN, rect), Some((100, 80)));
    assert_eq!(win32_dialogs::menu::resolve_client_point(&pos, 96, 1.5, rect), Some((150, 120)));
    assert_eq!(win32_dialogs::menu::resolve_client_point(&pos, 144, 2.5, rect), Some((375, 300)));
    assert_eq!(
        win32_dialogs::menu::resolve_client_point(&json!({ "x": -50.0, "y": -20.0 }), 96, 1.5, rect),
        None
    );

    let probe_zero = win32_dialogs::menu::zoom(hwnd, 0.0);
    let probe_nan = win32_dialogs::menu::zoom(hwnd, f64::NAN);
    assert!(probe_zero.is_finite() && probe_zero > 0.0);
    assert!(probe_nan.is_finite() && probe_nan > 0.0);

    const ZOOMS: &[f64] = &[0.75, 1.0, 1.25, 1.5, 2.0, 2.5];
    let target_zoom = ZOOMS[round % ZOOMS.len()];
    let applied = win32_dialogs::menu::zoom(hwnd, target_zoom);
    assert!(applied.is_finite() && applied >= 0.25);
    tray.hooks_mut().set_titlebar_zoom(applied);
    tray.set_zoom_factor(applied);
    let raw_zoom = json!({ "kind": "raw", "id": round as u64, "cmd": INTERNAL_WINDOW_SET_ZOOM_CMD, "payload": { "zoom": target_zoom } }).to_string();
    let zoom_reply = dispatch_web_message(router, APP_ORIGIN_WIN32, &raw_zoom, hwnd, &|| {});
    assert!(zoom_reply.is_some_and(|r| r.contains(r#""ok":true"#)));
    window_bounds::save_zoom(home, target_zoom)?;
    assert_eq!(window_bounds::load_zoom(home), Some(target_zoom));

    let rich = build_rich_menu_payload(round, json!({ "x": 120.0, "y": 90.0 }));
    assert_eq!(show_and_cancel_menu(hwnd, &rich, dark, round)?, Value::Null);
    if round.is_multiple_of(3) {
        let raw_hwnd = hwnd as *mut c_void;
        // SAFETY: temporarily positions owned HWND on negative virtual monitor coords, then restores it.
        unsafe { let _ = SetWindowPos(raw_hwnd, std::ptr::null_mut(), -1200, -300, 960, 680, SWP_NOZORDER | SWP_NOACTIVATE); }
        let neg_win = build_rich_menu_payload(round + 1, json!({ "x": 80.0, "y": 60.0 }));
        assert_eq!(show_and_cancel_menu(hwnd, &neg_win, !dark, round + 1)?, Value::Null);
        let neg_pos = build_rich_menu_payload(round + 2, json!({ "x": -40.0, "y": -25.0 }));
        assert_eq!(show_and_cancel_menu(hwnd, &neg_pos, dark, round)?, Value::Null);
        unsafe { let _ = SetWindowPos(raw_hwnd, std::ptr::null_mut(), 120, 80, 960, 680, SWP_NOZORDER | SWP_NOACTIVATE); }
    }
    assert!(win32_dialogs::menu::show(hwnd, deep_fuzz, dark).is_err());
    assert!(win32_dialogs::menu::show(hwnd, wide_fuzz, dark).is_err());
    assert_eq!(win32_dialogs::menu::show(hwnd, &json!({ "items": [] }), dark)?, Value::Null);
    assert_eq!(
        win32_dialogs::menu::show(hwnd, &json!({ "items": [{ "id": "h", "label": "Hdr", "header": true }] }), dark)?,
        Value::Null
    );
    Ok(())
}

fn exercise_surfaces_and_window_round(
    round: usize, dark: bool, home: &Path,
    tray: &mut TrayWindowController<NativePlatformWebViewHooks>,
    host_port: &LiveDesktopHostPort, window_actions: &DesktopWindowActions,
    outbound_rx: &mut mpsc::Receiver<HostOutboundEvent>,
) -> Result<u64, Box<dyn Error>> {
    let hwnd = tray.hooks().active_hwnd_usize().ok_or("missing active HWND before round actions")?;
    let theme_name = if dark { "dark" } else { "light" };
    host_port.invoke_host(SET_THEME_CHANNEL, &json!(theme_name))?;
    host_port.invoke_desktop_os(
        SET_WINDOW_CONTROLS_APPEARANCE_CHANNEL,
        &json!({ "backgroundColor": if dark { DARK_WINDOW_BG_HEX } else { LIGHT_WINDOW_BG_HEX } }),
    )?;
    if let Some(applied_dark) = window_actions.take_pending_theme() {
        tray.hooks_mut().set_theme_dark(applied_dark);
        set_tray_dark_theme(applied_dark);
        let _ = tray.set_background_hex(if applied_dark { DARK_WINDOW_BG_HEX } else { LIGHT_WINDOW_BG_HEX })?;
    }
    host_port.invoke_host(SET_CLIENT_SETTINGS_CHANNEL, &json!({ "theme": theme_name, "round": round }))?;
    assert_eq!(host_port.invoke_host(GET_CLIENT_SETTINGS_CHANNEL, &Value::Null)?["theme"], json!(theme_name));

    let maxed = win32_dialogs::window_toggle_maximize(hwnd);
    pump_sta(tray, 4);
    assert!(maxed && win32_dialogs::window_is_maximized(hwnd));
    let restored = win32_dialogs::window_toggle_maximize(hwnd);
    pump_sta(tray, 4);
    assert!(!restored && !win32_dialogs::window_is_maximized(hwnd));
    if round.is_multiple_of(5) {
        win32_dialogs::window_set_fullscreen(hwnd, true);
        pump_sta(tray, 3);
        assert!(win32_dialogs::window_is_fullscreen(hwnd));
        win32_dialogs::window_set_fullscreen(hwnd, false);
        pump_sta(tray, 3);
        assert!(!win32_dialogs::window_is_fullscreen(hwnd));
    }
    let _ = window_bounds::persist_hwnd_bounds(Some(home), Some(hwnd));
    let loaded_bounds = window_bounds::resolve_initial_window_bounds(home);
    assert!(loaded_bounds.width >= 320 && loaded_bounds.height >= 240);
    let (tab_a, tab_b) = (format!("preview-stress-{round}"), format!("webchat:stress-{round}"));
    for (idx, tab_id) in [&tab_a, &tab_b].iter().enumerate() {
        host_port.invoke_host(PREVIEW_CREATE_TAB_CHANNEL, &json!({
            "tabId": tab_id, "nativeSlot": true, "profileId": "default",
            "zoomFactor": if idx == 0 { 1.25 } else { 1.5 },
            "colorScheme": if idx == 0 { "system" } else if dark { "dark" } else { "light" }
        }))?;
        host_port.invoke_host(PREVIEW_SET_SHOWN_CHANNEL, &json!({
            "tabId": tab_id, "nativeSlot": true, "shown": true, "dpr": 1.0,
            "rect": { "x": 40 + (idx as i32) * 320, "y": 50, "width": 300, "height": 220 },
            "occlusionRects": [{ "x": 60, "y": 60, "width": 40, "height": 30 }, { "x": 120, "y": 90, "width": 50, "height": 25 }]
        }))?;
    }
    pump_sta(tray, 8);
    host_port.invoke_host(PREVIEW_SET_ZOOM_FACTOR_CHANNEL, &json!({ "tabId": tab_a, "nativeSlot": true, "zoomFactor": 1.5 }))?;
    host_port.invoke_host(PREVIEW_ZOOM_IN_CHANNEL, &json!({ "tabId": tab_b, "nativeSlot": true }))?;
    host_port.invoke_host(PREVIEW_SET_COLOR_SCHEME_CHANNEL, &json!({ "tabId": tab_b, "nativeSlot": true, "colorScheme": if dark { "light" } else { "dark" } }))?;
    host_port.invoke_host(SET_THEME_CHANNEL, &json!(if dark { "light" } else { "dark" }))?;
    pump_sta(tray, 6);
    host_port.flush_surface_events();
    while outbound_rx.try_recv().is_ok() {}
    host_port.invoke_host(PREVIEW_CLOSE_TAB_CHANNEL, &json!({ "tabId": tab_a, "nativeSlot": true }))?;
    if round.is_multiple_of(2) {
        host_port.invoke_host(PREVIEW_CLOSE_TAB_CHANNEL, &json!({ "tabId": tab_b, "nativeSlot": true }))?;
    }
    pump_sta(tray, 6);

    host_port.bind_hwnd(None);
    tray.hooks_mut().prepare_tray()?;
    let _ = tray.suspend_to_tray(format!("#/stress/{round}"), Vec::new())?;
    pump_sta(tray, 6);
    let receipt = tray.restore_from_tray(ActivationTrigger::TrayClick)?;
    tray.hooks().activate();
    let restored_hwnd = tray.hooks().active_hwnd_usize();
    assert!(restored_hwnd.is_some());
    host_port.bind_hwnd(restored_hwnd);
    pump_sta(tray, 8);
    Ok(receipt.elapsed_us)
}

// Controller Close is asynchronous. A previous browser exiting mid-sample can shift
// dozens of handles between the WebView2 and host buckets without changing the total.
fn browser_processes() -> Result<Vec<OwnedHandle>, Box<dyn Error>> {
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let mut browsers = std::collections::BTreeMap::new();
    process_handles(|pid| {
        if pid == 0 || browsers.contains_key(&pid) { return; }
        // SAFETY: acquire only wait rights to processes referenced by this test's own WebView.
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if !handle.is_null() {
            // SAFETY: OpenProcess returned a new, non-null handle owned by this scope.
            browsers.insert(pid, unsafe { OwnedHandle::from_raw_handle(handle) });
        }
    })?;
    if browsers.is_empty() {
        return Err("no live WebView2 process to verify".into());
    }
    Ok(browsers.into_values().collect())
}

fn await_browser_shutdown(browsers: Vec<OwnedHandle>) -> Result<(), Box<dyn Error>> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    println!("[stress-01] waiting for {} WebView2 processes", browsers.len());
    for browser in browsers {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        // SAFETY: the owned handle is live throughout the bounded wait.
        let result = unsafe { WaitForSingleObject(browser.as_raw_handle(), u32::try_from(left.as_millis())?) };
        if result != 0 {
            return Err(format!("WebView2 process did not exit after teardown ({result})").into());
        }
    }
    Ok(())
}

#[test]
fn stability_60_round_win32_gui_and_handle_convergence() -> Result<(), Box<dyn Error>> {
    // A third-party IME can load its own windows and GDI objects halfway
    // through the sample. This test drives menus and clipboard, not text input.
    // SAFETY: zero applies only to this test thread before it creates windows.
    unsafe { ImmDisableIME(0); }
    // A process exit masks retained handles. Recreate the entire host on the same STA.
    for batch in 1..=3 {
        TOTAL_CANCEL_FIRES.store(0, Ordering::Relaxed);
        let sandbox = StressSandbox::new()?;
        exercise_desktop_lifetime(sandbox.path())?;
        let closed = ProcessMetrics::sample()?;
        assert_eq!(closed.wv2_proc_handles, 0, "browser still active after teardown");
        fs::remove_dir_all(sandbox.path())?;
        println!("[stress-01] after teardown {batch}: {closed:?}");
    }
    Ok(())
}

fn exercise_desktop_lifetime(home: &Path) -> Result<(), Box<dyn Error>> {
    let assets = InRamAssetStore::with_minimal_shell();
    let boot = BootSnapshot::for_platform(HostPlatform::Win32);
    let bounds = WindowBounds { x: 120, y: 80, width: 960, height: 680, is_maximized: false };
    let tray_icon = TrayIconHandle::create("Co-op Code Stress-01")
        .map_err(|e| format!("TrayIconHandle::create failed: {e}"))?;
    let hooks = NativePlatformWebViewHooks::create_for_profile_with_bounds(
        true, None, Some(&format!("{APP_ORIGIN_WIN32}/#/")), Some(&boot), &home.join("EBWebView"), &assets, bounds,
    )?;
    let shared_hwnd = hooks.shared_hwnd();
    let mut tray = TrayWindowController::new(HostPlatform::Win32, 1, 1, assets, hooks);
    let (outbound_tx, mut outbound_rx) = mpsc::channel(256);
    let window_actions = Arc::new(DesktopWindowActions::new(Arc::clone(&shared_hwnd)));
    let keyring = DesktopKeyringStore::with_backend(
        Some("stress-01"), OsCredentialPlatform::WindowsCredentialManager, Arc::new(InMemoryKeyringBackend::default()),
    );
    let host_port = Arc::new(LiveDesktopHostPort::new(RemotePushController::default()).with_context(
        HostPortContext {
            home_dir: home.to_path_buf(), keyring, runtime_state: Arc::new(RwLock::new(DesktopRuntimeState::default())),
            active_hwnd: shared_hwnd, outbound_tx, window_actions: Arc::clone(&window_actions) as Arc<_>,
        },
    ));
    let router = DesktopIpcRouter::new(Arc::clone(&host_port) as Arc<dyn DesktopHostPort>);
    tray.hooks().activate();
    host_port.bind_hwnd(tray.hooks().active_hwnd_usize());
    await_surface_controllers(&mut tray, &host_port, &mut outbound_rx)?;
    let (deep_fuzz, wide_fuzz) = (build_deep_fuzz_payload(64), build_wide_fuzz_payload(1_000));
    let (mut m10, mut m35, mut m60) = (None, None, None);

    println!("[stress-01] round | total_h | host_h | wv2_proc | gdi | user | ws_kb | priv_kb | restore_us | cancel_fires");
    for round in 1..=TOTAL_ROUNDS {
        let dark = round.is_multiple_of(2);
        let hwnd = tray.hooks().active_hwnd_usize().ok_or("missing HWND")?;
        exercise_menu_and_zoom_round(round, hwnd, dark, home, &mut tray, &router, (&deep_fuzz, &wide_fuzz))?;
        fuzz_clipboard_buffers(round)?;
        let restore_us = exercise_surfaces_and_window_round(
            round, dark, home, &mut tray, &host_port, &window_actions, &mut outbound_rx,
        )?;
        if round == BASELINE_ROUND || round == MIDPOINT_ROUND || round == TOTAL_ROUNDS || round.is_multiple_of(5) {
            if let Some(cur) = tray.hooks().active_hwnd_usize() {
                let _ = win32_dialogs::menu::zoom(cur, 1.0);
                tray.hooks_mut().set_titlebar_zoom(1.0);
            }
            pump_sta(&mut tray, 12);
            let m = ProcessMetrics::sample()?;
            println!(
                "[stress-01] {:>5} | {:>7} | {:>6} | {:>8} | {:>3} | {:>4} | {:>5} | {:>7} | {:>10} | {:>12}",
                round, m.handles, m.host_handles, m.wv2_proc_handles, m.gdi, m.user,
                m.working_set_kb, m.private_usage_kb, restore_us, TOTAL_CANCEL_FIRES.load(Ordering::Relaxed)
            );
            if round == BASELINE_ROUND { m10 = Some(m); }
            if round == MIDPOINT_ROUND { m35 = Some(m); }
            if round == TOTAL_ROUNDS { m60 = Some(m); }
        }
    }
    let browsers = browser_processes()?;
    host_port.bind_hwnd(None);
    let _ = tray.suspend_to_tray(String::from("#/"), Vec::new())?;
    pump_sta(&mut tray, 8);
    drop(tray);
    drop(tray_icon);
    await_browser_shutdown(browsers)?;

    let (b, mid, end) = (m10.ok_or("m10")?, m35.ok_or("m35")?, m60.ok_or("m60")?);
    let (d_gdi, d_user) = (i64::from(end.gdi) - i64::from(b.gdi), i64::from(end.user) - i64::from(b.user));
    let (d_host_all, d_host_2nd) = (
        i64::from(end.host_handles) - i64::from(b.host_handles),
        i64::from(end.host_handles) - i64::from(mid.host_handles),
    );
    let d_wv2_all = i64::from(end.wv2_proc_handles) - i64::from(b.wv2_proc_handles);
    let (d_mem_all, d_mem_2nd) = (
        end.private_usage_kb as i64 - b.private_usage_kb as i64,
        end.private_usage_kb as i64 - mid.private_usage_kb as i64,
    );
    println!(
        "[stress-01] DELTA(10->60): dGDI={d_gdi}, dUSER={d_user}, dHostH={d_host_all} (35->60: {d_host_2nd}), dWv2ProcH={d_wv2_all}, dPrivKB={d_mem_all} (35->60: {d_mem_2nd})"
    );
    assert!(TOTAL_CANCEL_FIRES.load(Ordering::Relaxed) >= TOTAL_ROUNDS, "native HMENU cancel timer never fired");
    assert!(d_gdi <= 4, "GDI handle leak detected: 10->60 delta = {d_gdi} (m10={b:?}, m35={mid:?}, m60={end:?})");
    assert!(d_user <= 4, "USER handle leak detected: 10->60 delta = {d_user} (m10={b:?}, m35={mid:?}, m60={end:?})");
    assert!(
        d_host_all <= 24 && d_host_2nd <= 12,
        "Host kernel handle leak detected: 10->60={d_host_all}, 35->60={d_host_2nd} (m10={b:?}, m35={mid:?}, m60={end:?})"
    );
    assert!(d_wv2_all <= 55, "Excessive WebView2 controller churn: dWv2ProcH={d_wv2_all}");
    // Include exited renderers, whose process handles may no longer resolve to a file name.
    assert!(b.wv2_proc_handles > 0 && end.wv2_proc_handles > 0, "missing WebView2 sample");
    assert!(end.process_handles <= b.process_handles + 8, "process handles grew: {b:?} -> {end:?}");
    assert!(
        d_mem_all <= 16_384 && d_mem_2nd <= 8_192,
        "Private memory leak detected: 10->60={d_mem_all}KB, 35->60={d_mem_2nd}KB"
    );
    Ok(())
}
