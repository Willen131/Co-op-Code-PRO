//! Rolling buffered desktop.log writer, panic hook, Win32 MessageBoxW fatal dialog & CLI console attach
//! Max 5 MiB x 3 log files; never panics inside logging/crash path; dialogs suppressed in headless/test/COOP_NO_DIALOGS

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use tracing_subscriber::fmt::writer::MakeWriterExt as _;

pub const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
pub const MAX_LOG_FILES: usize = 3;
const BUF_CAPACITY: usize = 16 * 1024;
const MAX_DIALOG_CHARS: usize = 1_500;

static ACTIVE_WRITER: OnceLock<RollingLogWriter> = OnceLock::new();
static FATAL_DIALOG_SHOWN: AtomicBool = AtomicBool::new(false);

struct RollingState {
    path: PathBuf,
    max_bytes: u64,
    max_files: usize,
    written: u64,
    writer: Option<BufWriter<File>>,
}

impl RollingState {
    fn open_or_create(&mut self) -> io::Result<&mut BufWriter<File>> {
        if self.writer.is_none() {
            if let Some(parent) = self.path.parent() {
                fs::create_dir_all(parent)?;
            }
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.written = file.metadata().map(|m| m.len()).unwrap_or(0);
            self.writer = Some(BufWriter::with_capacity(BUF_CAPACITY, file));
        }
        self.writer
            .as_mut()
            .ok_or_else(|| io::Error::other("log writer unavailable"))
    }

    fn rotate(&mut self) -> io::Result<()> {
        if let Some(mut w) = self.writer.take() {
            let _ = w.flush();
        }
        if self.max_files <= 1 {
            let _ = fs::remove_file(&self.path);
            self.written = 0;
            return Ok(());
        }
        let oldest = rotated_path(&self.path, self.max_files - 1);
        let _ = fs::remove_file(&oldest);
        for idx in (1..self.max_files - 1).rev() {
            let src = rotated_path(&self.path, idx);
            let dst = rotated_path(&self.path, idx + 1);
            if src.exists() {
                let _ = fs::rename(&src, &dst);
            }
        }
        if self.path.exists() {
            let first = rotated_path(&self.path, 1);
            if fs::rename(&self.path, &first).is_err() {
                let _ = OpenOptions::new().write(true).truncate(true).open(&self.path);
            }
        }
        self.written = 0;
        Ok(())
    }

    fn write_bytes(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written.saturating_add(buf.len() as u64) > self.max_bytes && self.written > 0 {
            self.rotate()?;
        }
        let next_written = self.written.saturating_add(buf.len() as u64);
        let should_flush =
            buf.contains(&b'\n') && (next_written % 4096 < buf.len() as u64 || buf.len() >= 256);
        let writer = self.open_or_create()?;
        writer.write_all(buf)?;
        if should_flush {
            let _ = writer.flush();
        }
        self.written = next_written;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(writer) = self.writer.as_mut() {
            writer.flush()?;
        }
        Ok(())
    }
}

fn rotated_path(base: &Path, index: usize) -> PathBuf {
    let mut name = base.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

#[derive(Clone)]
pub struct RollingLogWriter {
    inner: Arc<Mutex<RollingState>>,
}

impl RollingLogWriter {
    pub fn new(path: PathBuf, max_bytes: u64, max_files: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RollingState {
                path,
                max_bytes: max_bytes.max(1024),
                max_files: max_files.max(1),
                written: 0,
                writer: None,
            })),
        }
    }

    pub fn flush_all(&self) {
        let _ = self.inner.lock().flush();
    }
}

impl Write for RollingLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.lock().write_bytes(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.lock().flush()
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for RollingLogWriter {
    type Writer = RollingLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

pub fn desktop_log_path(home_dir: &Path) -> PathBuf {
    home_dir.join("logs").join("desktop.log")
}

pub fn init_logging(home_dir: &Path) -> PathBuf {
    let log_path = desktop_log_path(home_dir);
    let writer = RollingLogWriter::new(log_path.clone(), MAX_LOG_BYTES, MAX_LOG_FILES);
    let _ = ACTIVE_WRITER.set(writer.clone());
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(std::io::stderr.and(writer))
        .try_init();
    log_path
}

pub fn flush_logs() {
    if let Some(writer) = ACTIVE_WRITER.get() {
        writer.flush_all();
    }
}

pub fn should_show_dialogs(headless_window: bool, exit_after_ms: Option<u64>) -> bool {
    if headless_window || exit_after_ms.is_some() || cfg!(test) {
        return false;
    }
    let no_dialogs = std::env::var("COOP_NO_DIALOGS")
        .or_else(|_| std::env::var("COOP_NO_DIALOG"))
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    !no_dialogs
}

pub fn install_panic_hook(log_path: PathBuf, _interactive: bool) {
    static IN_HOOK: AtomicBool = AtomicBool::new(false);
    let crash_path = log_path.with_file_name("crash-last.txt");
    std::panic::set_hook(Box::new(move |info| {
        if IN_HOOK.swap(true, Ordering::AcqRel) {
            return;
        }
        let line = info.location().map_or(0, |location| location.line());
        let file = info.location()
            .and_then(|location| Path::new(location.file()).file_name())
            .and_then(|name| name.to_str())
            .unwrap_or("unknown");
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let entry = format!("[PANIC ts={ts} pid={}] {file}:{line}\n", std::process::id());
        if let Some(writer) = ACTIVE_WRITER.get()
            && let Some(mut state) = writer.inner.try_lock()
        {
            let _ = state.flush();
        }
        append_raw_line(&log_path, &entry);
        append_raw_line(&crash_path, &entry);
        IN_HOOK.store(false, Ordering::Release);
    }));
}

pub fn report_fatal_error(
    title: &str,
    summary: &str,
    details: Option<&str>,
    log_path: &Path,
    interactive: bool,
) {
    tracing::error!(title, summary, details = details.unwrap_or(""), log = %log_path.display(), "fatal desktop error");
    let line = format!(
        "[FATAL pid={}] {title}: {summary}{}\n",
        std::process::id(),
        details.map_or_else(String::new, |d| format!(" ({d})"))
    );
    append_raw_line(log_path, &line);
    flush_logs();
    if interactive && !FATAL_DIALOG_SHOWN.swap(true, Ordering::AcqRel) {
        show_native_error_dialog(title, summary, details, log_path);
    }
}

fn append_raw_line(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(text.as_bytes());
        let _ = file.flush();
    }
}

fn show_native_error_dialog(title: &str, summary: &str, details: Option<&str>, log_path: &Path) {
    let mut body = String::from(summary);
    if let Some(detail) = details.map(str::trim).filter(|d| !d.is_empty()) {
        body.push_str("\n\nDetails:\n");
        body.push_str(detail);
    }
    let footer = format!("\n\nDiagnostic log:\n{}", log_path.display());
    let budget = MAX_DIALOG_CHARS.saturating_sub(footer.chars().count());
    let mut truncated = if body.chars().count() > budget {
        // Preserve the failure and stage at the front and the most recent log at the end.
        let usable = budget.saturating_sub(3);
        let head: String = body.chars().take(usable / 2).collect();
        let tail: Vec<_> = body.chars().rev().take(usable - usable / 2).collect();
        format!("{head}\n…\n{}", tail.into_iter().rev().collect::<String>())
    } else {
        body
    };
    truncated.extend(footer.chars().take(MAX_DIALOG_CHARS));
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt as _;
        const MB_OK_ERROR_TOPMOST: u32 = 0x0000_0010 | 0x0000_2000 | 0x0001_0000 | 0x0004_0000;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBoxW(hwnd: *mut c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
        }
        let text_w: Vec<u16> = std::ffi::OsStr::new(&truncated).encode_wide().chain([0]).collect();
        let cap_w: Vec<u16> = std::ffi::OsStr::new(title).encode_wide().chain([0]).collect();
        // SAFETY: both strings are NUL-terminated UTF-16 slices alive for the duration of MessageBoxW.
        unsafe {
            let _ = MessageBoxW(std::ptr::null_mut(), text_w.as_ptr(), cap_w.as_ptr(), MB_OK_ERROR_TOPMOST);
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("[{title}] {truncated}");
    }
}

/// Attaches the parent terminal console on Windows ONLY for CLI query/utility commands.
/// Never call this for `RunHost` so double-clicking launches with zero black console flash.
pub fn attach_parent_console_for_cli() {
    #[cfg(windows)]
    {
        const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AttachConsole(process_id: u32) -> i32;
        }
        // SAFETY: best-effort attach to parent terminal when invoked from CLI.
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// Strips remote-debugging tokens from ambient `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` so
/// external env injection cannot open auxiliary CDP TCP ports (Port-0 compliance).
pub fn sanitize_webview2_env() {
    const KEY: &str = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";
    let Ok(raw) = std::env::var(KEY) else {
        return;
    };
    let filtered = filter_browser_debug_args(&raw);
    if filtered != raw {
        // SAFETY: called once at startup on the main thread before spawning worker threads or WebView2.
        unsafe {
            if filtered.is_empty() {
                std::env::remove_var(KEY);
            } else {
                std::env::set_var(KEY, filtered);
            }
        }
    }
}

pub fn filter_browser_debug_args(raw: &str) -> String {
    let mut kept = Vec::new();
    let mut skip_next = false;
    for token in raw.split_whitespace() {
        if skip_next {
            skip_next = false;
            continue;
        }
        let lower = token.to_ascii_lowercase();
        if lower == "--remote-debugging-port" || lower == "--remote-allow-origins" {
            skip_next = true;
            continue;
        }
        if lower.starts_with("--remote-debugging-port=") || lower.starts_with("--remote-allow-origins=") {
            continue;
        }
        kept.push(token);
    }
    kept.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_log_rotates_and_caps_at_max_files() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("coop-diag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("desktop.log");
        let mut writer = RollingLogWriter::new(path.clone(), 1024, 3);
        let line = vec![b'A'; 400];
        for _ in 0..10 {
            writer.write_all(&line)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        assert!(path.is_file());
        assert!(rotated_path(&path, 1).is_file());
        assert!(rotated_path(&path, 2).is_file());
        assert!(!rotated_path(&path, 3).exists());
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn browser_debug_arg_filter_strips_cdp_flags_only() {
        let cleaned = filter_browser_debug_args(
            "--disable-gpu --remote-debugging-port=9222 --lang=en --remote-debugging-port 9333 --remote-allow-origins=*",
        );
        assert_eq!(cleaned, "--disable-gpu --lang=en");
        assert!(!should_show_dialogs(true, None));
        assert!(!should_show_dialogs(false, Some(100)));
    }
}
