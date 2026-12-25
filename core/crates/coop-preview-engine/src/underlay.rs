//! @layer L3
//! @purpose Underlay compositor layout, HiDPI physical clipping, occlusion hit-testing, and GPU/CPU frame gating
//! @invariants Zero `unwrap()`/`expect()`; RAII `OwnedDxgiHandle` closes duplicated handles on every discard
//! @public-surface UnderlayBackend, IntRect, SurfaceLease, CssRect, Portal, BrowserSurfaceSlot, Presentation, GuestInput, OwnedDxgiHandle, DmaBufPlaneMetadata, CefGpuSurfaceFrame, CompositionHost, Surface, compute_unoccluded_hit_region

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnderlayBackend {
    Win32DirectCompositionWebView2,
    Win32DirectCompositionCefDxgi,
    LinuxWaylandSubsurfacePlaceBelow,
    ExternalCompanionPipe,
}

/// Half-open client pixel bounds. Nonpositive extents are empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceLease {
    pub tab_id: String,
    pub generation: u64,
    pub layout_revision: u64,
    pub slot_rect: IntRect,
    pub clip_rect: IntRect,
    pub dpr: f64,
    pub corner_radius: f64,
    pub visible: bool,
}

impl IntRect {
    fn right(self) -> i64 {
        (i64::from(self.x) + i64::from(self.width)).min(i64::from(i32::MAX) + 1)
    }

    fn bottom(self) -> i64 {
        (i64::from(self.y) + i64::from(self.height)).min(i64::from(i32::MAX) + 1)
    }

    fn intersection(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let width = self.right().min(other.right()) - i64::from(x);
        let height = self.bottom().min(other.bottom()) - i64::from(y);
        (width > 0 && height > 0).then_some(Self {
            x,
            y,
            width: width as i32,
            height: height as i32,
        })
    }

    fn subtract(self, obstacle: Self, out: &mut Vec<Self>) {
        let Some(cut) = self.intersection(obstacle) else {
            out.push(self);
            return;
        };
        if self.y < cut.y {
            out.push(Self {
                height: cut.y - self.y,
                ..self
            });
        }
        if cut.bottom() < self.bottom() {
            out.push(Self {
                y: cut.bottom() as i32,
                height: (self.bottom() - cut.bottom()) as i32,
                ..self
            });
        }
        if self.x < cut.x {
            out.push(Self {
                x: self.x,
                width: cut.x - self.x,
                ..cut
            });
        }
        if cut.right() < self.right() {
            out.push(Self {
                x: cut.right() as i32,
                width: (self.right() - cut.right()) as i32,
                ..cut
            });
        }
    }
}

/// Occluders are the higher React input regions (z >= 50), rounded out to pixels.
pub fn compute_unoccluded_hit_region(
    slot: IntRect,
    clip: IntRect,
    full_modal_active: bool,
    occluders: &[IntRect],
) -> Vec<IntRect> {
    let Some(bounds) = slot.intersection(clip).filter(|_| !full_modal_active) else {
        return Vec::new();
    };
    let mut region = vec![bounds];
    let mut next = Vec::new();
    for &obstacle in occluders {
        for rect in region.drain(..) {
            rect.subtract(obstacle, &mut next);
        }
        std::mem::swap(&mut region, &mut next);
        if region.is_empty() {
            break;
        }
    }
    region
}

#[derive(Debug)]
pub struct UnderlayCompositor {
    pub backend: UnderlayBackend,
}

impl UnderlayCompositor {
    pub fn hit_region(
        &self,
        lease: &SurfaceLease,
        full_modal_active: bool,
        occluders: &[IntRect],
    ) -> Vec<IntRect> {
        if !lease.visible || !lease.dpr.is_finite() || lease.dpr <= 0.0 {
            return Vec::new();
        }
        compute_unoccluded_hit_region(
            lease.slot_rect,
            lease.clip_rect,
            full_modal_active,
            occluders,
        )
    }
}

use crate::PreviewError;

#[derive(Clone, Copy, Debug, serde::Deserialize)]
pub struct CssRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

fn invalid_layout() -> PreviewError {
    PreviewError::Compositor {
        reason: "invalid or stale surface layout".into(),
    }
}

impl CssRect {
    fn pixels(self, dpr: f64, outward: bool) -> Result<IntRect, PreviewError> {
        let axis = |start: f64, length: f64| {
            let a = start * dpr;
            let b = (start + length) * dpr;
            let (a, b) = if outward {
                (a.floor(), b.ceil())
            } else {
                (a.round(), b.round())
            };
            if !(a.is_finite() && b.is_finite() && dpr > 0.0 && length >= 0.0)
                || a < i32::MIN as f64
                || b > i32::MAX as f64
                || b - a > i32::MAX as f64
            {
                return Err(invalid_layout());
            }
            Ok((a as i32, if length == 0.0 { 0 } else { (b - a) as i32 }))
        };
        let (x, width) = axis(self.x, self.width)?;
        let (y, height) = axis(self.y, self.height)?;
        Ok(IntRect {
            x,
            y,
            width,
            height,
        })
    }
}

pub struct Portal<'a> {
    pub data_slot: &'a str,
    pub z_index: i32,
    pub rect: CssRect,
}

pub struct BrowserSurfaceSlot<'a> {
    pub tab_id: &'a str,
    pub generation: u64,
    pub revision: u64,
    pub bounds: CssRect,
    pub viewport: CssRect,
    pub clips: &'a [CssRect],
    pub dpr: f64,
    pub radius: f64,
    pub visible: bool,
    pub modal: bool,
    pub portals: &'a [Portal<'a>],
}

#[derive(Debug)]
pub struct Presentation {
    pub lease: SurfaceLease,
    pub alpha_hole: Option<IntRect>,
    pub input: Vec<IntRect>,
    pub cancel_capture: bool,
}

impl UnderlayCompositor {
    pub fn layout(&self, slot: &BrowserSurfaceSlot<'_>) -> Result<Presentation, PreviewError> {
        let dpr = slot.dpr;
        let bounds = slot.bounds.pixels(dpr, false)?;
        let mut clip = bounds.intersection(slot.viewport.pixels(dpr, false)?);
        for rect in slot.clips {
            let pixels = rect.pixels(dpr, false)?;
            clip = clip.and_then(|c| c.intersection(pixels));
        }
        let radius = slot.radius * dpr;
        if !radius.is_finite() || radius < 0.0 {
            return Err(invalid_layout());
        }
        let visible = slot.visible
            && clip.is_some()
            && self.backend != UnderlayBackend::ExternalCompanionPipe;
        let lease = SurfaceLease {
            tab_id: slot.tab_id.into(),
            generation: slot.generation,
            layout_revision: slot.revision,
            slot_rect: bounds,
            clip_rect: match clip {
                Some(rect) => rect,
                None => IntRect {
                    width: 0,
                    height: 0,
                    ..bounds
                },
            },
            dpr,
            corner_radius: radius.min(f64::from(bounds.width.min(bounds.height)) / 2.0),
            visible,
        };
        let overlays = slot
            .portals
            .iter()
            .filter(|p| {
                p.z_index >= 50
                    && (p.data_slot.ends_with("-backdrop")
                        || p.data_slot.ends_with("-popup")
                        || p.data_slot.ends_with("-overlay"))
            })
            .map(|p| p.rect.pixels(dpr, true))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Presentation {
            alpha_hole: clip.filter(|_| visible),
            input: self.hit_region(&lease, slot.modal, &overlays),
            cancel_capture: !visible || slot.modal || !overlays.is_empty(),
            lease,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub enum GuestInput {
    Pointer { message: u32, buttons: u32 },
    Wheel { horizontal: i32, vertical: i32 },
}

#[cfg(windows)]
unsafe extern "system" {
    fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
}

/// RAII wrapper for a Win32 DXGI shared `HANDLE` duplicated into this host process.
#[derive(Debug)]
pub struct OwnedDxgiHandle {
    raw: u64,
    close_on_drop: bool,
}

impl OwnedDxgiHandle {
    pub fn new(raw: u64, close_on_drop: bool) -> Self {
        Self { raw, close_on_drop }
    }

    pub fn raw(&self) -> u64 {
        self.raw
    }
}

impl Drop for OwnedDxgiHandle {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.close_on_drop && self.raw != 0 && self.raw != u64::MAX {
            let ptr = self.raw as usize as *mut core::ffi::c_void;
            // SAFETY: `ptr` is a process-duplicated Win32 HANDLE owned exclusively by this frame.
            let _ = unsafe { CloseHandle(ptr) };
        }
        #[cfg(not(windows))]
        let _ = self.close_on_drop;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmaBufPlaneMetadata {
    pub fd: i32,
    pub stride: u32,
    pub offset: u32,
    pub plane_index: u32,
}

fn resolve_plane_fd(fd: i32, plane_idx: usize, ancillary_fds: &[i32]) -> Result<i32, PreviewError> {
    match fd {
        -1 => ancillary_fds
            .get(plane_idx)
            .copied()
            .filter(|fd| *fd >= 0)
            .ok_or_else(invalid_layout),
        0.. => Ok(fd),
        _ => Err(invalid_layout()),
    }
}

#[derive(Debug)]
pub enum CefGpuSurfaceFrame {
    DxgiSharedTexture {
        handle: OwnedDxgiHandle,
        fence_value: u64,
        keyed_mutex_sequence: u64,
        pixel_width: u32,
        pixel_height: u32,
        scale_factor_milli: u32,
        adapter_luid: Option<crate::underlay_fallback::DxgiAdapterLuid>,
    },
    SoftwareSharedMemory {
        backing: crate::underlay_fallback::SoftwareFrameBacking,
        pixel_width: u32,
        pixel_height: u32,
        scale_factor_milli: u32,
    },
    WaylandDmaBuf {
        drm_fourcc: u32,
        modifier: u64,
        place_below_revision: u64,
        planes: Vec<DmaBufPlaneMetadata>,
    },
}

/// Implemented on the window thread. Commit the transparent UI mask, clip, scale and
/// input ownership together. Copy DXGI frames before returning, retain wl_buffers until release.
pub trait CompositionHost {
    fn cancel_guest_capture(&mut self) -> Result<(), PreviewError>;
    fn set_root_visual_target(&mut self, frame: &Presentation) -> Result<(), PreviewError>;
    fn copy_dxgi_shared_texture(&mut self, frame: &Presentation) -> Result<(), PreviewError>;
    fn place_dmabuf_below_parent(&mut self, frame: &Presentation) -> Result<(), PreviewError>;
    fn send_input(&mut self, x: i32, y: i32, event: GuestInput) -> Result<(), PreviewError>;
    fn import_cef_gpu_frame(
        &mut self,
        frame: &Presentation,
        gpu: CefGpuSurfaceFrame,
    ) -> Result<(), PreviewError> {
        match gpu {
            CefGpuSurfaceFrame::DxgiSharedTexture { .. } => self.copy_dxgi_shared_texture(frame),
            CefGpuSurfaceFrame::SoftwareSharedMemory { .. } => Ok(()),
            CefGpuSurfaceFrame::WaylandDmaBuf { .. } => self.place_dmabuf_below_parent(frame),
        }
    }
}

mod payload;

pub struct Surface<H> {
    compositor: UnderlayCompositor,
    host: H,
    current: Option<Presentation>,
    last: Option<(u64, u64)>,
    tab_id: String,
    payload: payload::SlotPatch,
}

impl<H: CompositionHost> Surface<H> {
    pub fn new(tab_id: String, backend: UnderlayBackend, host: H) -> Self {
        Self {
            compositor: UnderlayCompositor { backend },
            host,
            current: None,
            last: None,
            tab_id,
            payload: payload::SlotPatch::default(),
        }
    }

    pub fn update(&mut self, slot: &BrowserSurfaceSlot<'_>) -> Result<(), PreviewError> {
        let version = (slot.generation, slot.revision);
        if slot.tab_id != self.tab_id || self.last.is_some_and(|v| version <= v) {
            return Err(invalid_layout());
        }
        let previous = self.current.take();
        self.last = Some(version);
        let frame = match self.compositor.layout(slot) {
            Ok(frame) => frame,
            Err(e) => {
                self.host.cancel_guest_capture()?;
                return Err(e);
            }
        };
        if frame.cancel_capture || previous.is_some_and(|p| p.lease.generation != slot.generation) {
            self.host.cancel_guest_capture()?;
        }
        match self.compositor.backend {
            UnderlayBackend::Win32DirectCompositionWebView2 => {
                self.host.set_root_visual_target(&frame)?
            }
            UnderlayBackend::Win32DirectCompositionCefDxgi => {
                self.host.copy_dxgi_shared_texture(&frame)?
            }
            UnderlayBackend::LinuxWaylandSubsurfacePlaceBelow => {
                self.host.place_dmabuf_below_parent(&frame)?
            }
            UnderlayBackend::ExternalCompanionPipe => {}
        }
        self.current = Some(frame);
        Ok(())
    }

    pub fn forward(
        &mut self,
        version: (u64, u64),
        x: i32,
        y: i32,
        event: GuestInput,
    ) -> Result<bool, PreviewError> {
        let Some(frame) = self.current.as_ref().filter(|_| self.last == Some(version)) else {
            return Ok(false);
        };
        if !frame
            .input
            .iter()
            .any(|r| x >= r.x && y >= r.y && i64::from(x) < r.right() && i64::from(y) < r.bottom())
        {
            return Ok(false);
        }
        let slot = frame.lease.slot_rect;
        let (x, y) = (x - slot.x, y - slot.y);
        let r = frame.lease.corner_radius;
        let dx = (r - f64::from(x.min(slot.width - 1 - x)) - 0.5).max(0.0);
        let dy = (r - f64::from(y.min(slot.height - 1 - y)) - 0.5).max(0.0);
        if dx * dx + dy * dy > r * r {
            return Ok(false);
        }
        self.host.send_input(x, y, event)?;
        Ok(true)
    }

    pub const fn host(&self) -> &H {
        &self.host
    }

    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    pub fn current_presentation(&self) -> Option<&Presentation> {
        self.current.as_ref()
    }

    pub fn current_lease(&self) -> Option<&SurfaceLease> {
        self.current.as_ref().map(|p| &p.lease)
    }

    /// Consumes a `Coop.osrSurfaceFrame` notification emitted by `coop-cef-sidecar`,
    /// validating duplicated DXGI/SHM handles, anti-tearing geometry, or Wayland
    /// `SCM_RIGHTS` DMA-BUF plane metadata before committing to `CompositionHost`.
    pub fn ingest_cef_surface_frame(
        &mut self,
        event_json: &serde_json::Value,
        close_duplicated_dxgi_handle: bool,
    ) -> Result<bool, PreviewError> {
        self.ingest_cef_surface_frame_with_fds(event_json, close_duplicated_dxgi_handle, &[])
    }

    /// Ancillary descriptors are borrowed in the order the planes were transmitted.
    /// Callers transferring ownership of Linux `SCM_RIGHTS` descriptors should prefer
    /// `ingest_cef_surface_frame_with_owned_fds` so every early return closes them via RAII.
    pub fn ingest_cef_surface_frame_with_fds(
        &mut self,
        event_json: &serde_json::Value,
        close_duplicated_dxgi_handle: bool,
        ancillary_fds: &[i32],
    ) -> Result<bool, PreviewError> {
        crate::underlay_fallback::ingest_cef_surface_frame_with_fds_impl(
            &mut self.host,
            self.current.as_ref(),
            self.last,
            event_json,
            close_duplicated_dxgi_handle,
            crate::underlay_fallback::OwnedAncillaryFds::borrowed(ancillary_fds),
            resolve_plane_fd,
        )
    }

    /// Takes RAII ownership of Linux `SCM_RIGHTS` DMA-BUF descriptors before layout revision or
    /// geometry checks so stale or mismatched frames release every FD on drop with zero leaks.
    pub fn ingest_cef_surface_frame_with_owned_fds(
        &mut self,
        event_json: &serde_json::Value,
        close_duplicated_dxgi_handle: bool,
        ancillary_fds: crate::dmabuf_scm::ReceivedDmaBufFds,
    ) -> Result<bool, PreviewError> {
        crate::underlay_fallback::ingest_cef_surface_frame_with_fds_impl(
            &mut self.host,
            self.current.as_ref(),
            self.last,
            event_json,
            close_duplicated_dxgi_handle,
            crate::underlay_fallback::OwnedAncillaryFds::from_received(ancillary_fds),
            resolve_plane_fd,
        )
    }
}

#[cfg(test)]
#[test]
fn dma_buf_descriptors_follow_transmission_order() -> Result<(), PreviewError> {
    assert!(resolve_plane_fd(-1, 0, &[]).is_err());
    assert_eq!(resolve_plane_fd(-1, 1, &[8, 6])?, 6);
    assert_eq!(resolve_plane_fd(0, 0, &[8])?, 0);
    assert!(resolve_plane_fd(-1, 1, &[8]).is_err());
    assert!(resolve_plane_fd(-1, 0, &[-1]).is_err());
    assert!(resolve_plane_fd(-2, 0, &[8]).is_err());
    assert!(resolve_plane_fd(-2, 0, &[]).is_err());
    Ok(())
}
