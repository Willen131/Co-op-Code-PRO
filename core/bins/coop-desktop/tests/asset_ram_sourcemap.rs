use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use coop_desktop::tray_window::{InRamAssetStore, TrayWindowError};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

struct TempBundleDir(PathBuf);

impl TempBundleDir {
    fn new(tag: &str) -> TestResult<Self> {
        let path = std::env::temp_dir().join(format!(
            "coop-desktop-asset-{tag}-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        self.0.as_path()
    }
}

impl Drop for TempBundleDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn populate_bundle(root: &Path) -> TestResult {
    fs::create_dir_all(root.join("assets"))?;
    fs::create_dir_all(root.join("nested"))?;
    fs::create_dir_all(root.join("nested.map"))?;
    fs::write(
        root.join("index.html"),
        b"<!doctype html><html><body>shell</body></html>",
    )?;
    fs::write(root.join("assets/app.js"), b"console.log('app');")?;
    fs::write(root.join("assets/style.css"), b"body{margin:0}")?;
    fs::write(root.join("assets/manifest.map.json"), b"{\"maps\":true}")?;
    fs::write(root.join("nested.map/index.js"), b"export const ok = true;")?;
    fs::write(root.join("root.map"), b"{\"file\":\"root\"}")?;
    fs::write(root.join("assets/app.js.map"), b"{\"file\":\"app.js\"}")?;
    fs::write(
        root.join("assets/style.css.MAP"),
        b"{\"file\":\"style.css\"}",
    )?;
    fs::write(root.join("nested/chunk.js.map"), b"{\"file\":\"chunk.js\"}")?;
    Ok(())
}

fn assert_missing_map_404(store: &InRamAssetStore, request_path: &str) {
    let response = store.serve_request(request_path, None);
    assert_eq!(response.status, 404, "expected 404 for {request_path}");
    assert!(
        response.body.is_empty(),
        "expected empty body for {request_path}"
    );
    assert_eq!(response.header("Content-Length"), Some("0"));
    assert_eq!(response.header("Cache-Control"), Some("no-store"));
    assert!(store.resolve(request_path).is_err());
}

#[test]
fn load_from_dir_skips_sourcemaps_by_default_and_serves_empty_404() -> TestResult {
    let load_default: fn(&Path) -> Result<InRamAssetStore, TrayWindowError> =
        InRamAssetStore::load_from_dir;
    let load_with_opts: fn(&Path, bool) -> Result<InRamAssetStore, TrayWindowError> =
        InRamAssetStore::load_from_dir_with_options;

    let bundle = TempBundleDir::new("default-skip")?;
    populate_bundle(bundle.path())?;

    let default_store = {
        #[cfg(windows)]
        let _exclusive = {
            use std::os::windows::fs::OpenOptionsExt as _;
            fs::File::options()
                .read(true)
                .share_mode(0)
                .open(bundle.path().join("assets/app.js.map"))?
        };
        load_default(bundle.path())?
    };
    let explicit_false = load_with_opts(bundle.path(), false)?;

    for store in [&default_store, &explicit_false] {
        assert_eq!(store.len(), 5);
        let app_js = store.serve_request("/assets/app.js?v=1", None);
        assert_eq!(app_js.status, 200);
        assert_eq!(app_js.body, b"console.log('app');");
        assert_eq!(
            store.serve_request("/nested.map/index.js", None).body,
            b"export const ok = true;"
        );
        assert_eq!(
            store.serve_request("/assets/manifest.map.json", None).body,
            b"{\"maps\":true}"
        );
        let spa = store.serve_request("/threads/42?tab=chat", None);
        assert_eq!(spa.status, 200);
        assert_eq!(spa.header("Content-Type"), Some("text/html; charset=utf-8"));

        for missing in [
            "/root.map",
            "/root.map?rev=1",
            "/assets/app.js.map",
            "/assets/app.js.map?v=42&cache=0",
            "/assets/style.css.MAP?debug=1#src",
            "/nested/chunk.js.map?t=99",
            "/assets/app.js%2Emap?v=1",
            "/assets/nonexistent.js.map?v=9",
        ] {
            assert_missing_map_404(store, missing);
        }
    }
    Ok(())
}

#[test]
fn load_from_dir_with_options_includes_sourcemaps_when_enabled() -> TestResult {
    let bundle = TempBundleDir::new("include-maps")?;
    populate_bundle(bundle.path())?;

    let store = InRamAssetStore::load_from_dir_with_options(bundle.path(), true)?;
    assert_eq!(store.len(), 9);

    for (path, expected_body) in [
        ("/root.map?rev=1", b"{\"file\":\"root\"}" as &[u8]),
        ("/assets/app.js.map?v=42", b"{\"file\":\"app.js\"}"),
        (
            "/assets/style.css.MAP?debug=1#src",
            b"{\"file\":\"style.css\"}",
        ),
        ("/nested/chunk.js.map?t=99", b"{\"file\":\"chunk.js\"}"),
    ] {
        let response = store.serve_request(path, None);
        assert_eq!(response.status, 200, "expected 200 for {path}");
        assert_eq!(
            response.header("Content-Type"),
            Some("application/json; charset=utf-8")
        );
        assert_eq!(response.body.as_slice(), expected_body);
    }

    assert_missing_map_404(&store, "/assets/ghost.js.map?v=7&src=1");
    Ok(())
}
