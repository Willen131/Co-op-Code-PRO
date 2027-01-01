use super::*;

#[test]
fn error_enum_formats_its_message() {
    let error = DesktopOsError::PlatformUnsupported {
        capability: String::from("snap_layouts"),
    };
    assert_eq!(
        error.to_string(),
        "capability unsupported on this platform: snap_layouts"
    );
    assert!(format!("{error:?}").contains("PlatformUnsupported"));
}

#[test]
fn titlebar_uses_linear_srgb_and_the_exact_cutoff() {
    let appearance = TitlebarAppearance {
        bg_argb: 0xff33_6cf3,
        caption_buttons_width_dip: std::num::NonZeroU32::MIN,
    };
    assert_eq!(appearance.height_dip(), 38);
    assert!((relative_luminance(appearance.bg_argb) - 0.17899996235913943).abs() < 1e-12);
    assert_eq!(appearance.symbol_rgb(), 0xf1f1f3);
    assert_eq!(symbol_rgb(0x0068_7597), 0x18181b);
    assert_eq!(symbol_rgb(0xff00_0000), 0xf1f1f3);
    assert_eq!(symbol_rgb(0x00ff_ffff), 0x18181b);
    assert!((relative_luminance(0x0a0a0a) - 10.0 / (255.0 * 12.92)).abs() < 1e-12);
}

#[test]
fn fit_preserves_aspect_and_nonzero_dimensions_without_upscaling() {
    let fit = |width, height| {
        CaptureRect {
            x: -100,
            y: 10,
            width,
            height,
        }
        .image_size()
    };
    assert_eq!(fit(640, 480), Ok((640, 480)));
    assert_eq!(fit(3840, 2160), Ok((2560, 1440)));
    assert_eq!(fit(2001, 3200), Ok((1001, 1600)));
    assert_eq!(fit(1, u32::MAX), Ok((1, 1600)));
    assert_eq!(fit(u32::MAX, 1), Ok((2560, 1)));
    assert!(fit(0, 100).is_err());
    assert!(fit(100, 0).is_err());
}

#[test]
fn uia_limits_are_inclusive_and_count_utf8_bytes() -> Result<(), DesktopOsError> {
    let json = format!("\"{}\"", "é".repeat(15_999));
    let payload = UiaAccessibilityPayload::new(json.clone(), 10_000, true)?;
    assert_eq!(payload.tree_json().len(), 32_000);
    assert_eq!(payload.node_count(), 10_000);
    assert!(payload.truncated);
    assert_eq!(
        UiaAccessibilityPayload::new(json + " ", 1, false),
        Err(DesktopOsError::AccessibilityLimit)
    );
    assert_eq!(
        UiaAccessibilityPayload::new("{}".into(), 10_001, false),
        Err(DesktopOsError::AccessibilityLimit)
    );
    Ok(())
}

#[test]
fn bitrate_rounds_half_up_and_clamps_without_overflow() {
    assert_eq!(calculate_bitrate(640, 480, 30), 2_500_000);
    assert_eq!(calculate_bitrate(1920, 1080, 30), 3_110_400);
    assert_eq!(calculate_bitrate(1920, 1080, 60), 6_220_800);
    assert_eq!(calculate_bitrate(2001, 1001, 30), 3_004_502);
    assert_eq!(calculate_bitrate(u32::MAX, u32::MAX, 60), 50_000_000);
    assert!(RecorderFps::try_from(24).is_err());
    assert_eq!(RecorderFps::try_from(60), Ok(RecorderFps::Fps60));
}

#[test]
fn bridge_accepts_only_canonical_desktop_origins() {
    for origin in [DesktopOrigin::Localhost, DesktopOrigin::App] {
        assert_eq!(origin.as_str().parse::<DesktopOrigin>(), Ok(origin));
        assert_eq!(DesktopOrigin::try_from(origin.as_str()), Ok(origin));
    }
    for input in [
        "http://coop-code.localhost.example",
        "coop-code://app/path",
        "coop-code://app@evil.test",
        "http://coop-code.localhost:8080",
        "https://coop-code.localhost",
        "",
    ] {
        assert_eq!(
            input.parse::<DesktopOrigin>(),
            Err(DesktopOsError::InvalidOrigin)
        );
        assert_eq!(
            DesktopOrigin::try_from(input),
            Err(DesktopOsError::InvalidOrigin)
        );
    }
}

#[test]
fn modifier_pair_triggers_once_per_press() {
    let mut detector = ModifierPairDetector::default();
    let edges = [false, true, true, false, true, false].map(|down| detector.sample(down));
    assert_eq!(edges, [false, true, false, false, true, false]);
}

#[test]
fn webauthn_pins_the_origin_and_rechecks_the_host_document() -> Result<(), DesktopOsError> {
    for (origin, rp, other) in [
        (DesktopOrigin::App, "app", "coop-code.localhost"),
        (DesktopOrigin::Localhost, "coop-code.localhost", "app"),
    ] {
        assert_eq!(origin.validate_rp_id(rp), Ok(()));
        for invalid in [other, "localhost", "app\0", "app.", "example.com", ""] {
            assert_eq!(
                origin.validate_rp_id(invalid),
                Err(DesktopOsError::InvalidOrigin)
            );
        }
    }
    let mut get = GetAssertionRequest {
        request: WebAuthnRequest {
            parent_hwnd: std::num::NonZeroUsize::MIN,
            origin: DesktopOrigin::App,
            rp_id: "app".into(),
            challenge: vec![0xfb, 0xff],
            timeout_ms: 5000,
            require_user_verification: true,
        },
        allow_credentials: vec![],
    };
    assert_eq!(
        native_auth::client_data(&get.request, false)?,
        br#"{"type":"webauthn.get","challenge":"-_8","origin":"coop-code://app","crossOrigin":false}"#
    );
    let bridge = WebAuthnBridge::new(&|_, _| false);
    assert!(matches!(
        bridge.get_assertion(&get),
        Err(DesktopOsError::WindowChanged)
    ));
    get.request.rp_id = "evil.test".into();
    assert!(matches!(
        bridge.get_assertion(&get),
        Err(DesktopOsError::InvalidOrigin)
    ));
    Ok(())
}

#[test]
fn invalid_window_is_rejected_before_accessibility_traversal() {
    let meta = WindowMetadata {
        window_id: std::num::NonZeroUsize::new(usize::MAX),
        process_id: std::num::NonZeroU32::new(1),
        bounds: CaptureRect {
            x: 0,
            y: 0,
            width: 20,
            height: 10,
        },
        image_width: 20,
        image_height: 10,
        title: String::new(),
    };
    let result = DesktopCaptureEngine.uia_extract_tree(&meta);
    #[cfg(windows)]
    assert_eq!(result, Err(DesktopOsError::WindowChanged));
    #[cfg(not(windows))]
    assert!(matches!(
        result,
        Err(DesktopOsError::PlatformUnsupported { .. })
    ));
}

#[test]
fn webauthn_version_is_nonzero_when_available() {
    match WebAuthnBridge::api_version() {
        Ok(version) => assert!(cfg!(windows) && version > 0),
        Err(error) => assert!(matches!(error, DesktopOsError::PlatformUnsupported { .. })),
    }
}

#[test]
fn null_buffer_with_nonzero_size_returns_empty_slice() {
    let buffer = native::Buffer::from_raw_for_test(std::ptr::null_mut(), 64);
    assert!(buffer.bytes().is_empty());
}
