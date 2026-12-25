//! @layer L4
//! @purpose Event-driven Win32 Raw Input (WM_INPUT / RIDEV_INPUTSINK) modifier-pair detector with 0 Hz idle wakeup.
//! @invariants Zero permanent polling timers; safety timeout runs only while one modifier is held.
//! @public-surface WM_INPUT, STUCK_TIMER_ID, STUCK_TIMEOUT_MS, PairAction, RawModifierPairState, RawKeyboardSink

use coop_ffi_desktop_os::ModifierPair;
use std::ffi::c_void;

pub(super) const WM_INPUT: u32 = 0x00FF;
pub(super) const STUCK_TIMER_ID: usize = 0x51A9;
pub(super) const STUCK_TIMEOUT_MS: u32 = 1500;

const RID_INPUT: u32 = 0x1000_0003;
const RIM_TYPEKEYBOARD: u32 = 1;
const RIDEV_REMOVE: u32 = 0x0000_0001;
const RIDEV_INPUTSINK: u32 = 0x0000_0100;
const RI_KEY_BREAK: u16 = 0x0001;
const RI_KEY_E0: u16 = 0x0002;
const HWND_MESSAGE: *mut c_void = (-3isize) as *mut c_void;

#[repr(C)]
struct RawInputDevice {
    usage_page: u16,
    usage: u16,
    flags: u32,
    target: *mut c_void,
}

#[repr(C)]
struct RawInputHeader {
    dw_type: u32,
    dw_size: u32,
    h_device: *mut c_void,
    w_param: usize,
}

#[repr(C)]
struct RawKeyboard {
    make_code: u16,
    flags: u16,
    reserved: u16,
    vkey: u16,
    message: u32,
    extra_information: u32,
}

#[repr(C)]
struct RawInputKeyboard {
    header: RawInputHeader,
    keyboard: RawKeyboard,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: *mut c_void,
        menu: *mut c_void,
        instance: *mut c_void,
        param: *mut c_void,
    ) -> *mut c_void;
    fn DestroyWindow(hwnd: *mut c_void) -> i32;
    fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> isize;
    fn RegisterRawInputDevices(devices: *const RawInputDevice, count: u32, size: u32) -> i32;
    fn GetRawInputData(
        raw: *mut c_void,
        command: u32,
        data: *mut c_void,
        size: *mut u32,
        header_size: u32,
    ) -> u32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PairAction {
    None,
    StartTimeout,
    CancelTimeout,
    Fire,
}

pub(super) struct RawModifierPairState {
    pair: ModifierPair,
    left_down: bool,
    right_down: bool,
    fired: bool,
    timer_active: bool,
}

impl RawModifierPairState {
    pub(super) fn new(pair: ModifierPair) -> Self {
        Self { pair, left_down: false, right_down: false, fired: false, timer_active: false }
    }

    #[cfg(test)]
    pub(super) fn is_timer_active(&self) -> bool {
        self.timer_active
    }

    pub(super) fn on_timeout(&mut self) {
        self.left_down = false;
        self.right_down = false;
        self.fired = false;
        self.timer_active = false;
    }

    pub(super) fn on_key(&mut self, vkey: u16, make_code: u16, flags: u16) -> PairAction {
        let is_down = (flags & RI_KEY_BREAK) == 0;
        let e0 = (flags & RI_KEY_E0) != 0;
        let side = match self.pair {
            ModifierPair::Shift => match vkey {
                0xA0 => Some(false),
                0xA1 => Some(true),
                0x10 => Some(make_code == 0x36 || e0),
                _ => None,
            },
            ModifierPair::Control => match vkey {
                0xA2 => Some(false),
                0xA3 => Some(true),
                0x11 => Some(e0),
                _ => None,
            },
            ModifierPair::Alt => match vkey {
                0xA4 => Some(false),
                0xA5 => Some(true),
                0x12 => Some(e0),
                _ => None,
            },
            ModifierPair::Meta => match vkey {
                0x5B => Some(false),
                0x5C => Some(true),
                _ => None,
            },
        };
        let Some(is_right) = side else { return PairAction::None; };
        if is_right { self.right_down = is_down; } else { self.left_down = is_down; }
        if self.left_down && self.right_down {
            self.timer_active = false;
            if !self.fired {
                self.fired = true;
                return PairAction::Fire;
            }
            return PairAction::None;
        }
        if self.left_down || self.right_down {
            if !self.fired && !self.timer_active {
                self.timer_active = true;
                return PairAction::StartTimeout;
            }
            return PairAction::None;
        }
        self.fired = false;
        if self.timer_active {
            self.timer_active = false;
            PairAction::CancelTimeout
        } else {
            PairAction::None
        }
    }
}

pub(super) struct RawKeyboardSink {
    hwnd: *mut c_void,
}

impl RawKeyboardSink {
    pub(super) fn create() -> Option<Self> {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: creates a message-only window owned by the shortcut listener thread.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        let device = RawInputDevice {
            usage_page: 0x01,
            usage: 0x06,
            flags: RIDEV_INPUTSINK,
            target: hwnd,
        };
        // SAFETY: registers keyboard raw input targeting our message-only HWND.
        let ok = unsafe {
            RegisterRawInputDevices(&device, 1, size_of::<RawInputDevice>() as u32) != 0
        };
        if !ok {
            // SAFETY: destroy HWND on registration failure.
            unsafe { let _ = DestroyWindow(hwnd); }
            return None;
        }
        Some(Self { hwnd })
    }

    pub(super) fn hwnd(&self) -> usize {
        self.hwnd as usize
    }

    pub(super) fn read_keyboard(lparam: isize) -> Option<(u16, u16, u16)> {
        let mut buf = [0u8; 64];
        let mut size = buf.len() as u32;
        // SAFETY: reads keyboard RAWINPUT payload into aligned stack buffer.
        let written = unsafe {
            GetRawInputData(
                lparam as *mut c_void,
                RID_INPUT,
                buf.as_mut_ptr().cast(),
                &mut size,
                size_of::<RawInputHeader>() as u32,
            )
        };
        if written == u32::MAX || (written as usize) < size_of::<RawInputKeyboard>() {
            return None;
        }
        // SAFETY: `written >= size_of::<RawInputKeyboard>()` verified; read unaligned safely.
        let raw = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast::<RawInputKeyboard>()) };
        if raw.header.dw_type != RIM_TYPEKEYBOARD {
            return None;
        }
        Some((raw.keyboard.vkey, raw.keyboard.make_code, raw.keyboard.flags))
    }

    pub(super) fn finish_input(hwnd: usize, msg: u32, wp: usize, lp: isize) {
        // SAFETY: DefWindowProcW cleans up raw input system resources for WM_INPUT.
        unsafe { let _ = DefWindowProcW(hwnd as *mut c_void, msg, wp, lp); }
    }
}

impl Drop for RawKeyboardSink {
    fn drop(&mut self) {
        let remove = RawInputDevice {
            usage_page: 0x01,
            usage: 0x06,
            flags: RIDEV_REMOVE,
            target: std::ptr::null_mut(),
        };
        // SAFETY: unregisters keyboard raw input and destroys our message-only HWND on same thread.
        unsafe {
            let _ = RegisterRawInputDevices(&remove, 1, size_of::<RawInputDevice>() as u32);
            if !self.hwnd.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_modifier_pair_is_event_driven_and_zero_timer_when_idle() {
        let mut state = RawModifierPairState::new(ModifierPair::Shift);
        assert!(!state.is_timer_active());
        assert_eq!(state.on_key(0x10, 0x2A, 0), PairAction::StartTimeout);
        assert!(state.is_timer_active());
        assert_eq!(state.on_key(0x10, 0x36, 0), PairAction::Fire);
        assert!(!state.is_timer_active());
        assert_eq!(state.on_key(0x10, 0x36, 0), PairAction::None);
        assert_eq!(state.on_key(0x10, 0x2A, RI_KEY_BREAK), PairAction::None);
        assert_eq!(state.on_key(0x10, 0x36, RI_KEY_BREAK), PairAction::None);
        assert!(!state.is_timer_active());

        // Single key press + release cancels timeout back to 0 Hz.
        assert_eq!(state.on_key(0x10, 0x2A, 0), PairAction::StartTimeout);
        assert_eq!(state.on_key(0x10, 0x2A, RI_KEY_BREAK), PairAction::CancelTimeout);
        assert!(!state.is_timer_active());

        // Timeout clears stale state back to 0 Hz.
        assert_eq!(state.on_key(0x10, 0x2A, 0), PairAction::StartTimeout);
        state.on_timeout();
        assert!(!state.is_timer_active());
        assert_eq!(state.on_key(0x10, 0x36, 0), PairAction::StartTimeout);
    }
}
