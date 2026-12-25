use super::*;

#[tokio::test]
async fn browser_engine_ipc_returns_settings_state_and_diagnostics()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("coop-engine-ipc-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let router = DesktopIpcRouter::new(Arc::new(LocalDesktopHostPort))
        .with_extensions_dir(dir.clone())
        .with_hot_swap(build_host_hot_swap_controller(dir.clone()));
    let sender = IpcSenderContext::main_frame("http://coop-code.localhost");
    let config = |payload| router.dispatch_invoke(&sender, PREVIEW_GET_CONFIG_CHANNEL, &payload);
    let initial = config(json!({"query": "browserEngine"}))?;
    assert_eq!(initial, json!({
        "activeEngine": "system", "sidecarInstalled": false, "sidecarVersion": null,
        "signatureVerified": false, "downloadProgress": null, "dirtyTabCount": 0
    }));
    assert!(matches!(
        config(json!({"action":"hotSwapEngine", "engine":"unknown"})),
        Err(IpcError::InvalidPayload { .. })
    ));
    let swapped = config(json!({"action":"hotSwapEngine", "engine":"cef-sidecar"}))?;
    assert_eq!(swapped["activeEngine"], "cef-sidecar");
    assert_eq!(config(json!({"query":"browserEngine"}))?, swapped);
    let sidecar = dir.join(coop_extension_mgr::EMBEDDED_BROWSER_CEF_ID);
    let staging = sidecar.join("versions").join("1.0.0");
    std::fs::create_dir_all(&staging)?;
    std::fs::write(staging.join("manifest.json"), "{}")?;
    std::fs::write(staging.join("manifest.json.sig"), [0; 64])?;
    assert_eq!(config(json!({"query":"browserEngine"}))?["signatureVerified"], false);
    assert_eq!(config(json!({"action":"hotSwapEngine", "engine":"system"}))?, initial);
    assert_eq!(config(json!({"action":"hotSwapEngine", "engine":"cef-sidecar"}))?, swapped);
    assert_eq!(config(json!({"action":"uninstallSidecar"}))?, initial);
    assert!(!sidecar.try_exists()?);
    assert!(config(json!({"action":"retryPreflight"}))?.is_array());
    for payload in [json!({"occlusionRects":[]}), json!({"tabId":"a", "rect":{"x":0}})] {
        let ack = router.dispatch_invoke(&sender, PREVIEW_SET_SHOWN_CHANNEL, &payload)?;
        assert_eq!(ack["ok"], true);
    }
    std::fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn luid_mismatch_triggers_software_fallback_and_presents_real_shm_handle()
-> Result<(), Box<dyn std::error::Error>> {
    use coop_preview_engine::underlay::CssRect;
    use coop_preview_engine::underlay_fallback::{DxgiAdapterLuid, RenderFallbackMode};
    use crate::underlay_host::underlay_dcomp::{DCompMountOutcome, DCompUnderlaySession, format_adapter_luid_args};
    #[cfg(windows)]
    use crate::underlay_host::ImportedGpuFrameSummary;
    use crate::underlay_host::SidecarSurfacePump;

    let luid_a = DxgiAdapterLuid::new(0x1111, 0);
    let luid_b = DxgiAdapterLuid::new(0x2222, 0);
    assert_eq!(format_adapter_luid_args(Some(luid_a)), vec!["--adapter-luid", "4369:0"]);

    let mut pump = SidecarSurfacePump::default();
    *pump.host_mut().dcomp_mut() = DCompUnderlaySession::default().with_forced_luid(luid_a);
    let router = DesktopIpcRouter::new(Arc::new(LocalDesktopHostPort));

    let rev = pump.bump_frame_generation_for_resize(
        CssRect { x: 0.0, y: 38.0, width: 64.0, height: 64.0 },
        1.5,
    )?;
    assert_eq!(rev, 1);
    assert_eq!(pump.current_lease().map(|l| (l.slot_rect.y, l.slot_rect.width, l.slot_rect.height)), Some((57, 96, 96)));

    // Cross-GPU LUID mismatch must trigger seamless software fallback & emit Coop.setRenderMode.
    let mismatch_dxgi = json!({
        "method": "Coop.osrSurfaceFrame",
        "params": {
            "version": 1, "kind": "dxgi", "generation": 1, "frameGeneration": 1,
            "pixelWidth": 96, "pixelHeight": 96, "scaleFactor": 1.5,
            "luidLow": luid_b.low_part, "luidHigh": luid_b.high_part,
            "sharedHandle": "0x2000", "fenceValue": "1", "synthetic": true
        }
    });
    assert!(pump.ingest_cdp_event(&router, &mismatch_dxgi)?);
    assert_eq!(pump.host().render_mode(), RenderFallbackMode::SoftwareShm);
    assert!(matches!(pump.host().last_mount_outcome, Some(DCompMountOutcome::FallbackTriggered { .. })));
    let cmds = pump.drain_cdp_commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0]["method"], "Coop.setRenderMode");
    assert_eq!(cmds[0]["params"]["mode"], "software");

    // Now feed a real Win32 CreateFileMappingW BGRA8 buffer (96x96x4 = 36864 bytes) and verify zero handle leak!
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn CreateFileMappingW(
                file: *mut std::ffi::c_void, attrs: *const std::ffi::c_void,
                protect: u32, max_high: u32, max_low: u32, name: *const u16,
            ) -> *mut std::ffi::c_void;
            fn MapViewOfFile(h: *mut std::ffi::c_void, access: u32, hi: u32, lo: u32, len: usize) -> *mut std::ffi::c_void;
            fn UnmapViewOfFile(ptr: *const std::ffi::c_void) -> i32;
            fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
        }
        const PAGE_READWRITE: u32 = 0x04;
        const FILE_MAP_WRITE: u32 = 0x0002;
        let byte_len: usize = 96 * 96 * 4;
        // SAFETY: Allocates an anonymous shared memory section and fills it with opaque BGRA pixels.
        let shm = unsafe { CreateFileMappingW(usize::MAX as *mut _, std::ptr::null(), PAGE_READWRITE, 0, byte_len as u32, std::ptr::null()) };
        assert!(!shm.is_null());
        // SAFETY: Maps section writable to initialize BGRA test pattern, then unmaps before passing handle.
        unsafe {
            let ptr = MapViewOfFile(shm, FILE_MAP_WRITE, 0, 0, byte_len);
            assert!(!ptr.is_null());
            std::ptr::write_bytes(ptr as *mut u8, 0xCC, byte_len);
            assert_ne!(UnmapViewOfFile(ptr), 0);
        }
        let sw_ev = json!({
            "method": "Coop.osrSurfaceFrame",
            "params": {
                "version": 1, "kind": "software", "generation": 1, "frameGeneration": 1,
                "pixelWidth": 96, "pixelHeight": 96, "scaleFactorMilli": 1500,
                "stride": 384, "byteLength": byte_len,
                "shmHandle": format!("0x{:x}", shm as usize), "duplicated": true
            }
        });
        assert!(pump.ingest_cdp_event(&router, &sw_ev)?);
        assert_eq!(
            pump.host().last_gpu_frame,
            Some(ImportedGpuFrameSummary::Software { width: 96, height: 96, bytes_presented: byte_len })
        );
        // SAFETY: `OwnedShmHandle` closed `shm` after `UnmapViewOfFile`; second CloseHandle must return 0!
        assert_eq!(unsafe { CloseHandle(shm) }, 0);
    }
    Ok(())
}

#[test]
fn hidpi_clipping_stale_resize_and_win32_ime_bridge() -> Result<(), Box<dyn std::error::Error>> {
    use coop_preview_engine::underlay::CssRect;
    use crate::underlay_host::SidecarSurfacePump;
    use crate::underlay_host::underlay_ime::{
        GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, ImeCompositionSnapshot, WM_CHAR,
        WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, Win32ImeBridge,
    };

    let mut pump = SidecarSurfacePump::default();
    let router = DesktopIpcRouter::new(Arc::new(LocalDesktopHostPort));

    // Apply 125% DPI slot with 38 DIP titlebar and a React Dialog portal occlusion rect.
    pump.apply_slot_payload(&json!({
        "shown": true, "generation": 1, "layoutRevision": 2, "dpr": 1.25,
        "rect": { "x": 0.0, "y": 38.0, "width": 800.0, "height": 600.0 },
        "occlusionRects": [{ "x": 100.0, "y": 100.0, "width": 200.0, "height": 150.0 }]
    }))?;
    let lease = pump.current_lease().ok_or("missing lease")?;
    assert_eq!((lease.slot_rect.y, lease.slot_rect.width, lease.slot_rect.height), (48, 1000, 750));
    assert!(!pump.hit_region_rects().is_empty());
    assert!(!pump.hit_region_rects().iter().any(|r| 150 >= r.x && 150 < r.x + r.width && 150 >= r.y && 150 < r.y + r.height));

    // Resize to 200% DPI -> bumps frameGeneration to 3; old 125% frame must be discarded!
    let next_gen = pump.bump_frame_generation_for_resize(
        CssRect { x: 0.0, y: 38.0, width: 800.0, height: 600.0 },
        2.0,
    )?;
    assert_eq!(next_gen, 3);
    assert_eq!(pump.current_lease().map(|l| (l.slot_rect.y, l.slot_rect.width, l.slot_rect.height)), Some((76, 1600, 1200)));
    let stale_125 = json!({
        "method": "Coop.osrSurfaceFrame",
        "params": {
            "version": 1, "kind": "dxgi", "generation": 1, "frameGeneration": 2,
            "pixelWidth": 1000, "pixelHeight": 750, "scaleFactor": 1.25,
            "sharedHandle": "0x3000", "fenceValue": "5", "synthetic": true
        }
    });
    assert!(!pump.ingest_cdp_event(&router, &stale_125)?);

    // OSR IME composition range changed at 200% DPI (slot y=76, caret 50,30 DIP -> 100, 76+60=136).
    let ime_range = json!({
        "method": "Coop.imeCompositionRangeChanged",
        "params": { "tabId": "primary", "caretRect": { "x": 50.0, "y": 30.0, "width": 2.0, "height": 20.0 } }
    });
    assert!(pump.ingest_cdp_event(&router, &ime_range)?);
    let placed = pump.ime().last_placement().ok_or("missing ime placement")?;
    assert_eq!((placed.composition_x, placed.composition_y), (100, 136));
    assert_eq!((placed.candidate_x, placed.candidate_y), (100, 176));

    // Win32 IME message sequence -> Coop.ime* JSON-RPC payloads.
    let mut bridge = Win32ImeBridge::default();
    assert!(bridge.translate_message_with_snapshot(WM_IME_STARTCOMPOSITION, 0, 0, &ImeCompositionSnapshot::default()).is_empty());
    assert!(bridge.is_composing());
    let comp_ev = bridge.translate_message_with_snapshot(
        WM_IME_COMPOSITION,
        0,
        GCS_COMPSTR | GCS_CURSORPOS,
        &ImeCompositionSnapshot { composition_text: Some("zhongwen".into()), cursor_pos: 5, result_text: None },
    );
    assert_eq!(comp_ev.len(), 1);
    assert_eq!(comp_ev[0]["method"], "Coop.imeSetComposition");
    assert_eq!(comp_ev[0]["params"]["cursorPos"], 5);
    let commit_ev = bridge.translate_message_with_snapshot(
        WM_IME_COMPOSITION,
        0,
        GCS_RESULTSTR,
        &ImeCompositionSnapshot { composition_text: None, cursor_pos: 0, result_text: Some("中文".into()) },
    );
    assert_eq!(commit_ev[0]["method"], "Coop.imeCommitText");
    assert_eq!(commit_ev[0]["params"]["text"], "中文");
    let end_ev = bridge.translate_message_with_snapshot(WM_IME_ENDCOMPOSITION, 0, 0, &ImeCompositionSnapshot::default());
    assert_eq!(end_ev[0]["method"], "Coop.imeFinishComposingText");
    // Surrogate pair (😀 = U+1F600 -> 0xD83D 0xDE00) via WM_CHAR.
    assert!(bridge.translate_message_with_snapshot(WM_CHAR, 0xD83D, 0, &ImeCompositionSnapshot::default()).is_empty());
    let emoji = bridge.translate_message_with_snapshot(WM_CHAR, 0xDE00, 0, &ImeCompositionSnapshot::default());
    assert_eq!(emoji[0]["params"]["text"], "😀");
    Ok(())
}
