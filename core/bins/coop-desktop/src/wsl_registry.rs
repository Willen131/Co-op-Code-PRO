//! Read installation metadata without launching wsl.exe or starting the WSL service.
use crate::remote_push::{WslDistroInfo, WslDistroState};
use std::ffi::c_void;
use std::ptr::{null, null_mut};

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegOpenKeyExW(
        root: isize,
        subkey: *const u16,
        options: u32,
        access: u32,
        key: *mut isize,
    ) -> i32;
    fn RegCloseKey(key: isize) -> i32;
    fn RegEnumKeyExW(
        key: isize,
        index: u32,
        name: *mut u16,
        len: *mut u32,
        reserved: *mut u32,
        class: *mut u16,
        class_len: *mut u32,
        last_write: *mut c_void,
    ) -> i32;
    fn RegGetValueW(
        key: *mut c_void,
        subkey: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> i32;
}

struct Key(isize);
impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: Key owns exactly one successful RegOpenKeyExW result.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

impl Key {
    fn text(&self, sub: Option<&[u16]>, field: &str) -> Option<String> {
        const RRF_RT_REG_SZ: u32 = 2;
        let mut buf = [0u16; 256];
        let mut bytes = size_of_val(&buf) as u32;
        // SAFETY: Names are NUL-terminated and the byte count matches the output buffer.
        let status = unsafe {
            RegGetValueW(
                self.0 as *mut _,
                sub.map_or(null(), <[u16]>::as_ptr),
                wide(field).as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != 0 || !bytes.is_multiple_of(2) {
            return None;
        }
        String::from_utf16(buf.get(..(bytes / 2) as usize)?.strip_suffix(&[0])?).ok()
    }

    fn version(&self, sub: &[u16]) -> Option<u8> {
        const RRF_RT_REG_DWORD: u32 = 16;
        let mut version = 0u32;
        let mut bytes = 4;
        // SAFETY: sub is a NUL-terminated registry key, output holds one DWORD.
        let status = unsafe {
            RegGetValueW(
                self.0 as *mut _,
                sub.as_ptr(),
                wide("Version").as_ptr(),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&raw mut version).cast(),
                &mut bytes,
            )
        };
        (status == 0 && bytes == 4 && matches!(version, 1 | 2)).then_some(version as u8)
    }
}

pub(super) fn installed() -> Vec<WslDistroInfo> {
    const HKCU: isize = 0x8000_0001u32 as i32 as isize;
    const KEY_READ: u32 = 0x0002_0019;
    let path = wide(r"Software\Microsoft\Windows\CurrentVersion\Lxss");
    let mut handle = 0;
    // SAFETY: read-only HKCU access, live name and handle output.
    if unsafe { RegOpenKeyExW(HKCU, path.as_ptr(), 0, KEY_READ, &mut handle) } != 0 {
        return Vec::new();
    }
    let key = Key(handle);
    let default = key.text(None, "DefaultDistribution");
    let mut distros = Vec::new();
    for index in 0..256 {
        let mut sub = [0u16; 256];
        let mut len = sub.len() as u32;
        // SAFETY: RegEnumKeyExW bounds the output in UTF-16 units including NUL.
        if unsafe {
            RegEnumKeyExW(
                handle,
                index,
                sub.as_mut_ptr(),
                &mut len,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        } != 0
        {
            break;
        }
        let Some(name) = key
            .text(Some(&sub), "DistributionName")
            .filter(|s| super::valid_name(s))
        else {
            continue;
        };
        let Some(version) = key.version(&sub) else {
            continue;
        };
        let id = String::from_utf16_lossy(&sub[..len as usize]);
        distros.push(WslDistroInfo {
            name,
            version,
            state: WslDistroState::Unknown(String::new()),
            is_default: default
                .as_ref()
                .is_some_and(|s| s.eq_ignore_ascii_case(&id)),
        });
    }
    distros
}
