//! @layer L4
//! @purpose Win32 RAII guards for clipboard, global memory, COM apartments, and COM pointers.
//! @invariants Every acquired clipboard lock, GlobalLock, COM pointer, or STA apartment releases on Drop.
//! @public-surface ClipboardGuard, GlobalLockGuard, GlobalMemGuard, ComInitGuard, ComPtrGuard, CoTaskMemGuard, decode_utf16_bounded

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt as _;

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
    fn CoUninitialize();
    fn CoTaskMemFree(ptr: *mut c_void);
}

#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(hwnd: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalLock(mem: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(mem: *mut c_void) -> i32;
    fn GlobalFree(mem: *mut c_void) -> *mut c_void;
}

const COINIT_APARTMENTTHREADED: u32 = 0x2;
const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

pub(super) struct ClipboardGuard;

impl ClipboardGuard {
    pub(super) fn open() -> Option<Self> {
        // SAFETY: opens the system clipboard without an owner; paired with CloseClipboard in Drop.
        (unsafe { OpenClipboard(std::ptr::null_mut()) } != 0).then_some(Self)
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: only constructed after OpenClipboard succeeded.
        unsafe { let _ = CloseClipboard(); }
    }
}

pub(super) struct GlobalLockGuard {
    handle: *mut c_void,
    ptr: *mut c_void,
}

impl GlobalLockGuard {
    pub(super) unsafe fn lock(handle: *mut c_void) -> Option<Self> {
        if handle.is_null() {
            return None;
        }
        // SAFETY: caller provides a valid Win32 HGLOBAL handle.
        let ptr = unsafe { GlobalLock(handle) };
        (!ptr.is_null()).then_some(Self { handle, ptr })
    }

    pub(super) const fn ptr(&self) -> *mut c_void {
        self.ptr
    }
}

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        // SAFETY: paired with successful GlobalLock on `self.handle`.
        unsafe { let _ = GlobalUnlock(self.handle); }
    }
}

pub(super) struct GlobalMemGuard(*mut c_void);

impl GlobalMemGuard {
    pub(super) fn from_raw(ptr: *mut c_void) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    pub(super) const fn as_ptr(&self) -> *mut c_void {
        self.0
    }

    pub(super) fn disarm(mut self) {
        self.0 = std::ptr::null_mut();
    }
}

impl Drop for GlobalMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: frees an unowned HGLOBAL allocation not transferred to SetClipboardData.
            unsafe { let _ = GlobalFree(self.0); }
        }
    }
}

pub(super) struct ComInitGuard {
    should_uninit: bool,
}

impl ComInitGuard {
    pub(super) fn init_sta() -> Option<Self> {
        // SAFETY: initializes COM STA on the current thread; S_OK/S_FALSE require CoUninitialize.
        let hr = unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED) };
        if hr >= 0 {
            Some(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Some(Self { should_uninit: false })
        } else {
            None
        }
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: balanced with S_OK/S_FALSE CoInitializeEx on the same thread.
            unsafe { CoUninitialize(); }
        }
    }
}

pub(super) struct ComPtrGuard(*mut c_void);

impl ComPtrGuard {
    pub(super) fn from_raw(ptr: *mut c_void) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    pub(super) const fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for ComPtrGuard {
    fn drop(&mut self) {
        type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
        if !self.0.is_null() {
            // SAFETY: valid COM pointer whose vtable slot 2 is IUnknown::Release.
            unsafe {
                let vtbl = *(self.0 as *const *const *const c_void);
                if !vtbl.is_null() {
                    let release: ReleaseFn = std::mem::transmute(*vtbl.add(2));
                    let _ = release(self.0);
                }
            }
        }
    }
}

pub(super) struct CoTaskMemGuard(*mut u16);

impl CoTaskMemGuard {
    pub(super) fn from_raw(ptr: *mut u16) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    pub(super) const fn as_ptr(&self) -> *const u16 {
        self.0
    }
}

impl Drop for CoTaskMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: releases CoTaskMemAlloc buffer returned by IShellItem::GetDisplayName.
            unsafe { CoTaskMemFree(self.0.cast()); }
        }
    }
}

pub fn decode_utf16_bounded(units: &[u16]) -> String {
    let len = units.iter().position(|&ch| ch == 0).unwrap_or(units.len());
    OsString::from_wide(&units[..len]).to_string_lossy().into_owned()
}
