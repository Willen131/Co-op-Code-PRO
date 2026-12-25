//! Windows std::process quoting and exclusive, short-lived file arguments.
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAX_WIN32_CMDLINE_UTF16_UNITS: usize = 30_000;

fn quoted_units(arg: &str) -> usize {
    let quoted = arg.is_empty() || arg.contains([' ', '\t', '"']);
    let mut units = if quoted { 2 } else { 0 };
    let mut slashes = 0;
    for unit in arg.encode_utf16() {
        units += 1;
        if unit == 34 {
            units += slashes + 1;
        }
        slashes = if unit == 92 { slashes + 1 } else { 0 };
    }
    units + if quoted { slashes } else { 0 }
}

/// Includes both quotes around argv[0], separators and the terminating NUL.
pub fn windows_command_line_utf16_units(program: &str, args: &[String]) -> usize {
    program.encode_utf16().count() + 3 + args.iter().map(|arg| quoted_units(arg) + 1).sum::<usize>()
}

use coop_process_guard::create_private_file as exclusive;

#[derive(Debug)]
pub struct TempArgFileGuard {
    path: PathBuf,
}

impl TempArgFileGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn create(dir: &Path, suffix: &str) -> io::Result<(Self, File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..128 {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("coop-claude-{}-{id}.{suffix}", std::process::id()));
            match exclusive(&path) {
                Ok(file) => return Ok((Self { path }, file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }
}

impl Drop for TempArgFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Debug)]
pub struct PreparedArgs {
    pub args: Vec<String>,
    pub files: Vec<TempArgFileGuard>,
}

pub fn prepare_windows_args(
    program: &str,
    mut args: Vec<String>,
    temp_dir: &Path,
) -> io::Result<PreparedArgs> {
    let mut files = Vec::new();
    if program.contains(['\0', '"']) || args.iter().any(|arg| arg.contains('\0')) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid command line",
        ));
    }
    if windows_command_line_utf16_units(program, &args) > MAX_WIN32_CMDLINE_UTF16_UNITS {
        let mut candidates = Vec::new();
        let mut i = 0;
        while i + 1 < args.len() {
            match args[i].as_str() {
                "--append-system-prompt" | "--system-prompt" | "--settings" => {
                    candidates.push((quoted_units(&args[i + 1]), i));
                    i += 2;
                }
                "--print" | "--verbose" | "--include-partial-messages" => i += 1,
                _ => i += 2,
            }
        }
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        for (_, i) in candidates {
            let settings = args[i] == "--settings";
            if settings && !args[i + 1].trim_start().starts_with('{') {
                continue;
            }
            let (guard, mut file) =
                TempArgFileGuard::create(temp_dir, if settings { "json" } else { "txt" })?;
            let result = file.write_all(args[i + 1].as_bytes());
            drop(file);
            result?;
            if !settings {
                args[i].push_str("-file");
            }
            args[i + 1] = guard
                .path()
                .to_str()
                .ok_or(io::ErrorKind::InvalidInput)?
                .to_owned();
            files.push(guard);
            if windows_command_line_utf16_units(program, &args) <= MAX_WIN32_CMDLINE_UTF16_UNITS {
                return Ok(PreparedArgs { args, files });
            }
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Claude command line exceeds Windows limit",
        ));
    }
    Ok(PreparedArgs { args, files })
}
