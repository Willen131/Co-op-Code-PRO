use crate::{PreviewError, cdp_transport::*, operations::*, preflight::*, underlay::*};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    time::Duration,
};

type Test = Result<(), Box<dyn std::error::Error>>;

#[derive(Default)]
struct Host;
impl CompositionHost for Host {
    fn cancel_guest_capture(&mut self) -> Result<(), PreviewError> {
        Ok(())
    }
    fn set_root_visual_target(&mut self, frame: &Presentation) -> Result<(), PreviewError> {
        assert_eq!(frame.alpha_hole.map(|r| r.x), frame.lease.visible.then_some(15));
        Ok(())
    }
    fn copy_dxgi_shared_texture(&mut self, frame: &Presentation) -> Result<(), PreviewError> {
        self.set_root_visual_target(frame)
    }
    fn place_dmabuf_below_parent(&mut self, frame: &Presentation) -> Result<(), PreviewError> {
        self.set_root_visual_target(frame)
    }
    fn send_input(&mut self, x: i32, y: i32, _: GuestInput) -> Result<(), PreviewError> {
        assert_eq!((x, y), (10, 10));
        Ok(())
    }
}

#[test]
fn underlay_partial_updates_keep_bounds_scale_radius_and_occlusion() -> Test {
    let mut surface = Surface::new("a".into(), UnderlayBackend::Win32DirectCompositionCefDxgi, Host);
    let initial = json!({
        "tabId": "a", "generation": 3, "frameGeneration": 7, "dpr": 1.5,
        "rect": {"x": 10, "y": 38, "width": 200, "height": 80}, "cornerRadius": 8
    });
    assert_eq!(surface.apply_slot_payload(&initial)?, (3, 7));
    let bounds = IntRect { x: 15, y: 57, width: 300, height: 120 };
    let occluded = json!({"occlusionRects": [{"x": 10, "y": 38, "width": 200, "height": 80}]});
    assert_eq!(surface.apply_slot_payload(&occluded)?, (3, 8));
    assert!(surface.current_presentation().is_some_and(|p| p.input.is_empty()));
    surface.apply_slot_payload(&json!({"shown": false}))?;
    assert!(surface.current_lease().is_some_and(|l| !l.visible && l.slot_rect == bounds));
    assert!(surface.apply_slot_payload(&json!({"layoutRevision": 8, "radius": 0})).is_err());
    surface.apply_slot_payload(&json!({"shown": true}))?;
    let current = surface.current_presentation().ok_or("no presentation")?;
    assert!(current.lease.visible && current.input.is_empty());
    assert_eq!(current.lease.slot_rect, bounds);
    assert_eq!(current.lease.corner_radius, 12.0);
    surface.apply_slot_payload(&json!({"radius": 4, "occlusionRects": []}))?;
    let current = surface.current_presentation().ok_or("no presentation")?;
    assert_eq!(current.lease.corner_radius, 6.0);
    assert_eq!(current.input, [bounds]);
    Ok(())
}

#[test]
fn portal_occlusion_dpi_and_stale_input() -> Test {
    let bounds = CssRect {
        x: 8.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let mut slot = BrowserSurfaceSlot {
        tab_id: "a",
        generation: 2,
        revision: 1,
        bounds,
        viewport: bounds,
        clips: &[CssRect { x: 10., ..bounds }],
        dpr: 1.5,
        radius: 1.,
        visible: true,
        modal: false,
        portals: &[
            Portal {
                data_slot: "dialog-backdrop",
                z_index: 49,
                rect: bounds,
            },
            Portal {
                data_slot: "menu-popup",
                z_index: 50,
                rect: CssRect {
                    x: 12.1,
                    width: 2.5,
                    ..bounds
                },
            },
        ],
    };
    let wheel = GuestInput::Wheel {
        horizontal: 0,
        vertical: 10,
    };
    for backend in [
        UnderlayBackend::Win32DirectCompositionWebView2,
        UnderlayBackend::Win32DirectCompositionCefDxgi,
        UnderlayBackend::LinuxWaylandSubsurfacePlaceBelow,
    ] {
        let mut surface = Surface::new("a".into(), backend, Host);
        slot.revision = 1;
        slot.modal = false;
        surface.update(&slot)?;
        assert!(!surface.forward((2, 1), 14, 10, wheel)?);
        assert!(!surface.forward((2, 1), 18, 10, wheel)?);
        assert!(!surface.forward((2, 1), 21, 10, wheel)?);
        assert!(surface.forward((2, 1), 22, 10, wheel)?);
        assert!(!surface.forward((1, 1), 22, 10, wheel)?);
        slot.revision = 2;
        slot.modal = true;
        surface.update(&slot)?;
        assert!(!surface.forward((2, 2), 22, 10, wheel)?);
        assert!(surface.update(&slot).is_err());
    }
    Ok(())
}

#[tokio::test]
async fn pipe_matches_session_and_out_of_order_ids() -> Test {
    let ChromiumPipes {
        child_read,
        mut child_write,
        parent_read,
        parent_write,
    } = ChromiumPipes::new()?;
    let transport = CdpTransport::pipe(parent_read, parent_write)?;
    let mut events = transport.events(Some("a"))?;
    let peer = std::thread::spawn(move || -> std::io::Result<()> {
        let mut reader = BufReader::new(child_read);
        let mut buffer = Vec::new();
        for _ in 0..2 {
            buffer.clear();
            reader.read_until(0, &mut buffer)?;
            assert_eq!(buffer.pop(), Some(0));
            let request: Value = serde_json::from_slice(&buffer)?;
            assert_eq!(request["method"], "Page.enable");
        }
        child_write.write_all(b"{\"id\":1,\"sessionId\":\"b\",\"result\":false}\0")?;
        child_write.write_all(b"{\"method\":\"Page.loadEventFired\",\"sessionId\":\"a\"}\0")?;
        child_write.write_all(b"{\"id\":2,\"sessionId\":\"b\",\"result\":2}\0{\"id\":")?;
        child_write.write_all(b"1,\"sessionId\":\"a\",\"result\":1}\0")
    });
    let timeout = Duration::from_secs(3);
    let (a, b) = tokio::join!(biased;
        transport.call(Some("a"),"Page.enable",json!({}),timeout),
        transport.call(Some("b"),"Page.enable",json!({}),timeout)
    );
    assert_eq!(a?, 1);
    assert_eq!(b?, 2);
    assert_eq!(events.recv().await?["method"], "Page.loadEventFired");
    peer.join().map_err(|_| "pipe fixture failed")??;
    Ok(())
}

#[tokio::test]
async fn cef_frames_are_consumed_once_and_eof_releases_pending_calls() -> Test {
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (input, child_in) = tokio::io::duplex(512);
    let (mut child_out, output) = tokio::io::duplex(512);
    let (frames, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (control, mut io) = CefControl::attach(input, output, Some(Arc::new(move |frame| {
        let _ = frames.send(frame["params"]["frameGeneration"].clone());
    })));
    let mut events = control.events(None)?;
    let peer = async move {
        let mut reader = tokio::io::BufReader::new(child_in);
        let mut bytes = Vec::new();
        reader.read_until(0, &mut bytes).await?;
        assert_eq!(bytes.pop(), Some(0));
        child_out.write_all(b"{\"method\":\"Coop.osrSurfaceFrame\",\"params\":").await?;
        child_out.write_all(b"{\"frameGeneration\":3,\"synthetic\":true}}\0{\"method\":\"Page.loadEventFired\"}\0").await?;
        child_out.shutdown().await
    };
    let (call,done)=tokio::join!(
        control.call(None,"Page.enable",json!({}),Duration::from_secs(3)),peer
    );
    done?;
    assert!(matches!(call,Err(TransportError::Closed)));
    io.drained().await;
    assert_eq!(rx.try_recv()?,3);
    assert!(rx.try_recv().is_err());
    assert_eq!(events.try_recv()?["method"],"Page.loadEventFired");
    assert!(matches!(control.events(None),Err(TransportError::Closed)));
    Ok(())
}

struct Com(bool);
impl WebView2Com for Com {
    fn subscribe(&mut self, _: Receiver) -> Result<(), TransportError> {
        Ok(())
    }
    fn call_dev_tools_protocol_method(
        &self,
        _: Option<&str>,
        method: &str,
        _: String,
        done: Box<dyn FnOnce(Result<String, TransportError>) + Send>,
    ) -> Result<(), TransportError> {
        if !self.0 {
            return Err(TransportError::Closed);
        }
        if method == "Page.getFrameTree" {
            done(Ok(json!({"frameTree":{"frame":{}}}).to_string()));
        } else {
            done(Ok(json!("x".repeat(EVALUATE_LIMIT)).to_string()));
        }
        Ok(())
    }
}

#[tokio::test]
async fn com_handshake_and_result_limits() -> Test {
    for good in [true, false] {
        let transport = CdpTransport::webview(Box::new(Com(good)))?;
        let options = ProbeOptions {
            browser: Some(std::env::current_exe()?),
            wayland_subsurface: true,
        };
        let report = detect(options, &transport, None).await;
        assert_eq!(report.ready(), good, "{report:?}");
        if good {
            assert!(matches!(
                transport
                    .call(None, "Runtime.evaluate", json!({}), Duration::from_secs(1))
                    .await,
                Err(TransportError::Limit)
            ));
        } else {
            assert!(
                report
                    .diagnostics
                    .contains(&PreflightScenario::CdpHandshakeBlocked.issue())
            );
        }
    }
    Ok(())
}

#[test]
fn viewport_constraints_and_wire_names() -> Test {
    for (id, w, h) in PRESETS {
        let setting = viewport(&json!({"mode":"preset","preset":id,"orientation":"portrait"}))
            .ok_or("preset")?;
        assert_eq!(setting["height"], w.max(h));
        assert_eq!(setting["width"], w.min(h));
    }
    assert!(viewport(&json!({"mode":"freeform","width":3840,"height":2161})).is_none());
    assert!(viewport(&json!({"mode":"fill","preset":"iphone-se"})).is_none());
    assert_eq!(
        serde_json::from_value::<Ipc>(json!("desktop:preview-annotation-voice-event"))?,
        Ipc::AnnotationVoiceEvent
    );
    assert_eq!(
        serde_json::from_value::<Tool>(json!("coop_preview_list"))?,
        Tool::CoopPreviewList
    );
    Ok(())
}

#[tokio::test]
async fn pipe_timeout_late_reply_and_disconnect() -> Test {
    let (transport, launch) = CdpTransport::launch(Ok)?;
    assert_eq!(launch.switch, PIPE_SWITCH);
    assert_eq!((launch.read.0, launch.write.0), (3, 4));
    let mut writer = launch.write.1;
    let timeout = transport
        .call(None, "Page.enable", json!({}), Duration::from_millis(1))
        .await;
    assert!(matches!(timeout, Err(TransportError::Timeout)));
    writer.write_all(b"{\"id\":1,\"result\":{}}\0")?;
    drop(writer);
    assert!(matches!(
        transport
            .call(None, "Page.enable", json!({}), Duration::from_secs(2))
            .await,
        Err(TransportError::Closed)
    ));
    Ok(())
}

#[test]
fn cef_surface_frame_delivers_gpu_payload_and_ignores_software() -> Test {
    #[derive(Default)]
    struct GpuCaptureHost {
        dxgi_seen: Vec<(u64, u64, u64)>,
        dmabuf_seen: Vec<(u32, usize)>,
    }
    impl CompositionHost for GpuCaptureHost {
        fn cancel_guest_capture(&mut self) -> Result<(), PreviewError> {
            Ok(())
        }
        fn set_root_visual_target(&mut self, _: &Presentation) -> Result<(), PreviewError> {
            Ok(())
        }
        fn copy_dxgi_shared_texture(&mut self, _: &Presentation) -> Result<(), PreviewError> {
            Ok(())
        }
        fn place_dmabuf_below_parent(&mut self, _: &Presentation) -> Result<(), PreviewError> {
            Ok(())
        }
        fn send_input(&mut self, _: i32, _: i32, _: GuestInput) -> Result<(), PreviewError> {
            Ok(())
        }
        fn import_cef_gpu_frame(
            &mut self,
            _: &Presentation,
            gpu: CefGpuSurfaceFrame,
        ) -> Result<(), PreviewError> {
            match gpu {
                CefGpuSurfaceFrame::DxgiSharedTexture {
                    handle,
                    fence_value,
                    keyed_mutex_sequence,
                    ..
                } => self
                    .dxgi_seen
                    .push((handle.raw(), fence_value, keyed_mutex_sequence)),
                CefGpuSurfaceFrame::SoftwareSharedMemory { .. } => {}
                CefGpuSurfaceFrame::WaylandDmaBuf {
                    drm_fourcc, planes, ..
                } => self.dmabuf_seen.push((drm_fourcc, planes.len())),
            }
            Ok(())
        }
    }

    let bounds = CssRect {
        x: 0.0,
        y: 0.0,
        width: 120.0,
        height: 80.0,
    };
    let slot = BrowserSurfaceSlot {
        tab_id: "tab-cef",
        generation: 3,
        revision: 5,
        bounds,
        viewport: bounds,
        clips: &[],
        dpr: 1.0,
        radius: 0.0,
        visible: true,
        modal: false,
        portals: &[],
    };
    let mut surface = Surface::new(
        "tab-cef".into(),
        UnderlayBackend::Win32DirectCompositionCefDxgi,
        GpuCaptureHost::default(),
    );
    surface.update(&slot)?;

    let sw = json!({"method":"Coop.osrSurfaceFrame","params":{"version":1,"kind":"software","generation":3,"layoutRevision":5}});
    assert!(!surface.ingest_cef_surface_frame(&sw, false)?);

    let dxgi = json!({"method":"Coop.osrSurfaceFrame","params":{"version":1,"kind":"dxgi","generation":3,"layoutRevision":5,"sharedHandle":"4096","fenceValue":"7","keyedMutexSequence":"7","duplicated":true}});
    assert!(surface.ingest_cef_surface_frame(&dxgi, false)?);
    assert_eq!(surface.host().dxgi_seen, vec![(4096, 7, 7)]);

    let dmabuf = json!({"method":"Coop.osrSurfaceFrame","params":{"version":1,"kind":"dma-buf","generation":3,"layoutRevision":5,"drmFourcc":875713089,"modifier":"0","placeBelowRevision":5,"planes":[{"fd":-1,"stride":480,"offset":0,"planeIndex":0}]}});
    assert!(surface.ingest_cef_surface_frame(&dmabuf, false).is_err());
    assert!(surface.ingest_cef_surface_frame_with_fds(&dmabuf, false, &[-1]).is_err());
    assert!(surface.ingest_cef_surface_frame_with_fds(&dmabuf, false, &[19])?);
    assert_eq!(surface.host().dmabuf_seen, vec![(875713089, 1)]);

    let mut wire = [0u8; crate::dmabuf_scm::WAYLAND_DMABUF_WIRE_BYTES];
    wire[0..4].copy_from_slice(&1u32.to_le_bytes());
    wire[4..8].copy_from_slice(&2u32.to_le_bytes());
    wire[8..12].copy_from_slice(&(crate::dmabuf_scm::WAYLAND_DMABUF_WIRE_BYTES as u32).to_le_bytes());
    wire[24..32].copy_from_slice(&3u64.to_le_bytes());
    wire[32..40].copy_from_slice(&5u64.to_le_bytes());
    wire[68..72].copy_from_slice(&(-1i32).to_le_bytes());
    wire[72..76].copy_from_slice(&0u32.to_le_bytes());
    wire[76..80].copy_from_slice(&1u32.to_le_bytes());
    crate::dmabuf_scm::validate_dmabuf_wire_plane(&wire, 0, 1, 3, 5)?;
    assert!(crate::dmabuf_scm::validate_dmabuf_wire_plane(&wire, 0, 1, 3, 6).is_err());
    wire[4..8].copy_from_slice(&1u32.to_le_bytes());
    assert!(crate::dmabuf_scm::validate_dmabuf_wire_plane(&wire, 0, 1, 3, 5).is_err());

    let stale = json!({"method":"Coop.osrSurfaceFrame","params":{"version":1,"kind":"dxgi","generation":3,"layoutRevision":4,"sharedHandle":"4096","fenceValue":"8"}});
    assert!(!surface.ingest_cef_surface_frame(&stale, false)?);

    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn CreateEventW(
                attrs: *const std::ffi::c_void,
                manual_reset: i32,
                initial_state: i32,
                name: *const u16,
            ) -> *mut std::ffi::c_void;
            fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
        }
        // SAFETY: Creates an anonymous manual-reset Win32 Event owned by this process.
        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!ev.is_null());
        let raw_str = (ev as usize as u64).to_string();
        let stale_real = json!({
            "method": "Coop.osrSurfaceFrame",
            "params": {
                "version": 1,
                "kind": "dxgi",
                "generation": 3,
                "layoutRevision": 4,
                "sharedHandle": raw_str,
                "fenceValue": "9",
                "duplicated": true
            }
        });
        assert!(!surface.ingest_cef_surface_frame(&stale_real, true)?);
        // SAFETY: `OwnedDxgiHandle::drop` already closed `ev` on stale early-return, so a second CloseHandle returns 0.
        let second_close = unsafe { CloseHandle(ev) };
        assert_eq!(second_close, 0);
    }
    Ok(())
}

#[test]
fn hidpi_clipping_38dip_titlebar_and_modal_hit_test_125_150_200() -> Test {
    let compositor = UnderlayCompositor {
        backend: UnderlayBackend::Win32DirectCompositionCefDxgi,
    };
    let cases = [
        (1.0_f64, 38_i32, 1280_i32, 720_i32),
        (1.25_f64, 48_i32, 1600_i32, 900_i32),
        (1.5_f64, 57_i32, 1920_i32, 1080_i32),
        (2.0_f64, 76_i32, 2560_i32, 1440_i32),
    ];
    for (dpr, expected_y, expected_w, expected_h) in cases {
        let bounds = CssRect { x: 0.0, y: 38.0, width: 1280.0, height: 720.0 };
        let viewport = CssRect { x: 0.0, y: 0.0, width: 1280.0, height: 758.0 };
        let dialog = Portal {
            data_slot: "dialog-popup",
            z_index: 50,
            rect: CssRect { x: 100.0, y: 100.0, width: 200.0, height: 150.0 },
        };
        let slot = BrowserSurfaceSlot {
            tab_id: "hidpi",
            generation: 1,
            revision: 1,
            bounds,
            viewport,
            clips: &[CssRect { x: 0.0, y: 38.0, width: 1280.0, height: 720.0 }],
            dpr,
            radius: 0.0,
            visible: true,
            modal: false,
            portals: &[dialog],
        };
        let pres = compositor.layout(&slot)?;
        assert_eq!(pres.lease.slot_rect, IntRect { x: 0, y: expected_y, width: expected_w, height: expected_h });
        assert_eq!(pres.lease.clip_rect, pres.lease.slot_rect);
        // Titlebar row above `expected_y` must never be hit-tested by underlay.
        let hit = |px: i32, py: i32| {
            pres.input.iter().any(|r| px >= r.x && px < r.x + r.width && py >= r.y && py < r.y + r.height)
        };
        assert!(!hit(10, expected_y - 1));
        assert!(hit(10, expected_y));
        // Inside React Dialog portal (100..300, 100..250 DIP) must be occluded with 0px drift.
        let dlg_x = (100.0 * dpr).floor() as i32;
        let dlg_y = (100.0 * dpr).floor() as i32;
        assert!(!hit(dlg_x, dlg_y));
        assert!(hit(dlg_x - 1, dlg_y));
    }
    Ok(())
}

#[test]
fn resize_frame_generation_discard_and_software_shm_handle_raii() -> Test {
    use crate::underlay_fallback::{DxgiAdapterLuid, SoftwareFrameBacking};

    #[derive(Default)]
    struct SwCaptureHost {
        sw_frames: Vec<(u32, u32, usize)>,
        dxgi_luids: Vec<Option<DxgiAdapterLuid>>,
    }
    impl CompositionHost for SwCaptureHost {
        fn cancel_guest_capture(&mut self) -> Result<(), PreviewError> { Ok(()) }
        fn set_root_visual_target(&mut self, _: &Presentation) -> Result<(), PreviewError> { Ok(()) }
        fn copy_dxgi_shared_texture(&mut self, _: &Presentation) -> Result<(), PreviewError> { Ok(()) }
        fn place_dmabuf_below_parent(&mut self, _: &Presentation) -> Result<(), PreviewError> { Ok(()) }
        fn send_input(&mut self, _: i32, _: i32, _: GuestInput) -> Result<(), PreviewError> { Ok(()) }
        fn import_cef_gpu_frame(&mut self, _: &Presentation, gpu: CefGpuSurfaceFrame) -> Result<(), PreviewError> {
            match gpu {
                CefGpuSurfaceFrame::SoftwareSharedMemory { backing, pixel_width, pixel_height, .. } => {
                    let len = match backing {
                        SoftwareFrameBacking::SharedMemory { byte_length, .. }
                        | SoftwareFrameBacking::InlineBgraBase64 { byte_length, .. } => byte_length,
                    };
                    self.sw_frames.push((pixel_width, pixel_height, len));
                }
                CefGpuSurfaceFrame::DxgiSharedTexture { adapter_luid, .. } => {
                    self.dxgi_luids.push(adapter_luid);
                }
                CefGpuSurfaceFrame::WaylandDmaBuf { .. } => {}
            }
            Ok(())
        }
    }

    let bounds = CssRect { x: 0.0, y: 38.0, width: 400.0, height: 200.0 };
    let slot = BrowserSurfaceSlot {
        tab_id: "resize-tab", generation: 1, revision: 10,
        bounds, viewport: CssRect { x: 0.0, y: 0.0, width: 800.0, height: 600.0 },
        clips: &[], dpr: 1.5, radius: 0.0, visible: true, modal: false, portals: &[],
    };
    let mut surface = Surface::new("resize-tab".into(), UnderlayBackend::Win32DirectCompositionCefDxgi, SwCaptureHost::default());
    surface.update(&slot)?;
    // Physical size is 600x300 @ 1500 milli. Wrong dimensions or stale frameGeneration must discard!
    let wrong_dim = json!({"method":"Coop.osrSurfaceFrame","params":{"version":1,"kind":"dxgi","generation":1,"frameGeneration":10,"pixelWidth":400,"pixelHeight":200,"scaleFactorMilli":1500,"sharedHandle":"0x1234","fenceValue":"1","synthetic":true}});
    assert!(!surface.ingest_cef_surface_frame(&wrong_dim, false)?);
    let wrong_dpi = json!({"method":"Coop.osrSurfaceFrame","params":{"version":1,"kind":"dxgi","generation":1,"frameGeneration":10,"pixelWidth":600,"pixelHeight":300,"scaleFactor":1.25,"sharedHandle":"0x1234","fenceValue":"1","synthetic":true}});
    assert!(!surface.ingest_cef_surface_frame(&wrong_dpi, false)?);
    let ok_dxgi = json!({"method":"Coop.osrSurfaceFrame","params":{"version":1,"kind":"dxgi","generation":1,"frameGeneration":10,"pixelWidth":600,"pixelHeight":300,"scaleFactor":1.5,"luidLow":12345,"luidHigh":0,"sharedHandle":"0x1234","fenceValue":"2","synthetic":true}});
    assert!(surface.ingest_cef_surface_frame(&ok_dxgi, false)?);
    assert_eq!(surface.host().dxgi_luids, vec![Some(DxgiAdapterLuid::new(12345, 0))]);
    let ok_b64 = json!({"method":"Coop.osrSurfaceFrame","params":{"version":1,"kind":"software","generation":1,"frameGeneration":10,"pixelWidth":600,"pixelHeight":300,"scaleFactorMilli":1500,"stride":2400,"byteLength":4,"bgraBase64":"AAAA"}});
    assert!(surface.ingest_cef_surface_frame(&ok_b64, false)?);
    assert_eq!(surface.host().sw_frames, vec![(600, 300, 4)]);
    Ok(())
}

#[test]
fn ime_rpc_encoding_and_hidpi_caret_coordinate_transform() -> Test {
    use crate::underlay_fallback::{DxgiAdapterLuid, RenderFallbackMode, set_render_mode_cdp_payload};
    use crate::underlay_ime::{
        ImeCaretRect, ImeCoordinateSpace, ime_cancel_composition_rpc, ime_commit_text_rpc,
        ime_finish_composing_rpc, ime_set_composition_rpc, parse_ime_composition_range_changed,
        transform_osr_caret_to_host_physical,
    };

    let luid = DxgiAdapterLuid::from_cli_arg("0x1a2b:-1").ok_or("luid parse")?;
    assert_eq!(luid, DxgiAdapterLuid::new(0x1a2b, -1));
    assert_eq!(luid.to_cli_arg(), "6699:-1");
    assert_eq!(set_render_mode_cdp_payload(RenderFallbackMode::SoftwareShm)["params"]["mode"], "software");

    assert_eq!(ime_set_composition_rpc("你好", 2, 2, 2, None, None)["method"], "Coop.imeSetComposition");
    assert_eq!(ime_commit_text_rpc("世界", None, None, 0)["method"], "Coop.imeCommitText");
    assert_eq!(ime_finish_composing_rpc(false)["method"], "Coop.imeFinishComposingText");
    assert_eq!(ime_cancel_composition_rpc()["method"], "Coop.imeCancelComposition");

    let ev = json!({
        "method": "Coop.imeCompositionRangeChanged",
        "params": { "tabId": "t1", "caretRect": { "x": 100.0, "y": 40.0, "width": 2.0, "height": 20.0 } }
    });
    let parsed = parse_ime_composition_range_changed(&ev).ok_or("parse ime range")?;
    assert_eq!(parsed.coordinate_space, ImeCoordinateSpace::Dip);

    for (dpr, slot_y, exp_x, exp_cand_y) in [
        (1.0, 38, 100, 98),
        (1.25, 48, 125, 123),
        (1.5, 57, 150, 147),
        (2.0, 76, 200, 196),
    ] {
        let lease = SurfaceLease {
            tab_id: "t1".into(),
            generation: 1,
            layout_revision: 1,
            slot_rect: IntRect { x: 0, y: slot_y, width: (1280.0 * dpr) as i32, height: (720.0 * dpr) as i32 },
            clip_rect: IntRect { x: 0, y: slot_y, width: (1280.0 * dpr) as i32, height: (720.0 * dpr) as i32 },
            dpr,
            corner_radius: 0.0,
            visible: true,
        };
        let placed = transform_osr_caret_to_host_physical(&lease, parsed.caret_rect, parsed.coordinate_space)
            .ok_or("transform caret")?;
        assert_eq!((placed.candidate_x, placed.candidate_y), (exp_x, exp_cand_y));
        assert_eq!(placed.composition_y, exp_cand_y - (20.0 * dpr).round() as i32);
    }
    // Negative OSR caret is clamped inside clip_rect (never overlapping the 38 DIP titlebar).
    let lease_150 = SurfaceLease {
        tab_id: "t1".into(), generation: 1, layout_revision: 1,
        slot_rect: IntRect { x: 0, y: 57, width: 1920, height: 1080 },
        clip_rect: IntRect { x: 0, y: 57, width: 1920, height: 1080 },
        dpr: 1.5, corner_radius: 0.0, visible: true,
    };
    let clamped = transform_osr_caret_to_host_physical(
        &lease_150,
        ImeCaretRect { x: -10.0, y: -20.0, width: 2.0, height: 18.0 },
        ImeCoordinateSpace::Dip,
    )
    .ok_or("clamped")?;
    assert_eq!(clamped.composition_y, 57);
    Ok(())
}

#[cfg(windows)]
#[test]
fn win32_stale_software_shm_handle_is_closed_on_discard() -> Test {
    unsafe extern "system" {
        fn CreateFileMappingW(
            file: *mut std::ffi::c_void,
            attrs: *const std::ffi::c_void,
            protect: u32,
            max_high: u32,
            max_low: u32,
            name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }
    const PAGE_READWRITE: u32 = 0x04;
    let invalid_file = usize::MAX as *mut std::ffi::c_void;
    // SAFETY: Creates an anonymous 4 KiB page-file-backed section owned by this process.
    let shm = unsafe { CreateFileMappingW(invalid_file, std::ptr::null(), PAGE_READWRITE, 0, 4096, std::ptr::null()) };
    assert!(!shm.is_null());
    let bounds = CssRect { x: 15.0, y: 0.0, width: 100.0, height: 100.0 };
    let slot = BrowserSurfaceSlot {
        tab_id: "shm-leak", generation: 1, revision: 5,
        bounds, viewport: bounds, clips: &[], dpr: 1.0, radius: 0.0,
        visible: true, modal: false, portals: &[],
    };
    let mut surface = Surface::new("shm-leak".into(), UnderlayBackend::Win32DirectCompositionCefDxgi, Host);
    surface.update(&slot)?;
    let stale_shm = json!({
        "method": "Coop.osrSurfaceFrame",
        "params": {
            "version": 1, "kind": "software", "generation": 1, "frameGeneration": 4,
            "pixelWidth": 100, "pixelHeight": 100, "stride": 400, "byteLength": 4096,
            "shmHandle": format!("0x{:x}", shm as usize), "duplicated": true
        }
    });
    assert!(!surface.ingest_cef_surface_frame(&stale_shm, true)?);
    // SAFETY: RAII `OwnedShmHandle` already closed `shm` on stale discard; second CloseHandle must return 0.
    let second_close = unsafe { CloseHandle(shm) };
    assert_eq!(second_close, 0);
    Ok(())
}

#[test]
fn dmabuf_raii_closes_ancillary_fds_on_stale_and_dimension_mismatch() -> Result<(), PreviewError> {
    struct NoopHost;
    impl CompositionHost for NoopHost {
        fn cancel_guest_capture(&mut self) -> Result<(), PreviewError> { Ok(()) }
        fn set_root_visual_target(&mut self, _: &Presentation) -> Result<(), PreviewError> { Ok(()) }
        fn copy_dxgi_shared_texture(&mut self, _: &Presentation) -> Result<(), PreviewError> { Ok(()) }
        fn place_dmabuf_below_parent(&mut self, _: &Presentation) -> Result<(), PreviewError> { Ok(()) }
        fn send_input(&mut self, _: i32, _: i32, _: GuestInput) -> Result<(), PreviewError> { Ok(()) }
    }
    let bounds = CssRect { x: 0.0, y: 0.0, width: 120.0, height: 80.0 };
    let slot = BrowserSurfaceSlot {
        tab_id: "dmabuf-raii", generation: 2, revision: 9,
        bounds, viewport: bounds, clips: &[], dpr: 1.0, radius: 0.0,
        visible: true, modal: false, portals: &[],
    };
    let mut surface = Surface::new(
        "dmabuf-raii".into(),
        UnderlayBackend::LinuxWaylandSubsurfacePlaceBelow,
        NoopHost,
    );
    surface.update(&slot)?;

    let _ = crate::underlay_fallback::take_test_dropped_ancillary_fds();
    // Stale layoutRevision early return must still drop and close all owned FDs.
    let stale_dmabuf = json!({
        "method": "Coop.osrSurfaceFrame",
        "params": {
            "version": 1, "kind": "dma-buf", "generation": 2, "layoutRevision": 8,
            "drmFourcc": 875713089, "modifier": "0", "placeBelowRevision": 8,
            "planes": [{"fd": -1, "stride": 480, "offset": 0, "planeIndex": 0}]
        }
    });
    let owned_stale = crate::dmabuf_scm::ReceivedDmaBufFds::from_raw_fds(vec![41, 42]);
    assert!(!surface.ingest_cef_surface_frame_with_owned_fds(&stale_dmabuf, true, owned_stale)?);
    assert_eq!(crate::underlay_fallback::take_test_dropped_ancillary_fds(), vec![41, 42]);

    // Dimension mismatch early return must also drop and close all owned FDs.
    let mismatch_dmabuf = json!({
        "method": "Coop.osrSurfaceFrame",
        "params": {
            "version": 1, "kind": "dma-buf", "generation": 2, "layoutRevision": 9,
            "pixelWidth": 640, "pixelHeight": 480,
            "drmFourcc": 875713089, "modifier": "0", "placeBelowRevision": 9,
            "planes": [{"fd": -1, "stride": 2560, "offset": 0, "planeIndex": 0}]
        }
    });
    let owned_mismatch = crate::dmabuf_scm::ReceivedDmaBufFds::from_raw_fds(vec![51]);
    assert!(!surface.ingest_cef_surface_frame_with_owned_fds(&mismatch_dmabuf, true, owned_mismatch)?);
    assert_eq!(crate::underlay_fallback::take_test_dropped_ancillary_fds(), vec![51]);
    Ok(())
}

#[test]
fn cmsg_parser_rejects_wraparound_cmsg_len_without_overflow() {
    let mut ctrl = [0u8; 64];
    let bad_len = usize::MAX - 2;
    ctrl[0..std::mem::size_of::<usize>()].copy_from_slice(&bad_len.to_ne_bytes());
    let mut fds = Vec::new();
    let count = crate::dmabuf_scm::parse_cmsg_rights_fds(&ctrl, ctrl.len(), 1, 1, &mut fds);
    assert_eq!(count, 0);
    assert!(fds.is_empty());
    assert_eq!(crate::dmabuf_scm::cmsg_align_checked(usize::MAX), None);
}
