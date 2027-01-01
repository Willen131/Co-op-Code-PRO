use super::*;
use std::ptr::{from_mut, from_ref, null, null_mut};

#[test]
fn gpu_restart_retains_controller_but_browser_and_renderer_failures_recover() {
    use crate::native_host::recovery::Recovery;
    assert_eq!(Recovery::for_kind(0), Some(Recovery::Browser));
    for kind in [1, 2] {
        assert_eq!(Recovery::for_kind(kind), Some(Recovery::Controller));
    }
    for kind in [3, 4, 5, 6, 7, 8, 9, -1, 100] {
        assert_eq!(Recovery::for_kind(kind), None);
    }
}

#[derive(Default)]
struct Reply {
    calls: usize,
    status: u16,
    headers: String,
    body: Vec<u8>,
    reject: bool,
}

unsafe extern "C" fn capture(
    ctx: *mut c_void,
    status: u16,
    headers: *const u16,
    headers_len: usize,
    body: *const u8,
    body_len: usize,
) -> bool {
    std::panic::catch_unwind(|| {
        if ctx.is_null() || headers.is_null() || (body.is_null() && body_len != 0) {
            return false;
        }
        // SAFETY: the test lends a unique Reply and resolve lends both buffers until return.
        let reply = unsafe { &mut *ctx.cast::<Reply>() };
        reply.calls += 1;
        reply.status = status;
        let fields = unsafe { std::slice::from_raw_parts(headers, headers_len) };
        let Ok(text) = String::from_utf16(fields) else {
            return false;
        };
        reply.headers = text;
        if body_len != 0 {
            reply.body = unsafe { std::slice::from_raw_parts(body, body_len) }.to_vec();
        }
        !reply.reject
    })
    .unwrap_or(false)
}

fn request(store: &InRamAssetStore, path: &str, range: Option<&str>, reply: &mut Reply) -> bool {
    let url: Vec<_> = format!("{APP_ORIGIN_WIN32}{path}").encode_utf16().collect();
    let range = range.map(|s| s.encode_utf16().collect::<Vec<_>>());
    let (value, len) = range
        .as_ref()
        .map_or((null(), 0), |v| (v.as_ptr(), v.len()));
    // SAFETY: all buffers and the reply remain live throughout the synchronous call.
    unsafe {
        resolve(
            from_ref(store).cast(),
            url.as_ptr(),
            url.len(),
            value,
            len,
            from_mut(reply).cast(),
            Some(capture),
        )
    }
}

#[test]
fn resolve_emits_counted_headers_and_binary_data_once() -> Result<(), TrayWindowError> {
    let mut store = InRamAssetStore::default();
    store.insert("/音频.mp3", vec![1, 0, 255, 2])?;
    let path = "/音频.mp3?v=2#fragment";
    let mut full = Reply::default();
    assert!(request(&store, path, None, &mut full));
    assert_eq!((full.calls, full.status), (1, 200));
    assert_eq!(full.body, [1, 0, 255, 2]);
    assert!(full.headers.contains("Content-Length: 4\r\n"));
    assert!(!full.headers.contains("Content-Range:"));

    let mut part = Reply::default();
    assert!(request(&store, path, Some("bytes=1-2"), &mut part));
    assert_eq!((part.calls, part.status), (1, 206));
    assert_eq!(part.body, [0, 255]);
    assert!(part.headers.ends_with("\r\n"));
    assert!(!part.headers.contains('\0'));
    let fields: Vec<_> = part.headers.split_terminator("\r\n").collect();
    assert_eq!(fields.len(), 6);
    for field in [
        "Content-Type: audio/mpeg",
        "Accept-Ranges: bytes",
        "Content-Range: bytes 1-2/4",
        "Content-Length: 2",
        "Cache-Control: no-cache",
        "X-Content-Type-Options: nosniff",
    ] {
        assert!(fields.contains(&field));
    }
    let mut rejected = Reply {
        reject: true,
        ..Reply::default()
    };
    assert!(!request(&store, path, None, &mut rejected));
    assert_eq!(rejected.calls, 1);
    Ok(())
}

#[test]
fn resolve_emits_empty_http_errors() -> Result<(), TrayWindowError> {
    let mut store = InRamAssetStore::with_minimal_shell();
    store.insert("/clip.mp4", vec![1])?;
    for (path, status) in [
        ("/%2e%2e/file", 400),
        ("/assets/a.js?v=1", 404),
        ("/clip.mp4", 416),
    ] {
        let mut reply = Reply::default();
        assert!(request(&store, path, Some("bytes=1-"), &mut reply));
        assert_eq!((reply.calls, reply.status), (1, status));
        assert!(reply.body.is_empty());
        assert!(reply.headers.contains("Content-Length: 0\r\n"));
        assert!(reply.headers.contains("Cache-Control: no-store\r\n"));
        assert!(
            reply
                .headers
                .contains("X-Content-Type-Options: nosniff\r\n")
        );
        if status == 416 {
            assert!(reply.headers.contains("Content-Range: bytes */1\r\n"));
        } else {
            assert!(!reply.headers.contains("Content-Range:"));
        }
    }
    Ok(())
}

#[test]
fn resolve_respects_utf16_lengths_excluding_terminators() {
    let store = InRamAssetStore::with_minimal_shell();
    let url: Vec<_> = format!("{APP_ORIGIN_WIN32}/\0").encode_utf16().collect();
    let range: Vec<_> = "bytes=0-0\0".encode_utf16().collect();
    let mut reply = Reply::default();
    // SAFETY: both counts omit the trailing NUL in the live input buffers.
    let ok = unsafe {
        resolve(
            from_ref(&store).cast(),
            url.as_ptr(),
            url.len() - 1,
            range.as_ptr(),
            range.len() - 1,
            from_mut(&mut reply).cast(),
            Some(capture),
        )
    };
    assert!(ok);
    assert_eq!((reply.calls, reply.status), (1, 206));
    assert_eq!(reply.body, [b'<']);
}

#[test]
fn resolve_rejects_invalid_ffi_inputs_before_emit() {
    let store = InRamAssetStore::with_minimal_shell();
    let mut reply = Reply::default();
    assert!(!request(&store, ".example/index.html", None, &mut reply));
    assert!(!request(&store, "/index.html\0", None, &mut reply));
    assert!(!request(&store, "/", Some("bytes=0-1\r\nX: y"), &mut reply));
    let assets = from_ref(&store).cast();
    let ctx = from_mut(&mut reply).cast();
    let url: Vec<_> = format!("{APP_ORIGIN_WIN32}/").encode_utf16().collect();
    let (ptr, len) = (url.as_ptr(), url.len());
    let invalid = [0xd800_u16];
    let oversized = vec![u16::from(b'a'); 32_769];
    let emit: Option<Emit> = Some(capture);
    // SAFETY: live buffers back all non-null inputs. Null arguments must be rejected.
    unsafe {
        assert!(!resolve(null(), ptr, len, null(), 0, ctx, emit));
        assert!(!resolve(assets, null(), len, null(), 0, ctx, emit));
        assert!(!resolve(assets, ptr, 0, null(), 0, ctx, emit));
        assert!(!resolve(assets, ptr, len, null(), 1, ctx, emit));
        assert!(!resolve(assets, ptr, len, null(), 0, null_mut(), emit));
        assert!(!resolve(assets, ptr, len, null(), 0, ctx, None));
        assert!(!resolve(assets, invalid.as_ptr(), 1, null(), 0, ctx, emit));
        assert!(!resolve(assets, ptr, len, invalid.as_ptr(), 1, ctx, emit));
        assert!(!resolve(
            assets,
            ptr,
            len,
            oversized.as_ptr(),
            oversized.len(),
            ctx,
            emit
        ));
    }
    assert_eq!(reply.calls, 0);
}

#[test]
fn webview_http_origin_omits_only_the_default_port() {
    for (url, origin) in [
        ("http://127.0.0.1:80/path?x", "http://127.0.0.1"),
        ("http://127.0.0.1:8080/#:80", "http://127.0.0.1:8080"),
        ("http://coop-code.localhost:80?x", APP_ORIGIN_WIN32),
        ("https://127.0.0.1:80/", "https://127.0.0.1:80"),
    ] {
        assert_eq!(extract_url_origin(url), origin);
    }
}

#[test]
fn only_browser_reset_retires_the_environment() -> Result<(), Box<dyn std::error::Error>> {
    let profile = std::env::temp_dir().join(format!("coop-reset-{}", rand::random::<u128>()));
    std::fs::create_dir(&profile)?;
    let mut view = WebView::new(&profile, &InRamAssetStore::with_minimal_shell())?;
    let original = view.callbacks.inbound_tx.clone();
    original.try_send("retired".to_owned())?;
    view.reset_controller(false)?;
    assert!(!original.is_closed());
    assert_eq!(view.try_recv_message(), None);
    view.reset_controller(true)?;
    assert!(original.is_closed());
    assert!(view.host.is_some());
    let replacement = view.callbacks.inbound_tx.clone();
    view.release_environment();
    assert!(replacement.is_closed());
    assert!(view.host.is_none());
    assert!(view.active_origin().is_empty());
    view.reset_controller(false)?;
    assert!(view.host.is_some());
    drop(view);
    std::fs::remove_dir_all(profile)?;
    Ok(())
}
