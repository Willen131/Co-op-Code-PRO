//! Win32 captures are pinned to the foreground HWND and process at the shortcut edge.
use super::*;
use coop_ffi_desktop_os::ModifierPair;
use std::ffi::c_void;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

mod crop;
mod raw_input;
pub(super) use crop::crop;
use raw_input::{
    PairAction, RawKeyboardSink, RawModifierPairState, STUCK_TIMEOUT_MS, STUCK_TIMER_ID, WM_INPUT,
};

#[repr(C)]
#[derive(Default)]
struct Msg {
    hwnd: usize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    x: i32,
    y: i32,
    private: u32,
}
#[link(name = "user32")]
unsafe extern "system" {
    fn GetForegroundWindow() -> *mut c_void;
    fn GetWindowThreadProcessId(hwnd: usize, pid: *mut u32) -> u32;
    fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> usize;
    fn CloseDesktop(handle: usize) -> i32;
    fn RegisterHotKey(hwnd: usize, id: i32, modifiers: u32, key: u32) -> i32;
    fn UnregisterHotKey(hwnd: usize, id: i32) -> i32;
    fn SetTimer(hwnd: usize, id: usize, ms: u32, proc: usize) -> usize;
    fn KillTimer(hwnd: usize, id: usize) -> i32;
    fn PeekMessageA(msg: *mut Msg, hwnd: usize, from: u32, to: u32, remove: u32) -> i32;
    fn GetMessageW(msg: *mut Msg, hwnd: usize, from: u32, to: u32) -> i32;
    fn PostThreadMessageW(tid: u32, msg: u32, wp: usize, lp: isize) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetSystemTime(fields: *mut u16);
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn QueryFullProcessImageNameW(
        process: *mut c_void,
        flags: u32,
        out: *mut u16,
        len: *mut u32,
    ) -> i32;
}

pub(super) fn timestamp() -> String {
    let mut fields = [0u16; 8];
    // SAFETY: SYSTEMTIME is an ordered array of eight WORDs.
    unsafe {
        GetSystemTime(fields.as_mut_ptr());
    }
    let [y, m, _, d, h, min, s, ms] = fields;
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}.{ms:03}Z")
}

pub(super) fn app(pid: u32) -> Option<String> {
    let mut buf = [0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: limited query access only. The writable buffer length is in UTF-16 units.
    let ok = unsafe {
        let handle = OpenProcess(0x1000, 0, pid);
        if handle.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(handle);
        ok
    };
    if ok == 0 {
        return None;
    }
    let name = String::from_utf16_lossy(&buf[..len as usize]);
    Some(Path::new(&name).file_stem()?.to_string_lossy().into_owned())
}

pub(super) fn can_access() -> bool {
    // SAFETY: query the input desktop with DESKTOP_READOBJECTS, never read any pixels.
    unsafe {
        let h = OpenInputDesktop(0, 0, 1);
        h != 0 && CloseDesktop(h) != 0
    }
}
pub(super) fn owner(hwnd: NonZeroUsize) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: GetWindowThreadProcessId validates the HWND and writes to this stack word.
    let tid = unsafe { GetWindowThreadProcessId(hwnd.get(), &mut pid) };
    (tid != 0 && pid != 0).then_some(pid)
}
fn foreground() -> Option<Target> {
    // SAFETY: read a borrowed HWND, checked by owner and again before capture.
    let hwnd = NonZeroUsize::new(unsafe { GetForegroundWindow() } as usize)?;
    Some(Target {
        hwnd,
        pid: owner(hwnd)?,
    })
}

const HOTKEY_ID: i32 = 0x4231;
const WM_HOTKEY: u32 = 0x0312;
const WM_TIMER: u32 = 0x0113;
const WM_QUIT: u32 = 0x0012;

fn chord(value: &Value) -> Option<(u32, u32)> {
    let name = value["key"].as_str()?.to_ascii_lowercase();
    let key = match name.as_str() {
        "space" | " " => 32,
        "backspace" => 8,
        "tab" => 9,
        "enter" => 13,
        "escape" => 27,
        "delete" => 46,
        "arrowleft" => 37,
        "arrowup" => 38,
        "arrowright" => 39,
        "arrowdown" => 40,
        "home" => 36,
        "end" => 35,
        "pageup" => 33,
        "pagedown" => 34,
        "insert" => 45,
        ";" => 186,
        "=" => 187,
        "," => 188,
        "-" => 189,
        "." => 190,
        "/" => 191,
        "\x60" => 192,
        "[" => 219,
        "\\" => 220,
        "]" => 221,
        "'" => 222,
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
            u32::from(k.as_bytes()[0].to_ascii_uppercase())
        }
        k => {
            111 + k
                .strip_prefix('f')?
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=24).contains(n))?
        }
    };
    let modifiers = u32::from(value["altKey"] == true)
        | (u32::from(value["ctrlKey"] == true || value["modKey"] == true) << 1)
        | (u32::from(value["shiftKey"] == true) << 2)
        | (u32::from(value["metaKey"] == true) << 3);
    (modifiers != 0).then_some((modifiers | 0x4000, key))
}

pub(super) fn available(value: &Value) -> bool {
    if !can_access() {
        return false;
    }
    if value["kind"].is_string() {
        return true;
    }
    let Some((mods, key)) = chord(value) else {
        return false;
    };
    // SAFETY: register a temporary, thread-local binding and immediately release it.
    unsafe {
        RegisterHotKey(0, HOTKEY_ID + 1, mods, key) != 0 && UnregisterHotKey(0, HOTKEY_ID + 1) != 0
    }
}

pub(super) struct Listener {
    thread_id: u32,
    worker: Option<JoinHandle<()>>,
    events: mpsc::Receiver<Target>,
}
impl Listener {
    pub(super) fn start(shortcut: Value) -> Result<Self, String> {
        let (tx, events) = mpsc::sync_channel(1);
        let (ready, started) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("snapshot-shortcut".into())
            .spawn(move || {
                let mut msg = Msg::default();
                // SAFETY: initialize the thread message queue before publishing its id.
                unsafe {
                    PeekMessageA(&mut msg, 0, 0, 0, 0);
                }
                let chord = chord(&shortcut);
                let mut pair_state = RawModifierPairState::new(match shortcut["modifier"].as_str() {
                    Some("control") => ModifierPair::Control,
                    Some("alt") => ModifierPair::Alt,
                    Some("meta") => ModifierPair::Meta,
                    _ => ModifierPair::Shift,
                });
                let mut raw_sink: Option<RawKeyboardSink> = None;
                let mut timeout_armed = false;
                // SAFETY: the thread owns its hotkey or raw-input sink until the pump exits.
                unsafe {
                    if let Some((mods, key)) = chord {
                        if RegisterHotKey(0, HOTKEY_ID, mods, key) == 0 {
                            return;
                        }
                    } else if shortcut["kind"].is_string() {
                        let Some(sink) = RawKeyboardSink::create() else {
                            return;
                        };
                        raw_sink = Some(sink);
                    } else {
                        return;
                    }
                    if ready.send(GetCurrentThreadId()).is_ok() {
                        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                            let fired = if let Some(sink) = &raw_sink {
                                match msg.message {
                                    WM_INPUT => {
                                        let key = RawKeyboardSink::read_keyboard(msg.lparam);
                                        RawKeyboardSink::finish_input(msg.hwnd, msg.message, msg.wparam, msg.lparam);
                                        if let Some((vk, sc, fl)) = key {
                                            match pair_state.on_key(vk, sc, fl) {
                                                PairAction::StartTimeout => {
                                                    let _ = SetTimer(sink.hwnd(), STUCK_TIMER_ID, STUCK_TIMEOUT_MS, 0);
                                                    timeout_armed = true;
                                                    false
                                                }
                                                PairAction::CancelTimeout => {
                                                    if timeout_armed {
                                                        let _ = KillTimer(sink.hwnd(), STUCK_TIMER_ID);
                                                        timeout_armed = false;
                                                    }
                                                    false
                                                }
                                                PairAction::Fire => {
                                                    if timeout_armed {
                                                        let _ = KillTimer(sink.hwnd(), STUCK_TIMER_ID);
                                                        timeout_armed = false;
                                                    }
                                                    true
                                                }
                                                PairAction::None => false,
                                            }
                                        } else {
                                            false
                                        }
                                    }
                                    WM_TIMER if msg.wparam == STUCK_TIMER_ID => {
                                        let _ = KillTimer(sink.hwnd(), STUCK_TIMER_ID);
                                        timeout_armed = false;
                                        pair_state.on_timeout();
                                        false
                                    }
                                    _ => false,
                                }
                            } else {
                                msg.message == WM_HOTKEY
                                    && msg.wparam == HOTKEY_ID as usize
                                    && chord.is_some_and(|(mods, key)| {
                                        msg.lparam as u32 == (key << 16) | (mods & 15)
                                    })
                            };
                            if fired
                                && let Some(target) = foreground()
                                && tx.try_send(target).is_ok()
                            {
                                crate::native_host::signal_ui_wake();
                            }
                        }
                    }
                    if let Some(sink) = raw_sink.take() {
                        if timeout_armed {
                            let _ = KillTimer(sink.hwnd(), STUCK_TIMER_ID);
                        }
                        drop(sink);
                    } else {
                        UnregisterHotKey(0, HOTKEY_ID);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let thread_id = started
            .recv()
            .map_err(|_| "Unable to register the capture shortcut.")?;
        Ok(Self {
            thread_id,
            worker: Some(worker),
            events,
        })
    }
    pub(super) fn take(&self) -> Option<Target> {
        self.events.try_recv().ok()
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: this id belongs to the helper whose queue signaled readiness.
        if unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) } != 0
            && let Some(worker) = self.worker.take()
        {
            let _ = worker.join();
        }
    }
}
