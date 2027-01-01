use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::Arc;

use coop_desktop::bridge_script::{
    BootSnapshot, COOP_BOOT_GLOBAL, DESKTOP_BRIDGE_GLOBAL, encode_boot_json,
    generate_bridge_script,
};
use coop_desktop::ipc_router::{
    ALL_DESKTOP_IPC_CHANNELS, DesktopHostPort, DesktopIpcRouter, GET_APP_BRANDING_CHANNEL,
    GET_CLIENT_SETTINGS_CHANNEL, GET_LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANNEL,
    GET_LOCAL_ENVIRONMENT_ENABLED_CHANNEL, GET_PREFERRED_SYSTEM_LANGUAGES_CHANNEL,
    GET_PRIMARY_PASTE_ENABLED_CHANNEL, GET_SNAP_SHOT_STATE_CHANNEL, GET_SYSTEM_LOCALE_CHANNEL,
    GET_WINDOW_FULLSCREEN_STATE_CHANNEL, IpcError, IpcSenderContext, IpcSubsystem, IpcTransport,
    MAC_PERMISSION_HELPER_CHANNEL, PREVIEW_CLOSE_TAB_CHANNEL, PREVIEW_CREATE_TAB_CHANNEL,
    PREVIEW_GET_CONFIG_CHANNEL, PREVIEW_IMPORT_COOKIES_CHANNEL, PREVIEW_IMPORT_SOURCES_CHANNEL,
    PREVIEW_RECORDING_START_CHANNEL, SET_CHAT_WORKSPACE_CHANNEL,
    SET_WINDOW_CONTROLS_APPEARANCE_CHANNEL, SSH_PASSWORD_PROMPT_CANCELLED_RESULT,
    TRUSTED_ORIGINS, WINDOW_FULLSCREEN_STATE_CHANNEL, WINDOW_HIDDEN_STATE_CHANNEL, all_routes, classify_route,
    is_trusted_origin, preview_ipc_from_channel,
};
use coop_extension_mgr::{
    BrowserEngineBackend, BrowserEngineKind, EngineSnapshot, ExtensionError, HotSwapController,
    HotSwapOutcome,
};
use coop_ffi_desktop_os::{
    CAPTURE_MAX_HEIGHT, CAPTURE_MAX_WIDTH, DesktopOrigin, DesktopOsError, GetAssertionRequest,
    MakeCredentialRequest, NativeWebAuthnBridgePort, TITLEBAR_HEIGHT_DIP, UIA_MAX_NODES,
    UIA_MAX_UTF8_BYTES, WebAuthnAssertion, WebAuthnAttestation, WebAuthnRequest,
};
use parking_lot::Mutex;
use serde_json::{Value, json};

#[derive(Default)]
struct RecordingHost {
    calls: Mutex<Vec<(String, String, Value)>>,
}

impl RecordingHost {
    fn push(&self, kind: &str, ch: &str, payload: &Value) {
        self.calls
            .lock()
            .push((kind.to_owned(), ch.to_owned(), payload.clone()));
    }
}

impl DesktopHostPort for RecordingHost {
    fn read_sync_getter(&self, channel: &str) -> Result<Value, IpcError> {
        self.push("sync", channel, &Value::Null);
        Ok(json!({ "channel": channel }))
    }
    fn invoke_host(&self, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        self.push("host", channel, payload);
        Ok(payload.clone())
    }
    fn handle_one_way(&self, channel: &str, payload: &Value) -> Result<(), IpcError> {
        self.push("send", channel, payload);
        Ok(())
    }
    fn emit_event(&self, channel: &str, payload: &Value) -> Result<(), IpcError> {
        self.push("push", channel, payload);
        Ok(())
    }
    fn invoke_desktop_os(&self, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        self.push("os", channel, payload);
        Ok(payload.clone())
    }
    fn invoke_extension(&self, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        self.push("ext", channel, payload);
        Ok(json!({ "channel": channel, "ok": true }))
    }
}

struct StubBackend {
    kind: BrowserEngineKind,
}

impl BrowserEngineBackend for StubBackend {
    fn kind(&self) -> BrowserEngineKind {
        self.kind
    }
    fn snapshot(&self) -> Result<EngineSnapshot, ExtensionError> {
        Ok(EngineSnapshot::default())
    }
    fn drain(&self) -> Result<(), ExtensionError> {
        Ok(())
    }
    fn start(&self) -> Result<(), ExtensionError> {
        Ok(())
    }
    fn restore(&self, _snapshot: &EngineSnapshot) -> Result<(), ExtensionError> {
        Ok(())
    }
    fn stop(&self) -> Result<(), ExtensionError> {
        Ok(())
    }
}

struct StubWebAuthn;

impl NativeWebAuthnBridgePort for StubWebAuthn {
    fn make_credential(
        &self,
        _request: &MakeCredentialRequest,
    ) -> Result<WebAuthnAttestation, DesktopOsError> {
        Ok(WebAuthnAttestation {
            credential_id: vec![1, 2, 3],
            client_data_json: b"{}".to_vec(),
            attestation_object: vec![4, 5],
        })
    }
    fn get_assertion(
        &self,
        _request: &GetAssertionRequest,
    ) -> Result<WebAuthnAssertion, DesktopOsError> {
        Ok(WebAuthnAssertion {
            credential_id: vec![1, 2, 3],
            client_data_json: b"{}".to_vec(),
            authenticator_data: vec![6],
            signature: vec![7, 8],
            user_handle: None,
        })
    }
}

#[test]
fn route_table_covers_all_142_channels_and_sentinel() {
    assert_eq!(ALL_DESKTOP_IPC_CHANNELS.len(), 142);
    assert_eq!(
        SSH_PASSWORD_PROMPT_CANCELLED_RESULT,
        "ssh-password-prompt-cancelled"
    );

    let unique: HashSet<&str> = ALL_DESKTOP_IPC_CHANNELS.iter().copied().collect();
    assert_eq!(unique.len(), 142, "duplicate IPC channel detected");

    let routes = all_routes();
    assert_eq!(routes.len(), 142);

    let mut sync_count = 0usize;
    let mut invoke_count = 0usize;
    let mut send_count = 0usize;
    let mut push_count = 0usize;
    let mut preview_count = 0usize;

    for route in &routes {
        match route.transport {
            IpcTransport::SyncGetter => sync_count += 1,
            IpcTransport::AsyncInvoke => invoke_count += 1,
            IpcTransport::OneWaySend => send_count += 1,
            IpcTransport::PushEvent => push_count += 1,
        }
        if preview_ipc_from_channel(route.channel).is_some() {
            preview_count += 1;
        }
    }

    assert_eq!(sync_count, 7);
    assert_eq!(invoke_count, 107);
    assert_eq!(send_count, 3);
    assert_eq!(push_count, 25);
    assert_eq!(preview_count, 46);
    assert!(classify_route("desktop:does-not-exist").is_none());
    assert_eq!(
        classify_route(PREVIEW_IMPORT_COOKIES_CHANNEL).map(|r| r.subsystem),
        Some(IpcSubsystem::ExtensionMgr)
    );
}

#[test]
fn security_guard_accepts_only_trusted_main_frames() {
    for origin in TRUSTED_ORIGINS {
        assert!(is_trusted_origin(origin), "should trust {origin}");
        assert!(is_trusted_origin(&format!("{origin}/settings?x=1")));
    }
    let bad_origins = [
        "",
        "https://evil.example",
        "http://coop-code.localhost:9999",
        "http://user@coop-code.localhost",
        "coop-code://app.evil.example",
        "file:///etc/passwd",
        "javascript:alert(1)",
    ];
    for origin in bad_origins {
        assert!(!is_trusted_origin(origin), "must reject {origin}");
    }

    let router = DesktopIpcRouter::new(Arc::new(RecordingHost::default()));
    let subframe = IpcSenderContext::subframe("coop-code://app");
    assert!(matches!(
        router.dispatch_sync(&subframe, GET_APP_BRANDING_CHANNEL),
        Err(IpcError::UntrustedSender { .. })
    ));
    assert!(matches!(
        router.dispatch_invoke(&subframe, GET_CLIENT_SETTINGS_CHANNEL, &Value::Null),
        Err(IpcError::UntrustedSender { .. })
    ));
    assert!(matches!(
        router.dispatch_send(&subframe, SET_CHAT_WORKSPACE_CHANNEL, &json!(true)),
        Err(IpcError::UntrustedSender { .. })
    ));

    let evil = IpcSenderContext::main_frame("https://evil.example");
    assert!(matches!(
        router.dispatch_invoke(&evil, GET_CLIENT_SETTINGS_CHANNEL, &Value::Null),
        Err(IpcError::UntrustedSender { .. })
    ));
}

#[test]
fn router_dispatches_and_enriches_subsystems() -> Result<(), String> {
    let host = Arc::new(RecordingHost::default());
    let controller = Arc::new(HotSwapController::new(
        std::env::temp_dir(),
        Arc::new(StubBackend {
            kind: BrowserEngineKind::SystemWebView,
        }),
        Arc::new(StubBackend {
            kind: BrowserEngineKind::CefSidecar,
        }),
    ));
    let router = DesktopIpcRouter::new(host.clone())
        .with_hot_swap(controller)
        .with_webauthn(Arc::new(StubWebAuthn));
    let sender = IpcSenderContext::main_frame("coop-code://app");

    assert!(router.dispatch_sync(&sender, GET_APP_BRANDING_CHANNEL).is_ok());
    assert!(matches!(
        router.dispatch_sync(&sender, GET_CLIENT_SETTINGS_CHANNEL),
        Err(IpcError::TransportMismatch { .. })
    ));
    assert!(matches!(
        router.dispatch_invoke(&sender, "desktop:nope", &Value::Null),
        Err(IpcError::UnknownChannel { .. })
    ));
    assert!(router.dispatch_send(&sender, SET_CHAT_WORKSPACE_CHANNEL, &json!([true])).is_ok());
    assert!(router.emit_push(WINDOW_HIDDEN_STATE_CHANNEL, &json!(true)).is_ok());
    assert!(router.emit_push(WINDOW_FULLSCREEN_STATE_CHANNEL, &json!(true)).is_ok());

    assert!(matches!(
        router.dispatch_invoke(&sender, PREVIEW_CREATE_TAB_CHANNEL, &json!({})),
        Err(IpcError::InvalidPayload { .. })
    ));
    router
        .dispatch_invoke(&sender, PREVIEW_CREATE_TAB_CHANNEL, &json!({ "tabId": "t1" }))
        .map_err(|e| e.to_string())?;
    let cfg_before = router
        .dispatch_invoke(&sender, PREVIEW_GET_CONFIG_CHANNEL, &json!({}))
        .map_err(|e| e.to_string())?;
    assert_eq!(cfg_before["engine"], "system-webview");
    assert_eq!(cfg_before["preflightBudgetMs"], 200);

    let swap = router
        .hot_swap_engine(BrowserEngineKind::CefSidecar, true)
        .map_err(|e| e.to_string())?;
    assert!(matches!(swap, HotSwapOutcome::Switched { .. }));
    let cfg_after = router
        .dispatch_invoke(&sender, PREVIEW_GET_CONFIG_CHANNEL, &json!({}))
        .map_err(|e| e.to_string())?;
    assert_eq!(cfg_after["engine"], "cef-sidecar");

    let rec = router
        .dispatch_invoke(
            &sender,
            PREVIEW_RECORDING_START_CHANNEL,
            &json!({ "tabId": "t1", "width": 1920, "height": 1080, "fps": 30 }),
        )
        .map_err(|e| e.to_string())?;
    assert_eq!(rec["bitrateBps"], 3_110_400);
    router
        .dispatch_invoke(&sender, PREVIEW_CLOSE_TAB_CHANNEL, &json!({ "tabId": "t1" }))
        .map_err(|e| e.to_string())?;

    let ext = router
        .dispatch_invoke(&sender, PREVIEW_IMPORT_SOURCES_CHANNEL, &json!({}))
        .map_err(|e| e.to_string())?;
    assert_eq!(ext["ok"], true);

    let wco = router
        .dispatch_invoke(
            &sender,
            SET_WINDOW_CONTROLS_APPEARANCE_CHANNEL,
            &json!({ "backgroundColor": "#121213" }),
        )
        .map_err(|e| e.to_string())?;
    assert_eq!(wco["heightDip"], TITLEBAR_HEIGHT_DIP);
    assert_eq!(wco["symbolColor"], "#f1f1f3");

    let snap = router
        .dispatch_invoke(&sender, GET_SNAP_SHOT_STATE_CHANNEL, &json!({}))
        .map_err(|e| e.to_string())?;
    assert_eq!(snap["maxWidth"], CAPTURE_MAX_WIDTH);
    assert_eq!(snap["maxHeight"], CAPTURE_MAX_HEIGHT);
    assert_eq!(snap["uiaMaxNodes"], UIA_MAX_NODES);
    assert_eq!(snap["uiaMaxUtf8Bytes"], UIA_MAX_UTF8_BYTES);

    let hwnd = NonZeroUsize::new(1).ok_or_else(|| "zero hwnd".to_owned())?;
    let wa_req = WebAuthnRequest {
        parent_hwnd: hwnd,
        origin: DesktopOrigin::App,
        rp_id: "app".to_owned(),
        challenge: vec![9; 16],
        timeout_ms: 30_000,
        require_user_verification: false,
    };
    let created = router
        .dispatch_webauthn_create(
            &sender,
            &MakeCredentialRequest {
                request: wa_req,
                rp_name: "Co-op".to_owned(),
                user_id: vec![1],
                user_name: "u".to_owned(),
                user_display_name: "User".to_owned(),
                cose_algorithms: vec![-7],
                exclude_credentials: vec![],
            },
        )
        .map_err(|e| e.to_string())?;
    assert_eq!(created.credential_id, vec![1, 2, 3]);
    assert!(matches!(
        router.dispatch_webauthn_get(
            &IpcSenderContext::subframe("coop-code://app"),
            &GetAssertionRequest {
                request: WebAuthnRequest {
                    parent_hwnd: hwnd,
                    origin: DesktopOrigin::App,
                    rp_id: "app".to_owned(),
                    challenge: vec![9; 16],
                    timeout_ms: 30_000,
                    require_user_verification: false,
                },
                allow_credentials: vec![],
            },
        ),
        Err(IpcError::UntrustedSender { .. })
    ));
    Ok(())
}

#[test]
fn bridge_script_prehydrates_sync_getters_wco_drag_and_webauthn() -> Result<(), String> {
    let snapshot = BootSnapshot {
        app_branding: Some(json!({ "name": "Co-op</script>\u{2028}\u{2029}" })),
        system_locale: Some("en-US".to_owned()),
        preferred_system_languages: vec!["en-US".to_owned()],
        client_settings: Some(json!({ "theme": "dark" })),
        quit_shortcut: Some("Ctrl+Q".to_owned()),
        ..BootSnapshot::default()
    };
    let encoded = encode_boot_json(&snapshot).map_err(|e| e.to_string())?;
    assert!(!encoded.contains("</script>"));
    assert!(encoded.contains("\\u2028") && encoded.contains("\\u2029"));

    let js = generate_bridge_script(&snapshot).map_err(|e| e.to_string())?;
    assert!(js.contains(COOP_BOOT_GLOBAL));
    assert!(js.contains(DESKTOP_BRIDGE_GLOBAL));
    assert!(js.contains("window.desktopFrontendRecovery"));
    assert!(js.contains("window.previewPictureInPicture"));
    assert!(js.contains(SSH_PASSWORD_PROMPT_CANCELLED_RESULT));
    assert!(js.contains("navigator,'windowControlsOverlay'"));
    assert!(js.contains("getTitlebarAreaRect"));
    assert!(js.contains("geometrychange"));
    assert!(js.contains("const TITLEBAR_H=Number(B.titlebarHeight)||38"));
    assert!(js.contains(".drag-region"));
    assert!(js.contains("button,a,input,select,textarea,[role=\"button\"],.no-drag"));
    assert!(js.contains("[contenteditable=\"true\"]"));
    assert!(js.contains("[role=\"tab\"]"));
    assert!(js.contains("Math.pow(1.2"));
    assert!(js.contains("addEventListener('wheel'"));
    assert!(js.contains("__coop_internal_window_get_state"));
    assert!(js.contains("__coop_internal_window_route_hash"));
    assert!(js.contains("replayNativeSlots"));
    assert!(js.contains("navigator.credentials.create"));
    assert!(js.contains("navigator.credentials.get"));
    assert!(!js.contains("__TAURI_INTERNALS__"), "must remove nonexistent Tauri transport");
    assert!(js.contains("window.chrome&&window.chrome.webview"));
    assert!(js.contains("desktop:preflight-status-change"));
    assert!(js.contains("desktop:browser-engine-state-change"));

    let sync_channels: HashSet<&str> = [
        GET_APP_BRANDING_CHANNEL,
        GET_SYSTEM_LOCALE_CHANNEL,
        GET_PREFERRED_SYSTEM_LANGUAGES_CHANNEL,
        GET_PRIMARY_PASTE_ENABLED_CHANNEL,
        GET_WINDOW_FULLSCREEN_STATE_CHANNEL,
        GET_LOCAL_ENVIRONMENT_BOOTSTRAPS_CHANNEL,
        GET_LOCAL_ENVIRONMENT_ENABLED_CHANNEL,
    ]
    .into_iter()
    .collect();
    for ch in ALL_DESKTOP_IPC_CHANNELS {
        if *ch == MAC_PERMISSION_HELPER_CHANNEL || sync_channels.contains(ch) {
            continue;
        }
        assert!(js.contains(ch), "bridge_script missing channel `{ch}`");
    }
    for getter in [
        "getAppBranding",
        "getSystemLocale",
        "getPreferredSystemLanguages",
        "getPrimaryPasteEnabled",
        "getWindowFullscreenState",
        "getLocalEnvironmentBootstraps",
        "getLocalEnvironmentEnabled",
    ] {
        assert!(js.contains(getter), "bridge_script missing sync getter `{getter}`");
    }
    let tmp_js = std::env::temp_dir().join(format!(
        "coop-bridge-syntax-check-{}.js",
        std::process::id()
    ));
    std::fs::write(&tmp_js, &js).map_err(|e| e.to_string())?;
    let node_res = std::process::Command::new("node")
        .arg("--check")
        .arg(&tmp_js)
        .output();
    let _ = std::fs::remove_file(&tmp_js);
    match node_res {
        Ok(out) => assert!(
            out.status.success(),
            "bridge_script JS syntax error: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    Ok(())
}
