//! Confirm user-visible changes and send local skills to the Windows recycle bin.
use std::path::Path;

#[cfg(not(windows))]
pub(super) fn reveal(_: &Path) -> bool {
    false
}

#[cfg(not(windows))]
pub(super) fn confirm(_: &Path) -> Result<bool, String> {
    Err("Recycle bin unavailable".into())
}

#[cfg(not(windows))]
pub(super) fn trash(_: &Path) -> Result<(), String> {
    Err("Recycle bin unavailable".into())
}

#[cfg(windows)]
pub(super) fn reveal(path: &Path) -> bool {
    path.to_str()
        .is_some_and(crate::win32_dialogs::show_in_folder)
}

#[cfg(windows)]
pub(super) fn confirm(path: &Path) -> Result<bool, String> {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(owner: *mut std::ffi::c_void, text: *const u16, caption: *const u16, flags: u32) -> i32;
    }
    let message = format!(
        "Move this skill to the Recycle Bin?\nOther agents using this skill file will also be affected.\n\n{}\0",
        path.display()
    );
    let text: Vec<_> = message.encode_utf16().collect();
    let title: Vec<_> = "Delete skill\0".encode_utf16().collect();
    // MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2. Both strings stay live through the modal call.
    match unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), 0x134) } {
        6 => Ok(true),
        7 => Ok(false),
        _ => Err(std::io::Error::last_os_error().to_string()),
    }
}

#[cfg(windows)]
pub(super) fn trash(path: &Path) -> Result<(), String> {
    let target = path.to_owned();
    // IFileOperation requires an STA even when IPC is dispatched on an MTA thread.
    std::thread::Builder::new()
        .spawn(move || win::recycle(&target))
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "Recycle bin operation failed".to_owned())?
}

#[cfg(windows)]
mod win {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};
    type Ptr = *mut c_void;
    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);
    const OP: Guid = Guid(
        0x3ad05575,
        0x8857,
        0x4850,
        [0x92, 0x77, 0x11, 0xb8, 0x5b, 0xdb, 0x8e, 0x09],
    );
    const IOP: Guid = Guid(
        0x947aab5f,
        0x0a5c,
        0x4c13,
        [0xb4, 0xd6, 0x4b, 0xf7, 0x83, 0x6f, 0xc9, 0xf8],
    );
    const ITEM: Guid = Guid(
        0x43826d1e,
        0xe718,
        0x42ee,
        [0xbc, 0x55, 0xa1, 0xe2, 0x61, 0xc3, 0x7b, 0xfe],
    );
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: Ptr, flags: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            id: *const Guid,
            outer: Ptr,
            context: u32,
            iid: *const Guid,
            ptr: *mut Ptr,
        ) -> i32;
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHCreateItemFromParsingName(
            name: *const u16,
            ctx: Ptr,
            iid: *const Guid,
            ptr: *mut Ptr,
        ) -> i32;
    }
    #[repr(C)]
    struct Operations {
        unknown_and_advise: [usize; 5],
        flags: unsafe extern "system" fn(Ptr, u32) -> i32,
        progress_through_copy: [usize; 12],
        delete: unsafe extern "system" fn(Ptr, Ptr, Ptr) -> i32,
        delete_many_and_new: [usize; 2],
        perform: unsafe extern "system" fn(Ptr) -> i32,
        aborted: unsafe extern "system" fn(Ptr, *mut i32) -> i32,
    }
    struct Interface(Ptr);
    impl Interface {
        fn new(ptr: Ptr) -> Result<Self, String> {
            if ptr.is_null() {
                Err("Recycle bin COM interface returned null".into())
            } else {
                Ok(Self(ptr))
            }
        }
    }
    impl Drop for Interface {
        fn drop(&mut self) {
            if self.0.is_null() {
                return;
            }
            // Every interface returned by the shell starts with IUnknown.
            unsafe {
                let table = *self
                    .0
                    .cast::<*const unsafe extern "system" fn(Ptr) -> u32>();
                if !table.is_null() {
                    (*table.add(2))(self.0);
                }
            }
        }
    }
    struct ComInitGuard {
        should_uninit: bool,
    }
    impl ComInitGuard {
        fn init_sta() -> Result<Self, String> {
            const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;
            // SAFETY: initializes STA on this dedicated worker thread; paired with CoUninitialize.
            let hr = unsafe { CoInitializeEx(null_mut(), 2) };
            if hr >= 0 {
                Ok(Self { should_uninit: true })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self { should_uninit: false })
            } else {
                check(hr).map(|()| Self { should_uninit: false })
            }
        }
    }
    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe { CoUninitialize() }
            }
        }
    }
    fn check(hr: i32) -> Result<(), String> {
        if hr < 0 {
            Err(format!("Recycle bin operation failed (0x{hr:08x})"))
        } else {
            Ok(())
        }
    }
    pub(super) fn recycle(path: &Path) -> Result<(), String> {
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let _apt = ComInitGuard::init_sta()?;
        // The returned interfaces are released on this thread before the apartment exits.
        unsafe {
            let mut op_ptr = null_mut();
            check(CoCreateInstance(&OP, null_mut(), 1, &IOP, &mut op_ptr))?;
            let op = Interface::new(op_ptr)?;
            let mut item_ptr = null_mut();
            check(SHCreateItemFromParsingName(
                name.as_ptr(),
                null_mut(),
                &ITEM,
                &mut item_ptr,
            ))?;
            let item = Interface::new(item_ptr)?;
            let methods = *op.0.cast::<*const Operations>();
            if methods.is_null() {
                return Err("Recycle bin COM vtable is null".into());
            }
            let methods = &*methods;
            // Recycle on delete, fail early, suppress UI, and never follow linked items.
            check((methods.flags)(
                op.0,
                0x80000 | 0x100000 | 0x400 | 0x10 | 0x04 | 0x8000,
            ))?;
            check((methods.delete)(op.0, item.0, null_mut()))?;
            check((methods.perform)(op.0))?;
            let mut aborted = 0;
            check((methods.aborted)(op.0, &mut aborted))?;
            if aborted != 0 {
                return Err("Recycle bin operation was cancelled".into());
            }
        }
        Ok(())
    }
}
