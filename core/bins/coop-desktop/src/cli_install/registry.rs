//! Read the unexpanded HKCU Path, retaining REG_SZ vs REG_EXPAND_SZ.

use super::{PathStore, UserPath};
use std::{ffi::c_void, ptr};

pub(super) struct Registry;

const HKCU: *mut c_void = 0x80000001u32 as i32 as isize as *mut c_void;
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const RRF_NOEXPAND: u32 = 0x10000000;
const RRF_RT_REG_SZ: u32 = 2;
const RRF_RT_REG_EXPAND_SZ: u32 = 4;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegGetValueW(
        key: *mut c_void,
        subkey: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> i32;
    fn RegSetKeyValueW(
        key: *mut c_void,
        subkey: *const u16,
        value: *const u16,
        kind: u32,
        data: *const c_void,
        size: u32,
    ) -> i32;
}
#[link(name = "user32")]
unsafe extern "system" {
    fn SendMessageTimeoutW(
        window: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
        flags: u32,
        timeout: u32,
        result: *mut usize,
    ) -> isize;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

impl PathStore for Registry {
    fn read(&self) -> Result<UserPath, String> {
        let mut buf = vec![0u16; 32768];
        let mut bytes = (buf.len() * 2) as u32;
        let mut kind = 0;
        // SAFETY: Buffer capacity is in bytes. Both UTF-16 names live through the call.
        let status = unsafe {
            RegGetValueW(
                HKCU,
                wide("Environment").as_ptr(),
                wide("Path").as_ptr(),
                RRF_NOEXPAND | RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                &mut kind,
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status == 2 {
            return Ok(UserPath {
                raw: String::new(),
                kind: 0,
            });
        }
        if status != 0 || !matches!(kind, REG_SZ | REG_EXPAND_SZ) || !bytes.is_multiple_of(2) || bytes < 2 {
            return Err(format!(
                "Could not read your PATH (Windows error {status}). It was left unchanged."
            ));
        }
        let raw = buf
            .get(..(bytes / 2) as usize)
            .and_then(|s| s.strip_suffix(&[0]))
            .filter(|s| !s.contains(&0))
            .and_then(|s| String::from_utf16(s).ok())
            .ok_or("Invalid user PATH encoding. It was left unchanged.")?;
        Ok(UserPath { raw, kind })
    }

    fn replace(&mut self, before: &UserPath, raw: &str) -> Result<(), String> {
        let data = wide(raw);
        if data.len() > 32767 {
            return Err("The updated user PATH would be too long.".into());
        }
        let kind = if before.kind == 0 {
            REG_EXPAND_SZ
        } else {
            before.kind
        };
        let environment = wide("Environment");
        if self.read()? != *before {
            return Err("Your PATH changed during installation. Please retry.".into());
        }
        // SAFETY: All strings are terminated UTF-16 and the byte count includes the terminator.
        let status = unsafe {
            RegSetKeyValueW(
                HKCU,
                environment.as_ptr(),
                wide("Path").as_ptr(),
                kind,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        if status != 0 {
            return Err(format!(
                "Could not update your PATH (Windows error {status})."
            ));
        }
        // SAFETY: WM_SETTINGCHANGE synchronously borrows the UTF-16 name. PATH is already committed.
        let sent = unsafe {
            SendMessageTimeoutW(
                0xffff as *mut c_void,
                0x1a,
                0,
                environment.as_ptr() as isize,
                2,
                5000,
                ptr::null_mut(),
            )
        };
        if sent == 0 {
            tracing::warn!("User PATH saved but Windows did not confirm the environment broadcast");
        }
        Ok(())
    }
}
