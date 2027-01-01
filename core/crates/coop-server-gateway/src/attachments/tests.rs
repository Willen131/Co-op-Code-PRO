use super::*;
use axum::body::to_bytes;
use std::error::Error;

type TestResult = Result<(), Box<dyn Error>>;

#[path = "asset_tests.rs"]
mod asset_tests;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self, std::io::Error> {
        let temp = std::env::temp_dir();
        #[cfg(unix)]
        let temp = temp.canonicalize()?;
        let dir = temp.join(format!("attachment-test-{}", uuid()));
        fs::create_dir(&dir)?;
        Ok(Self(dir))
    }

    fn store(&self) -> Result<Arc<AttachmentStore>, Box<dyn Error>> {
        let secrets = ServerSecretStore::new(self.0.join("secrets"))?;
        secrets.set("asset-access-signing-key", &[7; 32])?;
        Ok(Arc::new(AttachmentStore::new(
            self.0.join("attachments"),
            &secrets,
        )?))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn post(store: &Arc<AttachmentStore>, token: &str, bytes: &'static str) -> StatusCode {
    attachment_upload(
        State(store.clone()),
        AxumPath(token.into()),
        HeaderMap::new(),
        Body::from(bytes),
    )
    .await
    .status()
}

#[tokio::test]
async fn original_node_token_and_failed_requests() -> TestResult {
    let dir = Fixture::new()?;
    let store = dir.store()?;
    // Node createHmac("sha256", Buffer.alloc(32, 7)), legacy image without 'type'.
    let token = "eyJ2ZXJzaW9uIjoxLCJraW5kIjoiYXR0YWNobWVudC11cGxvYWQiLCJhdHRhY2htZW50SWQiOiJwZW5kaW5nLTExMTExMTExLTIyMjItNDMzMy04NDQ0LTU1NTU1NTU1NTU1NSIsIm5hbWUiOiJpbWcucG5nIiwibWltZVR5cGUiOiJpbWFnZS9wbmciLCJzaXplQnl0ZXMiOjMsImV4cGlyZXNBdCI6NDEwMjQ0NDgwMDAwMH0.6s5LE43AbHicVyKgOh2-msEKmpqKY5vSUAAnSGNR7Wk";
    for invalid in [
        "bad.token".to_string(),
        token.replace(".6s5", ".7s5"),
        format!("{token}."),
    ] {
        assert_eq!(post(&store, &invalid, "abc").await, StatusCode::NOT_FOUND);
    }
    let mut claims: Value = store.signer.verify_and_decode(token)?;
    for (key, value) in [
        ("expiresAt", json!(0)),
        ("version", json!(2)),
        ("attachmentId", json!("../other")),
        ("sizeBytes", json!(10_485_761)),
    ] {
        let old = claims[key].take();
        claims[key] = value;
        assert_eq!(
            post(&store, &store.signer.sign(&claims)?, "abc").await,
            StatusCode::NOT_FOUND
        );
        claims[key] = old;
    }
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_LENGTH, "4".parse()?);
    assert_eq!(
        attachment_upload(
            State(store.clone()),
            AxumPath(token.into()),
            headers,
            Body::from("abc")
        )
        .await
        .status(),
        400
    );
    for body in ["", "ab", "abcd"] {
        assert_eq!(post(&store, token, body).await, 400);
    }
    assert_eq!(fs::read_dir(&store.dir)?.count(), 0);
    assert_eq!(post(&store, token, "abc").await, 204);
    let asset = "eyJ2ZXJzaW9uIjoxLCJraW5kIjoiYXR0YWNobWVudCIsImF0dGFjaG1lbnRJZCI6InBlbmRpbmctMTExMTExMTEtMjIyMi00MzMzLTg0NDQtNTU1NTU1NTU1NTU1IiwiZXhwaXJlc0F0Ijo0MTAyNDQ0ODAwMDAwfQ.6XdQ4QCxDAsqy_DfOQE79PUCdWhAWH5oc3R9YalXIPk";
    let response = attachment_asset(
        State(store.clone()),
        Method::GET,
        AxumPath(format!("{asset}/img.png")),
        HeaderMap::new(),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(to_bytes(response.into_body(), 3).await?, "abc");
    assert_eq!(
        fs::read(
            store
                .dir
                .join("pending-11111111-2222-4333-8444-555555555555.png")
        )?,
        b"abc"
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_a_stream_removes_partial_file_and_releases_permit() -> TestResult {
    let dir = Fixture::new()?;
    let store = dir.store()?;
    let source = dir.0.join("chunks");
    fs::write(&source, [1; 1024])?;
    let mut file = tokio::fs::File::open(source).await?;
    file.set_max_buf_size(1);
    let upload = store
        .create_upload_url(&json!({"name":"x.png","mimeType":"image/png","sizeBytes":1024}))?;
    let token = upload["relativeUrl"]
        .as_str()
        .and_then(|url| url.rsplit('/').next())
        .ok_or("missing token")?;
    let mut request = Box::pin(attachment_upload(
        State(store.clone()),
        AxumPath(token.to_owned()),
        HeaderMap::new(),
        Body::new(reqwest::Body::from(file)),
    ));
    std::future::poll_fn(|cx| {
        assert!(request.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    assert_eq!(store.permits.available_permits(), 7);
    let part = fs::read_dir(&store.dir)?.next().ok_or("missing part")??;
    assert!(part.file_name().to_string_lossy().ends_with(".part"));
    drop(request);
    assert_eq!(store.permits.available_permits(), 8);
    assert_eq!(fs::read_dir(&store.dir)?.count(), 0);
    Ok(())
}

#[test]
fn rejects_links_and_non_regular_files() -> TestResult {
    let dir = Fixture::new()?;
    let store = dir.store()?;
    let id = format!("pending-{}-pdf", uuid());
    let path = store.dir.join(format!("{id}.pdf"));
    let source = dir.0.join("other");
    fs::write(&source, "unrelated")?;
    let input = json!({"resource":{"_tag":"attachment","attachmentId":id}});
    fs::create_dir(&path)?;
    assert!(store.create_asset_url(&input).is_err());
    fs::remove_dir(&path)?;
    #[cfg(windows)]
    let link = std::os::windows::fs::symlink_file(&source, &path);
    #[cfg(unix)]
    let link = std::os::unix::fs::symlink(&source, &path);
    #[cfg(windows)]
    if link.as_ref().is_err_and(|e| e.raw_os_error() == Some(1314)) {
        return Ok(());
    }
    link?;
    assert!(store.create_asset_url(&input).is_err());
    assert!(open_regular(&path).is_err());
    store.delete_pending(&id)?;
    assert!(path.is_symlink());
    assert_eq!(fs::read(source)?, b"unrelated");
    Ok(())
}

#[tokio::test]
async fn concurrent_publish_retry_signed_range_and_delete() -> TestResult {
    let dir = Fixture::new()?;
    let store = dir.store()?;
    let url = store.create_upload_url(
        &json!({"type":"file","name":"report.PDF","mimeType":"application/pdf","sizeBytes":3}),
    )?;
    let id = url["attachmentId"].as_str().ok_or("missing id")?;
    assert!(id.ends_with("-pdf"));
    let token = url["relativeUrl"]
        .as_str()
        .and_then(|s| s.strip_prefix("/api/attachments/upload/"))
        .ok_or("bad URL")?;
    let (left, right) = tokio::join!(post(&store, token, "abc"), post(&store, token, "xyz"));
    assert!(matches!(
        (left.as_u16(), right.as_u16()),
        (204, 409) | (409, 204)
    ));
    let original = if left == 204 { "abc" } else { "xyz" };
    assert_eq!(post(&store, token, original).await, 204);
    assert_eq!(fs::read_dir(&store.dir)?.count(), 1);
    let payload = json!({"resource":{"_tag":"attachment","attachmentId":id,"fileName":"report.pdf","mimeType":"text/html","disposition":"inline"}});
    let asset = store.create_asset_url(&payload)?;
    let path = asset["relativeUrl"]
        .as_str()
        .and_then(|s| s.strip_prefix("/api/assets/"))
        .ok_or("bad asset url")?;
    let (read_token, _) = path.split_once('/').ok_or("missing name")?;
    assert_eq!(post(&store, read_token, original).await, 404);
    let read = |p: String, m: Method, h: HeaderMap| {
        attachment_asset(State(store.clone()), m, AxumPath(p), h)
    };
    assert_eq!(
        read(format!("{token}/img.png"), Method::GET, HeaderMap::new())
            .await
            .status(),
        404
    );
    let head = read(path.into(), Method::HEAD, HeaderMap::new()).await;
    assert_eq!(head.headers()[header::CONTENT_LENGTH], "3");
    assert_eq!(head.headers()[header::CONTENT_TYPE], "application/pdf");
    assert!(to_bytes(head.into_body(), 0).await?.is_empty());
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, "bytes=1-".parse()?);
    let partial = read(path.into(), Method::GET, headers).await;
    assert_eq!(partial.status(), 206);
    assert_eq!(to_bytes(partial.into_body(), 2).await?, &original[1..]);
    let stored = store.dir.join(format!("{id}.pdf"));
    fs::write(stored.with_extension("pdf.txt"), b"text")?;
    store.delete_pending(id)?;
    store.delete_pending(id)?;
    assert_eq!(fs::read_dir(&store.dir)?.count(), 0);
    assert_eq!(
        read(path.into(), Method::GET, HeaderMap::new())
            .await
            .status(),
        404
    );
    Ok(())
}

#[test]
fn limits_and_pending_only_deletion() -> TestResult {
    let dir = Fixture::new()?;
    let store = dir.store()?;
    for (kind, mime, size) in [
        ("image", "image/jpeg", 10_485_760),
        ("file", "text/plain", 52_428_800),
    ] {
        let issue = |bytes| {
            store.create_upload_url(
                &json!({"type":kind,"name":"data.part","mimeType":mime,"sizeBytes":bytes}),
            )
        };
        let valid = issue(size)?;
        if kind == "file" {
            assert!(
                valid["attachmentId"]
                    .as_str()
                    .is_some_and(|s| s.ends_with("-bin"))
            );
        }
        assert!(issue(0).is_err());
        assert!(issue(size + 1).is_err());
    }
    assert!(
        store
            .create_upload_url(&json!({"name":"x.svg","mimeType":"image/svg+xml","sizeBytes":1}))
            .is_err()
    );
    let id = format!("pending-other-{}", uuid());
    let path = store.dir.join(format!("{id}.png"));
    fs::write(&path, b"protected")?;
    store.delete_pending(&id)?;
    assert!(path.is_file());
    Ok(())
}

#[test]
fn stage3_unknown_references_preserve_shared_attachment() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.store()?;
    let id = format!("parent-{}",uuid());
    let path = store.dir.join(format!("{id}.png"));
    fs::write(&path,b"shared")?;
    store.cleanup_deleted_thread("parent",&Default::default());
    assert!(path.exists());
    store.cleanup_deleted_thread("parent",&[id].into_iter().collect());
    assert!(path.exists());
    store.cleanup_deleted_thread("parent",&["other".to_owned()].into_iter().collect());
    assert!(!path.exists());
    Ok(())
}
