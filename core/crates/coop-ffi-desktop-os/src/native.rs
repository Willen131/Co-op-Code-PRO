use crate::{
    CaptureRect, CapturedWindow, DesktopOsError, LinuxCaptureBackend, SnapShotCaptureContract,
    TitlebarAppearance, UiaAccessibilityPayload, WindowMetadata,
};
use std::{
    ffi::c_void,
    num::{NonZeroU32, NonZeroUsize},
    time::Duration,
};

type Result<T> = std::result::Result<T, DesktopOsError>;

#[repr(C)]
#[derive(Default)]
pub(super) struct Buffer {
    data: *mut u8,
    size: usize,
}

impl Buffer {
    pub(super) fn bytes(&self) -> &[u8] {
        if self.size == 0 || self.data.is_null() {
            return &[];
        }
        // Only the native allocator populates this slot. Drop owns the matching free.
        unsafe { std::slice::from_raw_parts(self.data, self.size) }
    }

    #[cfg(test)]
    pub(super) fn from_raw_for_test(data: *mut u8, size: usize) -> Self {
        Self { data, size }
    }

    fn text(&self) -> Result<String> {
        std::str::from_utf8(self.bytes())
            .map(str::to_owned)
            .map_err(|_| DesktopOsError::NativeFailure("invalid UTF-8"))
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe {
            coop_capture_buffer_free(self);
        }
    }
}

#[repr(C)]
struct Metadata {
    hwnd: usize,
    pid: u32,
    bounds: CaptureRect,
    width: u32,
    height: u32,
    title: Buffer,
}

#[repr(C)]
struct Metrics {
    height: u32,
    width: u32,
    background: u32,
    symbols: u32,
}

impl From<TitlebarAppearance> for Metrics {
    fn from(value: TitlebarAppearance) -> Self {
        Self {
            height: value.height_dip(),
            width: value.caption_buttons_width_dip.get(),
            background: value.bg_argb,
            symbols: value.symbol_rgb(),
        }
    }
}

unsafe extern "C" {
    fn coop_capture_fit_size(w: u32, h: u32, width: *mut u32, height: *mut u32) -> i32;
    fn coop_titlebar_attach_subclass(hwnd: *mut c_void, metrics: *const Metrics) -> i32;
    fn coop_titlebar_update_metrics(hwnd: *mut c_void, metrics: *const Metrics) -> i32;
    fn coop_titlebar_set_zoom(hwnd: *mut c_void, zoom: f64) -> i32;
    fn coop_titlebar_set_controls(hwnd: *mut c_void, controls: *const CaptureRect, n: usize)
    -> i32;
    fn coop_titlebar_detach_subclass(hwnd: *mut c_void) -> i32;
    fn coop_capture_foreground_window(
        backend: LinuxCaptureBackend,
        meta: *mut Metadata,
        png: *mut Buffer,
    ) -> i32;
    fn coop_capture_window(hwnd: usize, meta: *mut Metadata, png: *mut Buffer) -> i32;
    fn coop_uia_extract_tree(
        meta: *const Metadata,
        json: *mut Buffer,
        nodes: *mut u32,
        truncated: *mut u8,
    ) -> i32;
    fn coop_capture_buffer_free(buffer: *mut Buffer) -> i32;
    fn coop_detect_linux_backend(backend: *mut LinuxCaptureBackend) -> i32;
    fn coop_modifier_pair_down(pair: u32, down: *mut u8) -> i32;
}

pub(super) fn check(code: i32, name: &'static str) -> Result<()> {
    Err(match code {
        0 => return Ok(()),
        1 => DesktopOsError::InvalidArgument(name),
        3 => DesktopOsError::PlatformUnsupported {
            capability: name.to_owned(),
        },
        4 => DesktopOsError::PermissionDenied,
        5 => DesktopOsError::WindowChanged,
        6 => DesktopOsError::Timeout,
        7 => DesktopOsError::Cancelled,
        _ => DesktopOsError::NativeFailure(name),
    })
}

pub(super) fn fit(bounds: CaptureRect) -> Result<(u32, u32)> {
    let (mut width, mut height) = (0, 0);
    check(
        unsafe { coop_capture_fit_size(bounds.width, bounds.height, &mut width, &mut height) },
        "capture dimensions",
    )?;
    Ok((width, height))
}

/// The borrowed HWND must belong to this UI thread. The raw handle keeps the guard !Send + !Sync.
#[must_use]
pub struct TitlebarSubclassGuard {
    hwnd: *mut c_void,
}

impl TitlebarSubclassGuard {
    pub fn attach(hwnd: NonZeroUsize, appearance: TitlebarAppearance) -> Result<Self> {
        let hwnd = hwnd.get() as *mut c_void;
        check(
            unsafe { coop_titlebar_attach_subclass(hwnd, &appearance.into()) },
            "titlebar",
        )?;
        Ok(Self { hwnd })
    }

    pub fn update_metrics(&mut self, appearance: TitlebarAppearance) -> Result<()> {
        check(
            unsafe { coop_titlebar_update_metrics(self.hwnd, &appearance.into()) },
            "titlebar",
        )
    }

    pub fn set_zoom(&mut self, zoom: f64) -> Result<()> {
        if !zoom.is_finite() || zoom <= 0.0 {
            return Err(DesktopOsError::InvalidArgument("titlebar zoom"));
        }
        check(
            unsafe { coop_titlebar_set_zoom(self.hwnd, zoom) },
            "titlebar zoom",
        )
    }

    /// Interactive controls inside the drag strip, in client-relative DIPs.
    pub fn set_controls(&mut self, controls: &[CaptureRect]) -> Result<()> {
        check(
            unsafe { coop_titlebar_set_controls(self.hwnd, controls.as_ptr(), controls.len()) },
            "titlebar controls",
        )
    }
}

impl Drop for TitlebarSubclassGuard {
    fn drop(&mut self) {
        unsafe {
            coop_titlebar_detach_subclass(self.hwnd);
        }
    }
}

#[derive(Default)]
pub struct DesktopCaptureEngine;

impl DesktopCaptureEngine {
    pub fn detect_linux_backend(&self) -> Result<LinuxCaptureBackend> {
        let mut backend = LinuxCaptureBackend::Auto;
        check(
            unsafe { coop_detect_linux_backend(&mut backend) },
            "Linux session",
        )?;
        Ok(backend)
    }

    pub fn capture_window(&self, hwnd: NonZeroUsize) -> Result<CapturedWindow> {
        Self::capture(Some(hwnd), LinuxCaptureBackend::Auto)
    }

    fn capture(hwnd: Option<NonZeroUsize>, backend: LinuxCaptureBackend) -> Result<CapturedWindow> {
        // All fields are integers or nullable native buffer pointers.
        let mut meta: Metadata = unsafe { std::mem::zeroed() };
        let mut png = Buffer::default();
        let code = unsafe {
            match hwnd {
                Some(id) => coop_capture_window(id.get(), &mut meta, &mut png),
                None => coop_capture_foreground_window(backend, &mut meta, &mut png),
            }
        };
        check(code, "window capture")?;
        Ok(CapturedWindow {
            window: WindowMetadata {
                window_id: NonZeroUsize::new(meta.hwnd),
                process_id: NonZeroU32::new(meta.pid),
                bounds: meta.bounds,
                title: meta.title.text()?,
                image_width: meta.width,
                image_height: meta.height,
            },
            png: png.bytes().to_vec(),
        })
    }
}

impl SnapShotCaptureContract for DesktopCaptureEngine {
    fn capture_foreground_window(&self, backend: LinuxCaptureBackend) -> Result<CapturedWindow> {
        Self::capture(None, backend)
    }

    /// Blocking call. Use a worker so the UI thread can answer provider messages.
    fn uia_extract_tree(&self, window: &WindowMetadata) -> Result<UiaAccessibilityPayload> {
        let meta = Metadata {
            hwnd: window.window_id.ok_or(DesktopOsError::WindowChanged)?.get(),
            pid: window
                .process_id
                .ok_or(DesktopOsError::WindowChanged)?
                .get(),
            bounds: window.bounds,
            width: window.image_width,
            height: window.image_height,
            title: Buffer::default(),
        };
        let mut json = Buffer::default();
        let (mut nodes, mut truncated) = (0, 0);
        check(
            unsafe { coop_uia_extract_tree(&meta, &mut json, &mut nodes, &mut truncated) },
            "UIA",
        )?;
        UiaAccessibilityPayload::new(json.text()?, nodes, truncated != 0)
    }
}

#[derive(Default, Clone, Copy)]
#[repr(u32)]
pub enum ModifierPair {
    #[default]
    Shift,
    Control,
    Alt,
    Meta,
}

#[derive(Default)]
pub struct ModifierPairDetector {
    pair: ModifierPair,
    active: bool,
}

impl ModifierPairDetector {
    pub const POLL_INTERVAL: Duration = Duration::from_millis(50);

    pub fn new(pair: ModifierPair) -> Self {
        Self {
            pair,
            active: false,
        }
    }

    pub fn poll(&mut self) -> Result<bool> {
        let mut down = 0;
        check(
            unsafe { coop_modifier_pair_down(self.pair as u32, &mut down) },
            "modifier pair",
        )?;
        Ok(self.sample(down != 0))
    }

    pub(super) fn sample(&mut self, down: bool) -> bool {
        let edge = down && !self.active;
        self.active = down;
        edge
    }
}
