//! @layer L4
//! @purpose Production `CompositionHost` and sidecar GPU/CPU surface pump (`DComp`/`DXGI`/`shmHandle`, HiDPI, IME)
//! @invariants Pairs `DCompUnderlaySession` & `Win32ImeBridge`; moves SCM ingestion helper out of `ipc_router.rs`
//! @public-surface underlay_dcomp, underlay_ime, ImportedGpuFrameSummary, NativeUnderlayCompositionHost, SidecarSurfacePump, ingest_sidecar_surface_event

#[path = "underlay_dcomp.rs"]
pub mod underlay_dcomp;
#[path = "underlay_ime.rs"]
pub mod underlay_ime;

use coop_preview_engine::PreviewError;
use coop_preview_engine::dmabuf_scm::{DmaBufTextureChannel, open_dmabuf_texture_channel};
use coop_preview_engine::underlay::{
    CefGpuSurfaceFrame, CompositionHost, CssRect, GuestInput, IntRect, Presentation, Surface,
    SurfaceLease, UnderlayBackend,
};
use coop_preview_engine::underlay_fallback::{DxgiAdapterLuid, RenderFallbackMode};
use coop_preview_engine::underlay_ime::ImeCandidatePlacement;
use serde_json::Value;

use crate::ipc_router::{DesktopIpcRouter, IpcError};
use underlay_dcomp::{DCompMountOutcome, DCompUnderlaySession, format_adapter_luid_args};
use underlay_ime::Win32ImeBridge;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportedGpuFrameSummary {
    Dxgi {
        handle: u64,
        fence_value: u64,
        keyed_mutex_sequence: u64,
        adapter_luid: Option<DxgiAdapterLuid>,
    },
    Software {
        width: u32,
        height: u32,
        bytes_presented: usize,
    },
    WaylandDmaBuf {
        drm_fourcc: u32,
        modifier: u64,
        place_below_revision: u64,
        planes: usize,
    },
}

#[derive(Debug, Default)]
pub struct NativeUnderlayCompositionHost {
    pub last_revision: Option<u64>,
    pub place_below_count: u64,
    pub last_gpu_frame: Option<ImportedGpuFrameSummary>,
    pub last_mount_outcome: Option<DCompMountOutcome>,
    dcomp: DCompUnderlaySession,
}

impl NativeUnderlayCompositionHost {
    pub fn with_hwnd(hwnd: Option<usize>) -> Self {
        Self {
            dcomp: DCompUnderlaySession::new(hwnd),
            ..Self::default()
        }
    }

    pub fn with_dcomp_session(dcomp: DCompUnderlaySession) -> Self {
        Self {
            dcomp,
            ..Self::default()
        }
    }

    pub const fn adapter_luid(&self) -> Option<DxgiAdapterLuid> {
        self.dcomp.adapter_luid()
    }

    pub const fn render_mode(&self) -> RenderFallbackMode {
        self.dcomp.render_mode()
    }

    pub const fn dcomp(&self) -> &DCompUnderlaySession {
        &self.dcomp
    }

    pub fn dcomp_mut(&mut self) -> &mut DCompUnderlaySession {
        &mut self.dcomp
    }

    pub fn drain_cdp_commands(&mut self) -> Vec<Value> {
        self.dcomp.drain_cdp_commands()
    }
}

impl CompositionHost for NativeUnderlayCompositionHost {
    fn cancel_guest_capture(&mut self) -> Result<(), PreviewError> {
        Ok(())
    }

    fn set_root_visual_target(&mut self, frame: &Presentation) -> Result<(), PreviewError> {
        self.last_revision = Some(frame.lease.layout_revision);
        self.dcomp
            .update_visual_geometry(frame.lease.slot_rect, frame.lease.clip_rect);
        Ok(())
    }

    fn copy_dxgi_shared_texture(&mut self, frame: &Presentation) -> Result<(), PreviewError> {
        self.last_revision = Some(frame.lease.layout_revision);
        let slot = frame.lease.slot_rect;
        let clip = frame.alpha_hole.unwrap_or(IntRect { width: 0, height: 0, ..slot });
        self.dcomp.update_visual_geometry(slot, clip);
        Ok(())
    }

    fn place_dmabuf_below_parent(&mut self, frame: &Presentation) -> Result<(), PreviewError> {
        self.last_revision = Some(frame.lease.layout_revision);
        self.place_below_count = self.place_below_count.saturating_add(1);
        Ok(())
    }

    fn send_input(&mut self, _x: i32, _y: i32, _event: GuestInput) -> Result<(), PreviewError> {
        Ok(())
    }

    fn import_cef_gpu_frame(
        &mut self,
        frame: &Presentation,
        gpu: CefGpuSurfaceFrame,
    ) -> Result<(), PreviewError> {
        self.copy_dxgi_shared_texture(frame)?;
        self.last_gpu_frame = Some(match gpu {
            CefGpuSurfaceFrame::DxgiSharedTexture {
                handle,
                fence_value,
                keyed_mutex_sequence,
                adapter_luid,
                ..
            } => {
                let raw = handle.raw();
                let outcome = self.dcomp.mount_dxgi_handle(&handle, adapter_luid, keyed_mutex_sequence);
                self.last_mount_outcome = Some(outcome);
                // `handle` drops here, closing duplicated Win32 NT HANDLE after OpenSharedResource1.
                ImportedGpuFrameSummary::Dxgi {
                    handle: raw,
                    fence_value,
                    keyed_mutex_sequence,
                    adapter_luid,
                }
            }
            CefGpuSurfaceFrame::SoftwareSharedMemory {
                backing,
                pixel_width,
                pixel_height,
                ..
            } => {
                let outcome = self.dcomp.present_software_frame(
                    &backing,
                    pixel_width,
                    pixel_height,
                    frame.lease.slot_rect,
                )?;
                let bytes_presented = match &outcome {
                    DCompMountOutcome::SoftwarePresented { bytes_presented, .. } => *bytes_presented,
                    _ => 0,
                };
                self.last_mount_outcome = Some(outcome);
                // `backing` drops here -> RAII closes duplicated `shmHandle` after `UnmapViewOfFile`.
                ImportedGpuFrameSummary::Software {
                    width: pixel_width,
                    height: pixel_height,
                    bytes_presented,
                }
            }
            CefGpuSurfaceFrame::WaylandDmaBuf {
                drm_fourcc,
                modifier,
                place_below_revision,
                planes,
            } => {
                self.place_below_count = self.place_below_count.saturating_add(1);
                ImportedGpuFrameSummary::WaylandDmaBuf {
                    drm_fourcc,
                    modifier,
                    place_below_revision,
                    planes: planes.len(),
                }
            }
        });
        Ok(())
    }
}

/// Shared SCM/DXGI/Software frame ingestion helper invoked by `DesktopIpcRouter`.
pub fn ingest_sidecar_surface_event<H: CompositionHost>(
    surface: &mut Surface<H>,
    event_json: &Value,
    dmabuf_sock_fd: Option<i32>,
) -> Result<bool, IpcError> {
    let needs_scm = event_json.pointer("/params/kind").and_then(Value::as_str) == Some("dma-buf")
        && event_json
            .pointer("/params/planes")
            .and_then(Value::as_array)
            .is_some_and(|ps| ps.iter().any(|p| p.get("fd").and_then(Value::as_i64) == Some(-1)));
    let fds = if needs_scm {
        let count = event_json.pointer("/params/planes").and_then(Value::as_array).map_or(0, Vec::len);
        let gen_id = event_json.pointer("/params/generation").and_then(Value::as_u64).unwrap_or(0);
        let rev_id = event_json.pointer("/params/layoutRevision").and_then(Value::as_u64).unwrap_or(0);
        Some(
            coop_preview_engine::dmabuf_scm::recv_dmabuf_ancillary_fds(
                dmabuf_sock_fd.unwrap_or(-1),
                count,
                gen_id,
                rev_id,
            )
            .map_err(|e| IpcError::Host {
                channel: String::from("Coop.osrSurfaceFrame"),
                message: e.to_string(),
            })?,
        )
    } else {
        None
    };
    let imported = if let Some(owned_fds) = fds {
        surface.ingest_cef_surface_frame_with_owned_fds(event_json, true, owned_fds)
    } else {
        surface.ingest_cef_surface_frame_with_fds(event_json, true, &[])
    };
    imported.map_err(|err| IpcError::Host {
        channel: String::from("Coop.osrSurfaceFrame"),
        message: err.to_string(),
    })
}

pub struct SidecarSurfacePump {
    surface: Surface<NativeUnderlayCompositionHost>,
    dmabuf_channel: Option<DmaBufTextureChannel>,
    ime: Win32ImeBridge,
    hwnd: Option<usize>,
    expected_frame_generation: u64,
    active_generation: u64,
}

impl Default for SidecarSurfacePump {
    fn default() -> Self {
        Self::with_hwnd(None)
    }
}

impl SidecarSurfacePump {
    pub fn with_hwnd(hwnd: Option<usize>) -> Self {
        let backend = if cfg!(windows) {
            UnderlayBackend::Win32DirectCompositionCefDxgi
        } else {
            UnderlayBackend::LinuxWaylandSubsurfacePlaceBelow
        };
        Self {
            surface: Surface::new(
                String::from("primary"),
                backend,
                NativeUnderlayCompositionHost::with_hwnd(hwnd),
            ),
            dmabuf_channel: open_dmabuf_texture_channel().ok(),
            ime: Win32ImeBridge::default(),
            hwnd,
            expected_frame_generation: 0,
            active_generation: 1,
        }
    }

    pub fn sidecar_gpu_args(&self, host_pid: u32) -> Vec<String> {
        let mut args = vec![String::from("--host-pid"), host_pid.to_string()];
        args.extend(format_adapter_luid_args(self.surface.host().adapter_luid()));
        if let Some(ch) = &self.dmabuf_channel {
            args.push(String::from("--texture-handle"));
            args.push(ch.child_fd().to_string());
        }
        args
    }

    pub const fn expected_frame_generation(&self) -> u64 {
        self.expected_frame_generation
    }

    pub fn current_lease(&self) -> Option<&SurfaceLease> {
        self.surface.current_lease()
    }

    pub fn hit_region_rects(&self) -> &[IntRect] {
        self.surface.current_presentation().map_or(&[], |p| p.input.as_slice())
    }

    #[cfg(windows)]
    pub(crate) fn select_cef_tab(&mut self, tab_id: &str) {
        self.host_mut().dcomp_mut().clear_content();
        let host = std::mem::take(self.surface.host_mut());
        self.surface = Surface::new(tab_id.to_owned(), UnderlayBackend::Win32DirectCompositionCefDxgi, host);
    }

    #[cfg(windows)]
    pub(crate) fn discard_cef_frame(event: &Value) -> Result<bool, IpcError> {
        // An empty surface takes ownership of duplicated handles but can never match a lease.
        let mut sink = Surface::new(
            String::new(), UnderlayBackend::Win32DirectCompositionCefDxgi,
            NativeUnderlayCompositionHost::default(),
        );
        ingest_sidecar_surface_event(&mut sink, event, None)
    }

    pub fn set_hwnd(&mut self, hwnd: Option<usize>) {
        if self.hwnd == hwnd { return; }
        self.hwnd = hwnd;
        // Release the old HWND target before creating its replacement.
        *self.surface.host_mut().dcomp_mut() = DCompUnderlaySession::default();
        *self.surface.host_mut().dcomp_mut() = DCompUnderlaySession::new(hwnd);
    }

    pub fn apply_slot_payload(&mut self, payload: &Value) -> Result<(), PreviewError> {
        let (generation, revision) = self.surface.apply_slot_payload(payload)?;
        self.active_generation = generation;
        self.expected_frame_generation = revision;
        Ok(())
    }

    /// Advances `frame_generation` (`layout_revision`) on host window resize or DPI change,
    /// forcing any lagging in-flight OSR frame to be discarded (while closing its handle).
    pub fn bump_frame_generation_for_resize(
        &mut self,
        rect: CssRect,
        dpr: f64,
    ) -> Result<u64, PreviewError> {
        let next_rev = self.expected_frame_generation.saturating_add(1);
        let payload = serde_json::json!({
            "generation": self.active_generation,
            "frameGeneration": next_rev,
            "shown": true,
            "dpr": dpr,
            "rect": { "x": rect.x, "y": rect.y, "width": rect.width, "height": rect.height },
        });
        self.apply_slot_payload(&payload)?;
        Ok(next_rev)
    }

    pub fn ingest_cdp_event_direct(&mut self, event: &Value) -> Result<bool, IpcError> {
        if event.get("method").and_then(Value::as_str) == Some("Coop.imeCompositionRangeChanged") {
            return Ok(self.handle_ime_range_changed(event).is_some());
        }
        let sock = self.dmabuf_channel.as_ref().map(DmaBufTextureChannel::host_fd);
        ingest_sidecar_surface_event(&mut self.surface, event, sock)
    }

    pub fn ingest_cdp_event(&mut self, _router: &DesktopIpcRouter, event: &Value) -> Result<bool, IpcError> {
        self.ingest_cdp_event_direct(event)
    }

    pub fn handle_win32_ime_message(&mut self, msg: u32, wparam: usize, lparam: usize) -> Vec<Value> {
        self.ime.handle_win32_message(self.hwnd.unwrap_or(0), msg, wparam, lparam)
    }

    pub fn handle_ime_range_changed(&mut self, event: &Value) -> Option<ImeCandidatePlacement> {
        let lease = self.surface.current_lease()?;
        self.ime.handle_composition_range_changed(self.hwnd, lease, event)
    }

    pub fn drain_cdp_commands(&mut self) -> Vec<Value> {
        self.surface.host_mut().drain_cdp_commands()
    }

    pub fn host(&self) -> &NativeUnderlayCompositionHost {
        self.surface.host()
    }

    pub fn host_mut(&mut self) -> &mut NativeUnderlayCompositionHost {
        self.surface.host_mut()
    }

    pub const fn ime(&self) -> &Win32ImeBridge {
        &self.ime
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use coop_contracts::generated::ipc_channels::PREVIEW_SET_SHOWN_CHANNEL;
    use serde_json::json;

    use super::*;
    use crate::ipc_router::{DesktopHostPort, IpcSenderContext};
    use crate::native_host::LiveDesktopHostPort;

    #[cfg(windows)]
    #[test]
    fn switching_cef_tabs_invalidates_old_frames_and_uses_physical_pixels() -> Result<(), PreviewError> {
        let mut pump = SidecarSurfacePump::default();
        pump.select_cef_tab("tab-B");
        pump.apply_slot_payload(&json!({
            "tabId":"tab-B", "generation":3, "layoutRevision":12, "dpr":1.5,
            "rect":{"x":10,"y":40,"width":400,"height":200}, "shown":true
        }))?;
        assert_eq!(pump.host().dcomp().last_slot_rect(), Some(IntRect {
            x:15, y:60, width:600, height:300,
        }));
        let event = json!({"method":"Coop.osrSurfaceFrame","params":{
            "version":1,"kind":"dxgi","synthetic":true,"generation":1,
            "frameGeneration":12,"sharedHandle":"4096","fenceValue":"1"
        }});
        assert!(!pump.surface.ingest_cef_surface_frame(&event, true)?);
        pump.apply_slot_payload(&json!({"shown":false}))?;
        assert_eq!(pump.host().dcomp().last_clip_rect().map(|r| r.width), Some(0));
        pump.select_cef_tab("tab-C");
        assert!(pump.current_lease().is_none());
        Ok(())
    }

    #[test]
    fn live_host_port_wires_slot_update_and_sidecar_surface_pump() -> Result<(), IpcError> {
        let port = Arc::new(LiveDesktopHostPort::default());
        assert!(port.sidecar_gpu_args().windows(2).any(|w| w[0] == "--host-pid"));
        let router = DesktopIpcRouter::new(Arc::clone(&port) as Arc<dyn DesktopHostPort>);
        let sender = IpcSenderContext::main_frame("http://coop-code.localhost");
        let slot_res = router.dispatch_invoke(
            &sender,
            PREVIEW_SET_SHOWN_CHANNEL,
            &json!({"shown": true, "generation": 2, "layoutRevision": 7, "cornerRadius": 12.0, "rect": {"x": 0, "y": 38, "width": 800, "height": 600}}),
        )?;
        assert_eq!(slot_res["ok"], true);
        let occ_res = router.dispatch_invoke(
            &sender,
            PREVIEW_SET_SHOWN_CHANNEL,
            &json!({"occlusionRects": [{"x": 10, "y": 10, "width": 50, "height": 50}]}),
        )?;
        assert_eq!(occ_res["ok"], true);
        let hide_res = router.dispatch_invoke(
            &sender,
            PREVIEW_SET_SHOWN_CHANNEL,
            &json!({"shown": false}),
        )?;
        assert_eq!(hide_res["ok"], true);
        let reshow_res = router.dispatch_invoke(
            &sender,
            PREVIEW_SET_SHOWN_CHANNEL,
            &json!({"shown": true, "generation": 2, "layoutRevision": 10}),
        )?;
        assert_eq!(reshow_res["ok"], true);
        let dxgi_ev = json!({"method": "Coop.osrSurfaceFrame", "params": {"version": 1, "kind": "dxgi", "generation": 2, "layoutRevision": 10, "sharedHandle": "4096", "fenceValue": "3", "synthetic": true}});
        assert_eq!(port.invoke_extension("Coop.osrSurfaceFrame", &dxgi_ev)?, json!({"ok": true, "imported": true}));
        let empty_dmabuf = json!({"method": "Coop.osrSurfaceFrame", "params": {"version": 1, "kind": "dma-buf", "generation": 2, "layoutRevision": 10, "drmFourcc": 875713089, "planes": [{"fd": -1, "stride": 480, "offset": 0, "planeIndex": 0}]}});
        assert!(port.invoke_extension("Coop.osrSurfaceFrame", &empty_dmabuf).is_err());
        Ok(())
    }
}
