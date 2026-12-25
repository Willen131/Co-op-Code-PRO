//! @layer L3
//! @purpose DXGI LUID, CPU `OnPaint` `shmHandle` RAII fallback, and anti-tearing frame-generation geometry guard
//! @invariants Acquires RAII ownership of `sharedHandle`/`shmHandle`/Linux `ancillary_fds` before stale/resize discard; zero `unwrap()`/`expect()`
//! @public-surface DxgiAdapterLuid, RenderFallbackMode, OwnedShmHandle, OwnedAncillaryFds, SoftwareFrameBacking, OsrFrameGeometry, set_render_mode_cdp_payload, parse_win32_handle, expected_scale_factor_milli

use serde_json::{Value, json};

use crate::PreviewError;
use crate::underlay::{
    CefGpuSurfaceFrame, CompositionHost, DmaBufPlaneMetadata, OwnedDxgiHandle, Presentation,
    SurfaceLease,
};

#[cfg(windows)]
unsafe extern "system" {
    fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
}

/// Win32 `DXGI_ADAPTER_LUID` (`LowPart: u32`, `HighPart: i32`) pinned between host and CEF sidecar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct DxgiAdapterLuid {
    pub low_part: u32,
    pub high_part: i32,
}

impl DxgiAdapterLuid {
    pub const fn new(low_part: u32, high_part: i32) -> Self {
        Self { low_part, high_part }
    }

    pub const fn is_zero(self) -> bool {
        self.low_part == 0 && self.high_part == 0
    }

    pub fn to_cli_arg(self) -> String {
        format!("{}:{}", self.low_part, self.high_part)
    }

    pub fn from_cli_arg(raw: &str) -> Option<Self> {
        let (low_s, high_s) = raw.trim().split_once(':')?;
        let low_part = parse_u32_radix(low_s.trim())?;
        let high_part = parse_i32_radix(high_s.trim())?;
        Some(Self { low_part, high_part })
    }

    pub fn from_params_json(params: &Value) -> Option<Self> {
        if let Some(obj) = params.get("adapterLuid").and_then(Value::as_object) {
            let low = obj.get("lowPart").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok())?;
            let high = obj.get("highPart").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok())?;
            return Some(Self::new(low, high));
        }
        let low = params.get("luidLow").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok())?;
        let high = params.get("luidHigh").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok())?;
        Some(Self::new(low, high))
    }
}

fn parse_u32_radix(s: &str) -> Option<u32> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u32>().ok()
    }
}

fn parse_i32_radix(s: &str) -> Option<i32> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i32::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<i32>().ok()
    }
}

pub use coop_preview_protocol::cdp_transport::parse_win32_handle;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RenderFallbackMode {
    #[default]
    HardwareDxgi,
    SoftwareShm,
}

/// Builds the CDP pipe notification telling `coop-cef-sidecar` to switch GPU/CPU OSR render mode.
pub fn set_render_mode_cdp_payload(mode: RenderFallbackMode) -> Value {
    let wire = match mode {
        RenderFallbackMode::HardwareDxgi => "hardware",
        RenderFallbackMode::SoftwareShm => "software",
    };
    json!({
        "method": "Coop.setRenderMode",
        "params": { "mode": wire }
    })
}

/// RAII wrapper for a duplicated Win32 file-mapping `HANDLE` (`shmHandle`) backing CPU `OnPaint`.
#[derive(Debug)]
pub struct OwnedShmHandle {
    raw: u64,
    close_on_drop: bool,
}

impl OwnedShmHandle {
    pub const fn new(raw: u64, close_on_drop: bool) -> Self {
        Self { raw, close_on_drop }
    }

    pub const fn raw(&self) -> u64 {
        self.raw
    }

    pub const fn close_on_drop(&self) -> bool {
        self.close_on_drop
    }
}

impl Drop for OwnedShmHandle {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.close_on_drop && self.raw != 0 && self.raw != u64::MAX {
            let ptr = self.raw as usize as *mut core::ffi::c_void;
            // SAFETY: `ptr` is a process-duplicated Win32 file-mapping HANDLE owned by this frame.
            let _ = unsafe { CloseHandle(ptr) };
        }
        #[cfg(not(windows))]
        let _ = self.close_on_drop;
    }
}

/// RAII guard for Linux `SCM_RIGHTS` DMA-BUF ancillary file descriptors.
/// Closes every valid fd (`>= 0`) on `Drop` when `close_on_drop` is set, preventing FD leaks on
/// stale `layoutRevision` early returns, dimension mismatches, or validation failures.
#[derive(Debug)]
pub struct OwnedAncillaryFds {
    fds: Vec<i32>,
    close_on_drop: bool,
}

impl OwnedAncillaryFds {
    pub fn new(fds: Vec<i32>, close_on_drop: bool) -> Self {
        Self { fds, close_on_drop }
    }

    pub fn from_received(received: crate::dmabuf_scm::ReceivedDmaBufFds) -> Self {
        Self {
            fds: received.into_raw_fds(),
            close_on_drop: true,
        }
    }

    pub fn borrowed(fds: &[i32]) -> Self {
        Self {
            fds: fds.to_vec(),
            close_on_drop: false,
        }
    }

    pub fn as_slice(&self) -> &[i32] {
        &self.fds
    }

    pub fn close_on_drop(&self) -> bool {
        self.close_on_drop
    }
}

#[cfg(test)]
std::thread_local! {
    static TEST_DROPPED_ANCILLARY_FDS: std::cell::RefCell<Vec<i32>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn take_test_dropped_ancillary_fds() -> Vec<i32> {
    TEST_DROPPED_ANCILLARY_FDS.with(|slot| std::mem::take(&mut *slot.borrow_mut()))
}

impl Drop for OwnedAncillaryFds {
    fn drop(&mut self) {
        if !self.close_on_drop {
            return;
        }
        for &fd in &self.fds {
            if fd >= 0 {
                #[cfg(test)]
                TEST_DROPPED_ANCILLARY_FDS.with(|slot| slot.borrow_mut().push(fd));
                crate::dmabuf_scm::close_linux_fd(fd);
            }
        }
    }
}

#[derive(Debug)]
pub enum SoftwareFrameBacking {
    SharedMemory {
        handle: OwnedShmHandle,
        stride: u32,
        byte_length: usize,
    },
    InlineBgraBase64 {
        data: String,
        stride: u32,
        byte_length: usize,
    },
}

/// Physical frame metadata sent on `Coop.osrSurfaceFrame` for anti-tearing & HiDPI gating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OsrFrameGeometry {
    pub generation: u64,
    pub layout_revision: u64,
    pub pixel_width: Option<u32>,
    pub pixel_height: Option<u32>,
    pub scale_factor_milli: Option<u32>,
    pub adapter_luid: Option<DxgiAdapterLuid>,
}

pub fn expected_scale_factor_milli(dpr: f64) -> u32 {
    if !dpr.is_finite() || dpr <= 0.0 {
        return 0;
    }
    (dpr * 1000.0).round().clamp(1.0, u32::MAX as f64) as u32
}

impl OsrFrameGeometry {
    pub fn matches_lease(&self, lease: &SurfaceLease) -> bool {
        if self.generation != lease.generation || self.layout_revision != lease.layout_revision {
            return false;
        }
        if let Some(w) = self.pixel_width
            && (w == 0 || i32::try_from(w).ok() != Some(lease.slot_rect.width))
        {
            return false;
        }
        if let Some(h) = self.pixel_height
            && (h == 0 || i32::try_from(h).ok() != Some(lease.slot_rect.height))
        {
            return false;
        }
        if let Some(milli) = self.scale_factor_milli {
            let expected = expected_scale_factor_milli(lease.dpr);
            if milli == 0 || expected == 0 || milli.abs_diff(expected) > 2 {
                return false;
            }
        }
        true
    }
}

fn invalid_layout() -> PreviewError {
    PreviewError::Compositor {
        reason: String::from("invalid or stale surface layout"),
    }
}

fn parse_optional_u32(params: &Value, keys: &[&str]) -> Option<u32> {
    for &key in keys {
        if let Some(v) = params.get(key) {
            return v.as_u64().and_then(|n| u32::try_from(n).ok());
        }
    }
    None
}

fn parse_scale_factor_milli(params: &Value) -> Option<u32> {
    if let Some(v) = params.get("scaleFactorMilli") {
        return v.as_u64().and_then(|n| u32::try_from(n).ok());
    }
    params
        .get("scaleFactor")
        .and_then(Value::as_f64)
        .map(expected_scale_factor_milli)
}

fn parse_u64_field(params: &Value, key: &str) -> Option<u64> {
    let val = params.get(key)?;
    if let Some(n) = val.as_u64() {
        return Some(n);
    }
    let s = val.as_str()?.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

fn should_close_handle(params: &Value, close_duplicated: bool) -> bool {
    let is_synthetic = params.get("synthetic").and_then(Value::as_bool).unwrap_or(false);
    let is_duplicated = params.get("duplicated").and_then(Value::as_bool).unwrap_or(!is_synthetic);
    close_duplicated && !is_synthetic && is_duplicated
}

pub(crate) fn ingest_cef_surface_frame_with_fds_impl<H: CompositionHost>(
    host: &mut H,
    current: Option<&Presentation>,
    last: Option<(u64, u64)>,
    event_json: &Value,
    close_duplicated_dxgi_handle: bool,
    ancillary_fds: OwnedAncillaryFds,
    resolve_plane_fd: fn(i32, usize, &[i32]) -> Result<i32, PreviewError>,
) -> Result<bool, PreviewError> {
    // Keep `ancillary_fds` in scope across all early returns so Drop closes owned Linux FDs.
    let ancillary_fds = ancillary_fds;
    if event_json.get("method").and_then(Value::as_str) != Some("Coop.osrSurfaceFrame") {
        return Ok(false);
    }
    let params = event_json.get("params").ok_or_else(invalid_layout)?;
    if params.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(invalid_layout());
    }
    let kind = params.get("kind").and_then(Value::as_str);
    let close_flag = should_close_handle(params, close_duplicated_dxgi_handle);
    // Take RAII ownership of duplicated DXGI/SHM handles BEFORE stale or geometry returns.
    let pre_owned_dxgi = if kind == Some("dxgi") {
        let raw = params.get("sharedHandle").and_then(parse_win32_handle).ok_or_else(invalid_layout)?;
        Some(OwnedDxgiHandle::new(raw, close_flag))
    } else {
        None
    };
    let pre_owned_shm = if kind == Some("software") {
        params.get("shmHandle").and_then(parse_win32_handle).map(|raw| OwnedShmHandle::new(raw, close_flag))
    } else {
        None
    };
    let layout_rev = params.get("layoutRevision").and_then(Value::as_u64);
    let frame_gen = params.get("frameGeneration").and_then(Value::as_u64);
    let revision = match (layout_rev, frame_gen) {
        (Some(l), Some(f)) if l != f => return Ok(false),
        (Some(l), _) => l,
        (None, Some(f)) => f,
        (None, None) => return Err(invalid_layout()),
    };
    let generation = match params.get("generation").and_then(Value::as_u64) {
        Some(g) => g,
        None if frame_gen.is_some() => last.map_or(0, |(g, _)| g),
        None => return Err(invalid_layout()),
    };
    let geometry = OsrFrameGeometry {
        generation,
        layout_revision: revision,
        pixel_width: parse_optional_u32(params, &["pixelWidth", "width"]),
        pixel_height: parse_optional_u32(params, &["pixelHeight", "height"]),
        scale_factor_milli: parse_scale_factor_milli(params),
        adapter_luid: DxgiAdapterLuid::from_params_json(params),
    };
    let Some(frame) = current.filter(|f| last == Some((generation, revision)) && geometry.matches_lease(&f.lease)) else {
        return Ok(false);
    };
    let pixel_w = geometry.pixel_width.unwrap_or(frame.lease.slot_rect.width.max(0) as u32);
    let pixel_h = geometry.pixel_height.unwrap_or(frame.lease.slot_rect.height.max(0) as u32);
    let scale_milli = geometry.scale_factor_milli.unwrap_or_else(|| expected_scale_factor_milli(frame.lease.dpr));
    match kind {
        Some("software") => ingest_software_frame(host, frame, params, pre_owned_shm, pixel_w, pixel_h, scale_milli),
        Some("dxgi") => {
            let handle = pre_owned_dxgi.ok_or_else(invalid_layout)?;
            let fence_value = parse_u64_field(params, "fenceValue").filter(|&f| f > 0).ok_or_else(invalid_layout)?;
            let keyed_mutex_sequence = parse_u64_field(params, "keyedMutexSequence").filter(|&k| k > 0).unwrap_or(fence_value);
            host.import_cef_gpu_frame(frame, CefGpuSurfaceFrame::DxgiSharedTexture {
                handle, fence_value, keyed_mutex_sequence,
                pixel_width: pixel_w, pixel_height: pixel_h,
                scale_factor_milli: scale_milli, adapter_luid: geometry.adapter_luid,
            })?;
            Ok(true)
        }
        Some("dma-buf") => ingest_dmabuf_frame(
            host,
            frame,
            params,
            revision,
            ancillary_fds.as_slice(),
            resolve_plane_fd,
        ),
        _ => Err(invalid_layout()),
    }
}

fn ingest_software_frame<H: CompositionHost>(
    host: &mut H,
    frame: &Presentation,
    params: &Value,
    pre_owned_shm: Option<OwnedShmHandle>,
    pixel_width: u32,
    pixel_height: u32,
    scale_factor_milli: u32,
) -> Result<bool, PreviewError> {
    let default_stride = pixel_width.saturating_mul(4);
    let stride = parse_optional_u32(params, &["stride"]).unwrap_or(default_stride);
    let default_len = (stride as usize).saturating_mul(pixel_height as usize);
    let byte_length = params
        .get("byteLength")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(default_len);
    let backing = if let Some(handle) = pre_owned_shm {
        if stride == 0 || byte_length == 0 {
            return Err(invalid_layout());
        }
        SoftwareFrameBacking::SharedMemory { handle, stride, byte_length }
    } else if let Some(b64) = params.get("bgraBase64").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        if stride == 0 || byte_length == 0 {
            return Err(invalid_layout());
        }
        SoftwareFrameBacking::InlineBgraBase64 {
            data: b64.to_owned(),
            stride,
            byte_length,
        }
    } else {
        return Ok(false);
    };
    host.import_cef_gpu_frame(
        frame,
        CefGpuSurfaceFrame::SoftwareSharedMemory {
            backing,
            pixel_width,
            pixel_height,
            scale_factor_milli,
        },
    )?;
    Ok(true)
}

fn ingest_dmabuf_frame<H: CompositionHost>(
    host: &mut H,
    frame: &Presentation,
    params: &Value,
    revision: u64,
    ancillary_fds: &[i32],
    resolve_plane_fd: fn(i32, usize, &[i32]) -> Result<i32, PreviewError>,
) -> Result<bool, PreviewError> {
    let drm_fourcc = params
        .get("drmFourcc")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&c| c != 0)
        .ok_or_else(invalid_layout)?;
    let modifier = parse_u64_field(params, "modifier").unwrap_or(0);
    let place_below_revision = params
        .get("placeBelowRevision")
        .and_then(Value::as_u64)
        .unwrap_or(revision);
    let raw_planes = params
        .get("planes")
        .and_then(Value::as_array)
        .filter(|p| !p.is_empty() && p.len() <= 4)
        .ok_or_else(invalid_layout)?;
    let mut planes = Vec::with_capacity(raw_planes.len());
    for (plane_idx, p) in raw_planes.iter().enumerate() {
        let fd = p.get("fd").and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok()).ok_or_else(invalid_layout)?;
        let stride = p.get("stride").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).filter(|&s| s > 0).ok_or_else(invalid_layout)?;
        let offset = p.get("offset").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        let plane_index = p.get("planeIndex").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        planes.push(DmaBufPlaneMetadata {
            fd: resolve_plane_fd(fd, plane_idx, ancillary_fds)?,
            stride,
            offset,
            plane_index,
        });
    }
    host.import_cef_gpu_frame(
        frame,
        CefGpuSurfaceFrame::WaylandDmaBuf {
            drm_fourcc,
            modifier,
            place_below_revision,
            planes,
        },
    )?;
    Ok(true)
}
