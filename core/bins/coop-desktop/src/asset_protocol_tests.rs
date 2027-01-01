use super::*;

fn sample_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

#[test]
fn mime_table_matches_exact_spec() {
    assert_eq!(infer_mime_type("/engine.wasm"), "application/wasm");
    assert_eq!(infer_mime_type("/app.WASM"), "application/wasm");
    assert_eq!(infer_mime_type("/a.js"), "text/javascript; charset=utf-8");
    assert_eq!(infer_mime_type("/a.mjs"), "text/javascript; charset=utf-8");
    assert_eq!(infer_mime_type("/a.css"), "text/css; charset=utf-8");
    assert_eq!(infer_mime_type("/a.html"), "text/html; charset=utf-8");
    assert_eq!(infer_mime_type("/a.htm"), "text/html; charset=utf-8");
    assert_eq!(
        infer_mime_type("/a.json"),
        "application/json; charset=utf-8"
    );
    assert_eq!(
        infer_mime_type("/a.js.map"),
        "application/json; charset=utf-8"
    );
    assert_eq!(
        infer_mime_type("/a.webmanifest"),
        "application/json; charset=utf-8"
    );
    assert_eq!(infer_mime_type("/a.svg"), "image/svg+xml");
    assert_eq!(infer_mime_type("/a.avif"), "image/avif");
    assert_eq!(infer_mime_type("/a.woff2"), "font/woff2");
    assert_eq!(infer_mime_type("/a.otf"), "font/otf");
    assert_eq!(infer_mime_type("/a.mp3"), "audio/mpeg");
    assert_eq!(infer_mime_type("/a.flac"), "audio/flac");
    assert_eq!(infer_mime_type("/a.mp4"), "video/mp4");
    assert_eq!(infer_mime_type("/a.mov"), "video/quicktime");
    assert_eq!(infer_mime_type("/a.pdf"), "application/pdf");
    assert_eq!(infer_mime_type("/a.bin"), "application/octet-stream");
}

#[test]
fn range_206_and_416_for_video_audio_pdf() -> Result<(), TrayWindowError> {
    let mut store = InRamAssetStore::with_minimal_shell();
    let data = sample_bytes(512);
    for path in ["/clip.mp4", "/song.mp3", "/doc.pdf"] {
        store.insert(path, data.clone())?;
        let r1 = store.serve_request(path, Some("bytes=0-99"));
        assert_eq!(r1.status, 206);
        assert_eq!(r1.header("Accept-Ranges"), Some("bytes"));
        assert_eq!(r1.header("Content-Range"), Some("bytes 0-99/512"));
        assert_eq!(r1.header("Content-Length"), Some("100"));
        assert_eq!(r1.body, data[0..=99].to_vec());

        let r2 = store.serve_request(path, Some("bytes=100-"));
        assert_eq!(r2.status, 206);
        assert_eq!(r2.header("Content-Range"), Some("bytes 100-511/512"));
        assert_eq!(r2.body, data[100..].to_vec());

        let r3 = store.serve_request(path, Some("bytes=-64"));
        assert_eq!(r3.status, 206);
        assert_eq!(r3.header("Content-Range"), Some("bytes 448-511/512"));
        assert_eq!(r3.body, data[448..].to_vec());

        let r4 = store.serve_request(path, Some("bytes=9999-"));
        assert_eq!(r4.status, 416);
        assert_eq!(r4.header("Content-Range"), Some("bytes */512"));
        assert_eq!(r4.header("Content-Length"), Some("0"));
        assert!(r4.body.is_empty());

        let r5 = store.serve_request(path, Some("items=0-10"));
        assert_eq!(r5.status, 200);
        assert_eq!(r5.body, data);
    }
    let multi = store.serve_request("/clip.mp4", Some("bytes=0-1,3-4"));
    assert_eq!(multi.status, 200);
    assert_eq!(multi.body, data);
    Ok(())
}

#[test]
fn single_range_boundaries_and_overflow() -> Result<(), TrayWindowError> {
    let mut store = InRamAssetStore::with_minimal_shell();
    let path = "/clip.mp4?v=2#start";
    store.insert("/clip.mp4", b"abcd".to_vec())?;
    store.insert("/empty.mp4", Vec::new())?;
    for (value, expected, content_range) in [
        ("bytes=0-0", "a", "bytes 0-0/4"),
        ("BYTES=3-", "d", "bytes 3-3/4"),
        ("bytes=2-18446744073709551616", "cd", "bytes 2-3/4"),
        ("bytes=-18446744073709551616", "abcd", "bytes 0-3/4"),
    ] {
        let reply = store.serve_request(path, Some(value));
        assert_eq!(reply.status, 206);
        assert_eq!(reply.body, expected.as_bytes());
        assert_eq!(reply.header("Content-Range"), Some(content_range));
        assert_eq!(reply.header("Content-Type"), Some("video/mp4"));
        assert_eq!(reply.header("Cache-Control"), Some("no-cache"));
        assert_eq!(reply.header("X-Content-Type-Options"), Some("nosniff"));
    }
    for value in [
        "bytes=4-",
        "bytes=3-2",
        "bytes=-0",
        "bytes=18446744073709551616-",
    ] {
        let reply = store.serve_request(path, Some(value));
        assert_eq!(reply.status, 416);
        assert_eq!(reply.header("Content-Range"), Some("bytes */4"));
        assert_eq!(reply.header("Accept-Ranges"), Some("bytes"));
        assert!(reply.body.is_empty());
    }
    for value in ["bytes=0-", "bytes=-1", "bytes=0-0"] {
        let reply = store.serve_request("/empty.mp4", Some(value));
        assert_eq!(reply.status, 416);
        assert_eq!(reply.header("Content-Range"), Some("bytes */0"));
        assert_eq!(reply.header("Content-Length"), Some("0"));
    }
    for value in [
        "bytes=+1-2",
        "bytes=1-2-3",
        "bytes=1-x",
        "items=1-2",
        "bytes=0-1,2-3",
    ] {
        let reply = store.serve_request(path, Some(value));
        assert_eq!(reply.status, 200);
        assert_eq!(reply.header("Content-Range"), None);
        assert_eq!(reply.body, b"abcd");
    }
    let spa = store.serve_request("/threads/42?view=1", Some("bytes=0-0"));
    assert_eq!(spa, store.serve_request("/", None));
    Ok(())
}

#[test]
fn strict_404_spa_fallback_and_traversal_defense() -> Result<(), TrayWindowError> {
    let mut store = InRamAssetStore::with_minimal_shell();
    store.insert("/module.wasm", b"\0asm\x01\0\0\0".to_vec())?;
    let wasm = store.serve_request("/module.wasm?v=1#frag", None);
    assert_eq!(wasm.status, 200);
    assert_eq!(wasm.header("Content-Type"), Some("application/wasm"));
    assert_eq!(wasm.header("Accept-Ranges"), Some("bytes"));

    for missing in ["/assets/app.js", "/foo.wasm", "/bar.css", "/baz.js.map"] {
        assert_eq!(store.serve_request(missing, None).status, 404);
        assert!(store.resolve(missing).is_err());
    }

    let spa = store.serve_request("/threads/42", None);
    assert_eq!(spa.status, 200);
    assert_eq!(spa.header("Content-Type"), Some("text/html; charset=utf-8"));
    assert_eq!(spa.header("Cache-Control"), Some("no-cache"));

    for bad in [
        "/%2e%2e/etc/passwd",
        "/assets/..%2fsecret.js",
        "/C:/Windows/cmd.exe",
        "/foo%00.js",
        "/a\\b.js",
    ] {
        assert_eq!(store.serve_request(bad, None).status, 400);
        assert!(store.resolve(bad).is_err());
    }
    Ok(())
}

#[test]
fn missing_sourcemaps_never_serve_the_shell() {
    let store = InRamAssetStore::with_minimal_shell();
    for path in [
        "/app.js.map?v=1#source",
        "/style.css.MAP?debug",
        "/nested/chunk%2Emap?file=index.html",
        "/assets/app.js.map",
    ] {
        assert!(store.resolve(path).is_err());
        for range in [None, Some("bytes=0-1")] {
            let owned = store.serve_request(path, range);
            let borrowed = store.borrow_response(path, range);
            assert_eq!(owned.status, 404, "{path}");
            assert_eq!(borrowed.status, 404, "{path}");
            assert!(owned.body.is_empty());
            assert!(borrowed.body.is_empty());
            assert_eq!(owned.headers, borrowed.headers);
            assert_eq!(owned.header("Content-Length"), Some("0"));
            assert_eq!(owned.header("Cache-Control"), Some("no-store"));
        }
    }
    assert_eq!(
        store.serve_request("/threads?file=app.js.map", None).status,
        200
    );
}

struct TempAssets(std::path::PathBuf);

impl Drop for TempAssets {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn directory_sourcemaps_are_opt_in_at_every_depth() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("coop-assets-{:032x}", rand::random::<u128>()));
    fs::create_dir(&dir)?;
    let root = TempAssets(dir);
    let dir = root.0.as_path();
    fs::create_dir(dir.join("nested.map"))?;
    fs::write(dir.join("index.html"), b"shell")?;
    fs::write(dir.join("nested.map/app.js"), b"script")?;
    fs::write(dir.join("app.map.json"), b"json")?;
    let maps = [
        ".map",
        "app.js.map",
        "nested.map/style.css.MAP",
        "nested.map/plain.map",
    ];
    for name in maps {
        fs::write(dir.join(name), b"{}")?;
    }

    let default_store = {
        // Deny reads so even a read followed by discarding the map fails on Windows.
        #[cfg(windows)]
        let _exclusive = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::File::options()
                .read(true)
                .share_mode(0)
                .open(dir.join("app.js.map"))?
        };
        InRamAssetStore::load_from_dir(dir)?
    };
    let excluded = InRamAssetStore::load_from_dir_with_options(dir, false)?;
    for store in [&default_store, &excluded] {
        assert_eq!(store.len(), 3);
        assert_eq!(
            store.serve_request("/nested.map/app.js", None).body,
            b"script"
        );
        assert_eq!(store.serve_request("/app.map.json", None).body, b"json");
        for name in maps {
            let response = store.serve_request(&format!("/{name}?v=2"), None);
            assert_eq!(response.status, 404);
            assert!(response.body.is_empty());
        }
    }

    let included = InRamAssetStore::load_from_dir_with_options(dir, true)?;
    assert_eq!(included.len(), 3 + maps.len());
    for name in maps {
        let response = included.borrow_response(&format!("/{name}?v=2"), None);
        assert_eq!(response.status, 200);
        assert_eq!(
            response.header("Content-Type"),
            Some("application/json; charset=utf-8")
        );
        assert_eq!(response.body, b"{}");
    }
    Ok(())
}
