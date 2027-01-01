use super::*;

type ResultTest = Result<(), Box<dyn std::error::Error>>;
struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn root() -> Result<Root, std::io::Error> {
    let dir =
        Root(std::env::temp_dir().join(format!("desktop-preview-{:032x}", rand::random::<u128>())));
    std::fs::create_dir(&dir.0)?;
    Ok(dir)
}

#[test]
fn recording_is_a_new_owned_file_and_wrong_containers_are_rejected() -> ResultTest {
    let dir = root()?;
    let host = PreviewIpcHost::default();
    let save = |data: &str, mime: &str| {
        host.invoke(
            PREVIEW_RECORDING_SAVE_CHANNEL,
            &json!({"tabId":"../../tab","mimeType":mime,"data":data}),
            Some(&dir.0),
            |_, _| Ok(()),
        )
    };
    assert!(save("aGVsbG8=", "video/webm").is_err());
    assert!(save("aGVsbG8=", "video/../../exe").is_err());
    let webm = STANDARD.encode(b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01webm");
    let saved = save(&webm, "video/webm;codecs=vp9")?;
    let path = Path::new(saved["path"].as_str().ok_or("missing path")?);
    assert!(path.starts_with(dir.0.join("userdata/browser-artifacts")));
    assert_eq!(std::fs::read(path)?, STANDARD.decode(webm.as_bytes())?);
    assert_ne!(save(&webm, "video/webm")?["path"], saved["path"]);
    Ok(())
}

#[test]
fn preview_settings_are_global_validated_and_clearable() -> ResultTest {
    let host = PreviewIpcHost::default();
    let (tx, rx) = std::sync::mpsc::channel();
    host.set_menu_handler(move |action| {
        let _ = tx.send(action.to_owned());
    });
    let set = |channel: &str, p: Value| host.invoke(channel, &p, None, |_, _| Ok(()));
    let shortcuts = PREVIEW_SET_FORWARDED_SHORTCUTS_CHANNEL;
    let theme = PREVIEW_SET_ANNOTATION_THEME_CHANNEL;
    let mut rows = json!([{"command":"preview.find","shortcut":{
        "key":"f","modKey":true,"ctrlKey":false,"metaKey":false,"altKey":false,"shiftKey":false
    }}]);
    set(shortcuts, rows.clone())?;
    rows[0]["shortcut"]["key"] = json!("");
    assert!(set(shortcuts, rows.clone()).is_err());
    rows[0]["shortcut"]["key"] = json!(" ");
    rows[0]["command"] = json!("unregistered");
    assert!(set(shortcuts, rows).is_err());
    let forward = |command: &str| {
        host.settings
            .lock()
            .forward(&json!({"name":"coopPreviewShortcut","payload":command}))
    };
    forward("sidebar.toggle");
    forward("preview.find");
    assert_eq!(rx.try_recv()?, "preview.find");
    set(shortcuts, json!([]))?;
    forward("preview.find");
    assert!(rx.try_recv().is_err());
    let mut colors = json!({"colorScheme":"dark","radius":"1rem","background":"black",
        "foreground":"white","popover":"black","popoverForeground":"white","primary":"red",
        "primaryForeground":"white","muted":"gray","mutedForeground":"white","accent":"red",
        "accentForeground":"white","border":"white","input":"black","ring":"white",
        "fontSans":"system-ui","fontMono":"monospace"});
    set(theme, json!({"theme":colors}))?;
    colors["colorScheme"] = json!("system");
    assert!(set(theme, json!({"theme":colors})).is_err());
    assert!(set(theme, json!({"theme":{"colorScheme":"light"}})).is_err());
    assert_eq!(host.settings.lock().theme["colorScheme"], "dark");
    Ok(())
}

#[test]
fn isolated_preview_validates_tabs_urls_and_settings() -> ResultTest {
    let dir = root()?;
    let host = PreviewIpcHost::default();
    let events = Mutex::new(Vec::new());
    let call = |ch: &str, mut p: Value| {
        p["tabId"] = json!("t");
        host.invoke(ch, &p, Some(&dir.0), |channel, data| {
            events.lock().push((channel.to_owned(), data.clone()));
            Ok(())
        })
    };
    assert!(call(PREVIEW_NAVIGATE_CHANNEL, json!({"url":"file:///local"})).is_err());
    assert!(
        call(
            PREVIEW_CREATE_TAB_CHANNEL,
            json!({"serverTab":{"threadId":"other","tabId":"other"}})
        )
        .is_err()
    );
    assert!(call(PREVIEW_CAPTURE_SCREENSHOT_CHANNEL, json!({})).is_err());
    assert!(supports(PREVIEW_RECORDING_START_CHANNEL));
    assert!(supports(PREVIEW_RECORDING_STOP_CHANNEL));
    let hint = PREVIEW_SET_ANNOTATION_SEND_ENABLED_CHANNEL;
    assert!(surface_request(PREVIEW_PICK_ELEMENT_CHANNEL, &json!({})).is_err());
    assert!(
        surface_request(
            PREVIEW_PICK_ELEMENT_CHANNEL,
            &json!({
                "surfaceRequest":{"id":7,"token":"short"}
            })
        )
        .is_err()
    );
    assert!(supports(hint));
    assert!(options(hint, &json!({"enabled":"true"}), &dir.0).is_err());
    for enabled in [true, false] {
        assert_eq!(
            options(hint, &json!({"enabled":enabled}), &dir.0)?,
            json!({})
        );
    }
    assert!(options(PREVIEW_RECORDING_START_CHANNEL, &json!({"fps":24}), &dir.0).is_err());
    std::fs::create_dir(dir.0.join("userdata"))?;
    std::fs::write(
        dir.0.join("userdata/client-settings.json"),
        br#"{"settings":{"browserRecordingFrameRate":60}}"#,
    )?;
    assert_eq!(
        options(PREVIEW_RECORDING_START_CHANNEL, &json!({}), &dir.0)?["fps"],
        60
    );
    Ok(())
}

#[test]
fn picker_fallback_releases_the_worker_lane_for_cancel() -> ResultTest {
    if std::env::var_os("COOP_TEST_PREVIEW_RUNTIME").is_none() {
        return Ok(());
    }
    let dir = root()?;
    let host = PreviewIpcHost::default();
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    host.set_picker_output(tx, || {});
    let p = json!({"tabId":"t","surfaceRequest":{"id":13,"token":"01234567-89ab-cdef-0123-456789abcdef"}});
    let call = |channel| host.invoke(channel, &p, Some(&dir.0), |_, _| Ok(()));
    call(PREVIEW_CREATE_TAB_CHANNEL)?;
    host.invoke(
        PREVIEW_SET_ANNOTATION_SEND_ENABLED_CHANNEL,
        &json!({"tabId":"t","enabled":true}),
        Some(&dir.0),
        |_, _| Ok(()),
    )?;
    for end in [
        PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL,
        PREVIEW_CLOSE_TAB_CHANNEL,
    ] {
        assert_eq!(
            call(PREVIEW_PICK_ELEMENT_CHANNEL)?["surfacePending"],
            p["surfaceRequest"]["token"]
        );
        assert!(call(PREVIEW_PICK_ELEMENT_CHANNEL).is_err());
        assert_eq!(call(end)?, Value::Null);
        let event = rx.try_recv()?;
        assert_eq!(event.channel, "desktop:surface-result");
        assert_eq!(event.payload["id"], 13);
        assert_eq!(event.payload.get("value"), Some(&Value::Null));
        assert!(event.payload.get("error").is_none());
    }
    Ok(())
}

#[test]
fn isolated_preview_handles_chromium_availability_and_navigation() -> ResultTest {
    let dir = root()?;
    let host = PreviewIpcHost::default();
    let events = Mutex::new(Vec::new());
    let call = |ch: &str, mut p: Value| {
        p["tabId"] = json!("t");
        host.invoke(ch, &p, Some(&dir.0), |channel, data| {
            events.lock().push((channel.to_owned(), data.clone()));
            Ok(())
        })
    };
    if coop_process_guard::browser::executable().is_none() {
        assert!(
            std::env::var_os("COOP_TEST_PREVIEW_RUNTIME").is_none(),
            "Chromium was requested but no supported browser is installed"
        );
        assert!(call(PREVIEW_CREATE_TAB_CHANNEL, json!({})).is_err());
        assert!(host.tabs.lock().is_empty());
        assert!(events.lock().is_empty());
        return Ok(());
    }
    let failed = host.invoke(
        PREVIEW_CREATE_TAB_CHANNEL,
        &json!({"tabId":"t"}),
        Some(&dir.0),
        |ch, _| Err(error(ch, "disconnected")),
    );
    assert!(failed.is_err());
    assert!(
        host.tabs.lock().is_empty(),
        "failed creation retained its browser"
    );
    call(
        PREVIEW_CREATE_TAB_CHANNEL,
        json!({"colorScheme":"dark","zoomFactor":1.0}),
    )?;
    assert!(call(PREVIEW_NAVIGATE_CHANNEL, json!({"url":"file:///local"})).is_err());
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let url = format!("http://{}/", listener.local_addr()?);
    let server = std::thread::spawn(move || -> std::io::Result<()> {
        for _ in 0..3 {
            let (mut client, _) = listener.accept()?;
            let mut bytes = [0u8; 8192];
            std::io::Read::read(&mut client, &mut bytes)?;
            std::io::Write::write_all(&mut client,b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<title>Sandbox</title><link rel=icon href=data:,><p>preview preview</p>")?;
        }
        Ok(())
    });
    call(PREVIEW_NAVIGATE_CHANNEL, json!({"url":url}))?;
    call(PREVIEW_REFRESH_CHANNEL, json!({}))?;
    call(PREVIEW_HARD_RELOAD_CHANNEL, json!({}))?;
    server.join().map_err(|_| "server")??;
    call(
        PREVIEW_NAVIGATE_CHANNEL,
        json!({"url":format!("{url}#details")}),
    )?;
    call(PREVIEW_GO_BACK_CHANNEL, json!({}))?;
    assert!(
        events
            .lock()
            .last()
            .is_some_and(|(_, v)| v["canGoForward"] == true)
    );
    call(PREVIEW_GO_FORWARD_CHANNEL, json!({}))?;
    assert!(
        events
            .lock()
            .last()
            .is_some_and(|(_, v)| v["navStatus"]["url"] == format!("{url}#details"))
    );
    call(PREVIEW_STOP_LOADING_CHANNEL, json!({}))?;
    assert!(
        events
            .lock()
            .iter()
            .any(|(_, v)| v["navStatus"]["title"] == "Sandbox")
    );
    call(
        PREVIEW_FIND_IN_PAGE_CHANNEL,
        json!({"text":"preview","forward":true,"newSession":true}),
    )?;
    assert!(
        events
            .lock()
            .iter()
            .any(|(k, v)| k == PREVIEW_FIND_RESULT_CHANNEL && v["matches"] == 2)
    );
    call(PREVIEW_STOP_FIND_IN_PAGE_CHANNEL, json!({}))?;
    call(
        PREVIEW_SET_COLOR_SCHEME_CHANNEL,
        json!({"colorScheme":"light"}),
    )?;
    call(PREVIEW_ZOOM_IN_CHANNEL, json!({}))?;
    call(PREVIEW_ZOOM_OUT_CHANNEL, json!({}))?;
    call(PREVIEW_SET_ZOOM_FACTOR_CHANNEL, json!({"zoomFactor":1.5}))?;
    assert!(
        events
            .lock()
            .last()
            .is_some_and(|(_, v)| v["zoomFactor"] == 1.5)
    );
    call(PREVIEW_RESET_ZOOM_CHANNEL, json!({}))?;
    call(PREVIEW_SET_AUDIO_MUTED_CHANNEL, json!({"audioMuted":true}))?;
    assert!(
        events
            .lock()
            .last()
            .is_some_and(|(_, v)| v["audioMuted"] == true && v["zoomFactor"].as_f64() == Some(1.0))
    );
    assert!(call(PREVIEW_RECORDING_STOP_CHANNEL, json!({})).is_err());
    assert!(
        host.invoke(
            PREVIEW_RECORDING_START_CHANNEL,
            &json!({"tabId":"t"}),
            Some(&dir.0),
            |ch, _| Err(error(ch, "disconnected")),
        )
        .is_err()
    );
    let start = call(PREVIEW_RECORDING_START_CHANNEL, json!({}))?;
    assert_eq!(start, json!({"tabId":"t","recording":true}));
    assert_eq!(events.lock().last().ok_or("start")?.1["capturing"], true);
    let conflict = call(PREVIEW_RECORDING_START_CHANNEL, json!({}))?;
    assert_eq!(conflict["reason"], "recording-conflict");
    call(
        PREVIEW_NAVIGATE_CHANNEL,
        json!({"url":format!("{url}#recording")}),
    )?;
    call(PREVIEW_ZOOM_IN_CHANNEL, json!({}))?;
    assert_eq!(events.lock().last().ok_or("zoom")?.1["capturing"], true);
    let png = call(PREVIEW_CAPTURE_SCREENSHOT_CHANNEL, json!({}))?;
    let data = std::fs::read(png["path"].as_str().ok_or("path")?)?;
    assert!(data.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(data.len() as u64, png["sizeBytes"].as_u64().ok_or("size")?);
    let saved = call(PREVIEW_RECORDING_STOP_CHANNEL, json!({}))?;
    assert_eq!(saved["tabId"], "t");
    assert_eq!(saved["mimeType"], "video/webm");
    let bytes = std::fs::read(saved["path"].as_str().ok_or("video")?)?;
    assert!(bytes.starts_with(b"\x1a\x45\xdf\xa3"));
    assert_eq!(saved["sizeBytes"], bytes.len() as u64);
    assert_eq!(events.lock().last().ok_or("stop")?.1["capturing"], false);
    assert!(call(PREVIEW_RECORDING_STOP_CHANNEL, json!({})).is_err());
    assert_eq!(
        call(PREVIEW_RECORDING_START_CHANNEL, json!({}))?["recording"],
        true
    );
    call(PREVIEW_CLOSE_TAB_CHANNEL, json!({}))?;
    assert!(
        !std::fs::read_dir(&dir.0)?
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("preview-"))
    );
    assert!(call(PREVIEW_RECORDING_STOP_CHANNEL, json!({})).is_err());
    assert!(call(PREVIEW_CAPTURE_SCREENSHOT_CHANNEL, json!({})).is_err());
    eprintln!(
        "isolated Chromium navigation, find, appearance, zoom, PNG, WebM, conflict and close passed"
    );
    Ok(())
}
