//! Encode Windows UTF-16 command lines, environment blocks, and PATH resolution.
//! Rejects embedded NULs and control characters in batch arguments.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    fn SearchPathW(
        path: *const u16,
        file_name: *const u16,
        extension: *const u16,
        buffer_len: u32,
        buffer: *mut u16,
        file_part: *mut *mut u16,
    ) -> u32;
}

pub(super) struct ResolvedEnv {
    pub(super) block: Option<Vec<u16>>,
    pub(super) path: Option<OsString>,
    pub(super) pathext: Option<OsString>,
}

pub(super) fn encode_wide_nul(text: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide = Vec::new();
    for unit in text.encode_wide() {
        if unit == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "embedded NUL in Windows process argument or path",
            ));
        }
        wide.push(unit);
    }
    wide.push(0);
    Ok(wide)
}

fn push_quoted_arg(out: &mut Vec<u16>, arg: &OsStr, force_quote: bool) -> io::Result<()> {
    let units: Vec<u16> = arg.encode_wide().collect();
    if units.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "embedded NUL in Windows command argument",
        ));
    }
    let needs_quote = force_quote
        || units.is_empty()
        || units
            .iter()
            .any(|&u| u == b' ' as u16 || u == b'\t' as u16 || u == b'"' as u16);
    if !needs_quote {
        out.extend_from_slice(&units);
        return Ok(());
    }
    out.push(b'"' as u16);
    let mut backslashes = 0usize;
    for &unit in &units {
        if unit == b'\\' as u16 {
            backslashes += 1;
        } else if unit == b'"' as u16 {
            out.resize(out.len() + backslashes * 2 + 1, b'\\' as u16);
            out.push(b'"' as u16);
            backslashes = 0;
        } else {
            out.resize(out.len() + backslashes, b'\\' as u16);
            backslashes = 0;
            out.push(unit);
        }
    }
    out.resize(out.len() + backslashes * 2, b'\\' as u16);
    out.push(b'"' as u16);
    Ok(())
}

// Win32 resolves trailing dots and spaces before looking up the executable.
// Apply that rule before deciding whether a command needs the batch encoder.
pub(super) fn normalized_program(program: &OsStr) -> OsString {
    let mut units: Vec<_> = program.encode_wide().collect();
    while matches!(units.last(), Some(0x20 | 0x2e)) {
        units.pop();
    }
    OsString::from_wide(&units)
}

pub(super) fn is_batch_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        let bytes = name.as_encoded_bytes();
        bytes.len() >= 4
            && [b".bat", b".cmd"]
                .iter()
                .any(|ext| bytes[bytes.len() - 4..].eq_ignore_ascii_case(*ext))
    })
}

pub(super) fn system_cmd() -> io::Result<PathBuf> {
    let mut buffer = [0; 32768];
    // SAFETY: the supplied length is the capacity of this writable UTF-16 buffer.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..len])).join("cmd.exe"))
}

pub(super) fn encode_batch_cmdline(batch: &Path, args: &[&OsStr]) -> io::Result<Vec<u16>> {
    let mut out: Vec<_> = "cmd.exe /d /s /v:off /c \"".encode_utf16().collect();
    for (index, arg) in std::iter::once(batch.as_os_str())
        .chain(args.iter().copied())
        .enumerate()
    {
        // CMD expands percent references inside double quotes and backslashes
        // cannot escape quotes. Never try to repair either case in shell text.
        if arg
            .encode_wide()
            .any(|u| matches!(u, 0..=31 | 34 | 37 | 127))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unrepresentable Windows batch argument or launcher path; use a native executable",
            ));
        }
        if index > 0 {
            out.push(u16::from(b' '));
        }
        out.push(u16::from(b'"'));
        out.extend(arg.encode_wide());
        out.push(u16::from(b'"'));
    }
    out.push(u16::from(b'"'));
    if out.len() > 8191 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows batch command too long",
        ));
    }
    out.push(0);
    Ok(out)
}

pub(super) fn encode_exe_cmdline(program: &OsStr, args: &[&OsStr]) -> io::Result<Vec<u16>> {
    let mut out = Vec::new();
    push_quoted_arg(&mut out, program, true)?;
    for &arg in args {
        out.push(b' ' as u16);
        push_quoted_arg(&mut out, arg, false)?;
    }
    out.push(0);
    Ok(out)
}

fn uppercase_wide_key(key: &OsStr) -> io::Result<Vec<u16>> {
    let mut out = Vec::new();
    for u in key.encode_wide() {
        if u == 0 || u == b'=' as u16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Windows environment variable name",
            ));
        }
        let upper = if (b'a' as u16..=b'z' as u16).contains(&u) {
            u - 32
        } else {
            u
        };
        out.push(upper);
    }
    Ok(out)
}

pub(super) fn build_env(
    command: &Command,
    env_clear: bool,
    node_path: Option<&OsStr>,
) -> io::Result<ResolvedEnv> {
    let custom: Vec<(&OsStr, Option<&OsStr>)> = command.get_envs().collect();
    if !env_clear && custom.is_empty() && node_path.is_none() {
        return Ok(ResolvedEnv {
            block: None,
            path: std::env::var_os("PATH"),
            pathext: std::env::var_os("PATHEXT"),
        });
    }
    let mut map: BTreeMap<Vec<u16>, (OsString, OsString)> = BTreeMap::new();
    if !env_clear {
        for (k, v) in std::env::vars_os() {
            if let Ok(key) = uppercase_wide_key(&k) {
                map.insert(key, (k, v));
            }
        }
    }
    for (k, v) in custom {
        let key = uppercase_wide_key(k)?;
        match v {
            Some(val) => {
                map.insert(key, (k.to_os_string(), val.to_os_string()));
            }
            None => {
                map.remove(&key);
            }
        }
    }
    if let Some(prefix) = node_path {
        let key = uppercase_wide_key(OsStr::new("NODE_PATH"))?;
        let mut value = prefix.to_owned();
        if let Some((_, prev)) = map.get(&key)
            && !prev.is_empty()
        {
            value.push(";");
            value.push(prev);
        }
        map.insert(key, ("NODE_PATH".into(), value));
    }
    let path_key = uppercase_wide_key(OsStr::new("PATH"))?;
    let pathext_key = uppercase_wide_key(OsStr::new("PATHEXT"))?;
    let path = map.get(&path_key).map(|(_, v)| v.clone());
    let pathext = map.get(&pathext_key).map(|(_, v)| v.clone());
    let mut block = Vec::new();
    for (k, v) in map.values() {
        block.extend(k.encode_wide());
        block.push(b'=' as u16);
        for u in v.encode_wide() {
            if u == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "embedded NUL in Windows environment value",
                ));
            }
            block.push(u);
        }
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(ResolvedEnv {
        block: Some(block),
        path,
        pathext,
    })
}

pub(super) fn search_path_win32(
    search_path: Option<&OsStr>,
    name: &OsStr,
    ext: Option<&OsStr>,
) -> Option<PathBuf> {
    let path_w = search_path.and_then(|p| encode_wide_nul(p).ok());
    let name_w = encode_wide_nul(name).ok()?;
    let ext_w = ext.and_then(|e| encode_wide_nul(e).ok());
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY: wide buffers are NUL-terminated and buf.len() matches buffer_len.
        let needed = unsafe {
            SearchPathW(
                path_w.as_ref().map_or(null(), Vec::as_ptr),
                name_w.as_ptr(),
                ext_w.as_ref().map_or(null(), Vec::as_ptr),
                buf.len() as u32,
                buf.as_mut_ptr(),
                null_mut(),
            )
        };
        if needed == 0 {
            return None;
        }
        if (needed as usize) < buf.len() {
            return Some(PathBuf::from(OsString::from_wide(&buf[..needed as usize])));
        }
        buf.resize(needed as usize + 1, 0);
    }
}

pub(super) fn resolve_program(
    program: &OsStr,
    env_path: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Option<PathBuf> {
    let raw = Path::new(program);
    let has_sep = program
        .encode_wide()
        .any(|u| u == b'\\' as u16 || u == b'/' as u16 || u == b':' as u16);
    let exts: Vec<OsString> = pathext
        .and_then(|v| v.to_str())
        .map(|s| {
            s.split(';')
                .filter(|e| !e.is_empty())
                .map(OsString::from)
                .collect()
        })
        .unwrap_or_else(|| {
            [".EXE", ".COM", ".BAT", ".CMD"]
                .map(OsString::from)
                .to_vec()
        });
    if has_sep {
        if raw.is_file() {
            return Some(raw.to_path_buf());
        }
        if raw.extension().is_none() {
            for ext in &exts {
                let mut candidate = program.to_os_string();
                candidate.push(ext);
                let p = PathBuf::from(&candidate);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        return None;
    }
    if raw.extension().is_some() {
        return search_path_win32(env_path, program, None)
            .or_else(|| search_path_win32(None, program, None));
    }
    for ext in &exts {
        if let Some(found) = search_path_win32(env_path, program, Some(ext)) {
            return Some(found);
        }
    }
    search_path_win32(None, program, Some(OsStr::new(".exe")))
}
