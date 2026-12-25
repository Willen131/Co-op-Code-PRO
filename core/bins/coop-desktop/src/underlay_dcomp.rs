//! @layer L4
//! @purpose Win32 DirectComposition NT shared-texture mounting, dual-GPU LUID query, and seamless CPU `shmHandle` fallback
//! @invariants RAII `ComPtr` & `MappedViewGuard` prevent COM/HANDLE/mapping leaks; zero `unwrap()`/`expect()`
//! @public-surface DCompUnderlaySession, DCompMountOutcome, query_host_adapter_luid, format_adapter_luid_args

#[cfg(windows)]
use std::ffi::c_void;

use base64::Engine as _;
use coop_preview_engine::PreviewError;
use coop_preview_engine::underlay::{IntRect, OwnedDxgiHandle};
use coop_preview_engine::underlay_fallback::{
    DxgiAdapterLuid, RenderFallbackMode, SoftwareFrameBacking, set_render_mode_cdp_payload,
};
use serde_json::Value;

pub fn format_adapter_luid_args(luid: Option<DxgiAdapterLuid>) -> Vec<String> {
    match luid {
        Some(id) if !id.is_zero() => vec![String::from("--adapter-luid"), id.to_cli_arg()],
        _ => Vec::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DCompMountOutcome {
    HardwareMounted { adapter_luid: Option<DxgiAdapterLuid> },
    FallbackTriggered { reason: String, set_render_mode_cdp: Value },
    SoftwarePresented { bytes_presented: usize, width: u32, height: u32 },
}

#[cfg(windows)]
#[path = "underlay_dcomp_win32.rs"]
mod win32_dcomp;

pub fn query_host_adapter_luid(hwnd: Option<usize>) -> Option<DxgiAdapterLuid> {
    #[cfg(windows)] { win32_dcomp::query_host_adapter_luid_win32(hwnd) }
    #[cfg(not(windows))] { let _ = hwnd; None }
}

#[derive(Debug)]
pub struct DCompUnderlaySession {
    #[cfg(windows)]
    hwnd: Option<usize>,
    adapter_luid: Option<DxgiAdapterLuid>,
    render_mode: RenderFallbackMode,
    last_slot_rect: Option<IntRect>,
    last_clip_rect: Option<IntRect>,
    last_software_bytes: usize,
    fallback_count: u64,
    #[cfg(windows)]
    consecutive_sync_timeouts: u32,
    pending_cdp_commands: Vec<Value>,
    #[cfg(windows)]
    native: Option<win32_dcomp::Win32DCompState>,
}

impl Default for DCompUnderlaySession {
    fn default() -> Self { Self::new(None) }
}

impl DCompUnderlaySession {
    pub fn new(hwnd: Option<usize>) -> Self {
        let adapter_luid = hwnd.and_then(|h| query_host_adapter_luid(Some(h)));
        #[cfg(windows)]
        let native = hwnd.and_then(|h| win32_dcomp::Win32DCompState::create(Some(h), adapter_luid).ok());
        Self {
            #[cfg(windows)]
            hwnd,
            adapter_luid,
            render_mode: RenderFallbackMode::HardwareDxgi,
            last_slot_rect: None,
            last_clip_rect: None,
            last_software_bytes: 0,
            fallback_count: 0,
            #[cfg(windows)]
            consecutive_sync_timeouts: 0,
            pending_cdp_commands: Vec::new(),
            #[cfg(windows)]
            native,
        }
    }

    pub fn with_forced_luid(mut self, luid: DxgiAdapterLuid) -> Self { self.adapter_luid = Some(luid); self }
    pub const fn adapter_luid(&self) -> Option<DxgiAdapterLuid> { self.adapter_luid }
    pub const fn render_mode(&self) -> RenderFallbackMode { self.render_mode }
    pub const fn fallback_count(&self) -> u64 { self.fallback_count }
    pub const fn last_software_bytes(&self) -> usize { self.last_software_bytes }
    pub const fn last_clip_rect(&self) -> Option<IntRect> { self.last_clip_rect }
    pub const fn last_slot_rect(&self) -> Option<IntRect> { self.last_slot_rect }
    pub fn drain_cdp_commands(&mut self) -> Vec<Value> { std::mem::take(&mut self.pending_cdp_commands) }

    pub fn clear_content(&mut self) {
        #[cfg(windows)]
        if let Some(native) = &mut self.native { native.clear_content(); }
        self.pending_cdp_commands.clear();
    }

    pub fn update_visual_geometry(&mut self, slot: IntRect, clip: IntRect) {
        if self.last_slot_rect == Some(slot) && self.last_clip_rect == Some(clip) { return; }
        self.last_slot_rect = Some(slot);
        self.last_clip_rect = Some(clip);
        #[cfg(windows)]
        if let Some(native) = &self.native { native.apply_clip_and_offset(slot, clip); }
    }

    fn trigger_software_fallback(&mut self, reason: String) -> DCompMountOutcome {
        self.render_mode = RenderFallbackMode::SoftwareShm;
        self.fallback_count = self.fallback_count.saturating_add(1);
        let cmd = set_render_mode_cdp_payload(RenderFallbackMode::SoftwareShm);
        self.pending_cdp_commands.push(cmd.clone());
        DCompMountOutcome::FallbackTriggered { reason, set_render_mode_cdp: cmd }
    }

    pub fn mount_dxgi_handle(
        &mut self, handle: &OwnedDxgiHandle, incoming_luid: Option<DxgiAdapterLuid>, key: u64,
    ) -> DCompMountOutcome {
        if let (Some(host_luid), Some(frame_luid)) = (self.adapter_luid, incoming_luid)
            && !host_luid.is_zero() && !frame_luid.is_zero() && host_luid != frame_luid
        {
            return self.trigger_software_fallback(format!(
                "DXGI adapter LUID mismatch: host={} frame={}",
                host_luid.to_cli_arg(), frame_luid.to_cli_arg()
            ));
        }
        #[cfg(windows)]
        {
            let Some(native) = self.native.as_mut() else {
                return self.trigger_software_fallback(String::from("D3D11/DComp device unavailable"));
            };
            match native.open_shared_texture(handle, key) {
                Ok(true) => {
                    self.consecutive_sync_timeouts = 0;
                    self.render_mode = RenderFallbackMode::HardwareDxgi;
                    DCompMountOutcome::HardwareMounted { adapter_luid: self.adapter_luid }
                }
                Ok(false) => {
                    // Single AcquireSync(16ms) timeout skips this frame without permanent CPU fallback.
                    self.consecutive_sync_timeouts = self.consecutive_sync_timeouts.saturating_add(1);
                    if self.consecutive_sync_timeouts >= 5 {
                        self.trigger_software_fallback(String::from("AcquireSync timed out repeatedly"))
                    } else {
                        DCompMountOutcome::HardwareMounted { adapter_luid: self.adapter_luid }
                    }
                }
                Err(reason) => self.trigger_software_fallback(reason),
            }
        }
        #[cfg(not(windows))]
        { let _ = (handle, key); DCompMountOutcome::HardwareMounted { adapter_luid: self.adapter_luid } }
    }

    pub fn present_software_frame(
        &mut self, backing: &SoftwareFrameBacking, width: u32, height: u32, slot: IntRect,
    ) -> Result<DCompMountOutcome, PreviewError> {
        if self.render_mode != RenderFallbackMode::SoftwareShm {
            self.render_mode = RenderFallbackMode::SoftwareShm;
            self.pending_cdp_commands.push(set_render_mode_cdp_payload(RenderFallbackMode::SoftwareShm));
        }
        let presented = match backing {
            SoftwareFrameBacking::SharedMemory { handle, stride, byte_length } => {
                self.present_shm_handle(handle.raw(), *stride, *byte_length, width, height, slot)?
            }
            SoftwareFrameBacking::InlineBgraBase64 { data, stride, byte_length } => {
                let decoded = base64::engine::general_purpose::STANDARD.decode(data.as_bytes()).map_err(|e| {
                    PreviewError::Compositor { reason: format!("invalid bgraBase64 software frame: {e}") }
                })?;
                if decoded.len() < *byte_length {
                    return Err(PreviewError::Compositor { reason: String::from("software bgraBase64 shorter than byteLength") });
                }
                self.upload_or_blit_bgra(&decoded[..*byte_length], *stride, width, height, slot)?;
                *byte_length
            }
        };
        self.last_software_bytes = presented;
        Ok(DCompMountOutcome::SoftwarePresented { bytes_presented: presented, width, height })
    }

    fn present_shm_handle(
        &mut self, raw_handle: u64, stride: u32, byte_length: usize, width: u32, height: u32, slot: IntRect,
    ) -> Result<usize, PreviewError> {
        #[cfg(windows)]
        {
            let guard = win32_dcomp::MappedViewGuard::map_read(raw_handle as usize as *mut c_void, byte_length)
                .ok_or_else(|| PreviewError::Compositor { reason: String::from("MapViewOfFile failed for software shmHandle") })?;
            let pixels = guard.copy_to_vec();
            self.upload_or_blit_bgra(&pixels, stride, width, height, slot)?;
            Ok(pixels.len())
        }
        #[cfg(not(windows))]
        { let _ = (raw_handle, stride, width, height, slot); Ok(byte_length) }
    }

    fn upload_or_blit_bgra(&mut self, pixels: &[u8], stride: u32, width: u32, height: u32, slot: IntRect) -> Result<(), PreviewError> {
        #[cfg(windows)]
        {
            let uploaded = self.native.as_mut().is_some_and(|n| n.upload_bgra_texture(pixels, width, height, stride));
            if !uploaded
                && let Some(hwnd) = self.hwnd
                && (self.last_clip_rect != Some(slot)
                    || stride != width.saturating_mul(4)
                    || !win32_dcomp::blit_bgra_gdi(hwnd, slot, pixels, width, height))
            {
                return Err(PreviewError::Compositor { reason: "CEF BGRA presentation failed".into() });
            }
        }
        #[cfg(not(windows))]
        let _ = (pixels, stride, width, height, slot);
        Ok(())
    }
}
