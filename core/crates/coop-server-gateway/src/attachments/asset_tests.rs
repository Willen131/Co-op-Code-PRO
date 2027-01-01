use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};

fn resolved_source(path: &std::path::Path) -> std::io::Result<Value> {
    let resolved = path.canonicalize()?;
    Ok(json!(coop_primitives::strip_win32_verbatim_prefix(
        &resolved.to_string_lossy()
    )))
}

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

struct Assets {
    store: Arc<AttachmentStore>,
    db: Arc<SqliteKernel>,
    session: AuthenticatedSession,
    root: PathBuf,
    dir: Fixture,
}

impl Assets {
    fn new() -> Result<Self, Box<dyn Error>> {
        let dir = Fixture::new()?;
        let root = dir.0.join("project");
        fs::create_dir(&root)?;
        fs::write(root.join("icon.png"), STANDARD.decode(PNG)?)?;
        fs::create_dir(dir.0.join("userdata"))?;
        let db = Arc::new(SqliteKernel::open(&dir.0.join("userdata/statev2.sqlite"))?);
        let cwd = root.display().to_string();
        db.submit_write(move |tx| {
            tx.execute("INSERT INTO projection_projects
                (project_id,title,workspace_root,scripts_json,created_at,updated_at,favicon_path)
                VALUES ('p','test',?1,'[]','t','t','icon.png')", [cwd])?;
            tx.execute("INSERT INTO orchestration_v2_projection_threads
                (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
                VALUES ('t','p','thread','codex','default','default','t','t','{}')", [])?;
            let item = json!({"type":"dynamic_tool", "output":{"content":[
                {"type":"text","text":"image"},
                {"type":"image","mimeType":"image/svg+xml","data":PNG},
                {"type":"image","mimeType":"image/jpeg"},
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG}},
                {"type":"image","mimeType":"image/png","data":PNG},
                {"type":"image","mimeType":"image/jpeg","data":PNG}
            ]}});
            tx.execute("INSERT INTO orchestration_v2_projection_turn_items
                (turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
                VALUES ('i','t',1,'dynamic_tool','completed','t',?1)", [item.to_string()])?;
            Ok(())
        })?;
        Ok(Self {
            store: dir.store()?,
            dir,
            root,
            db,
            session: AuthenticatedSession {
                session_id: "local".into(),
                subject: "owner".into(),
                method: "cookie".into(),
                scopes: vec!["orchestration:read".into(), "filesystem:read".into()],
                is_mobile_access: false,
                is_mcp_client: false,
                jkt: None,
                renewable: false,
                expires_at: crate::auth::unix_now_secs() + 1800,
            },
        })
    }
    async fn mint(&self, resource: Value) -> Result<Value, GatewayError> {
        create_asset_url(
            &self.store,
            &self.db,
            None,
            &self.session,
            &json!({"resource":resource}),
        )
        .await
    }

    async fn get(&self, result: &Value) -> Result<Response, Box<dyn Error>> {
        let path = result["relativeUrl"]
            .as_str()
            .and_then(|url| url.strip_prefix("/api/assets/"))
            .ok_or("URL")?;
        Ok(attachment_asset(
            State(self.store.clone()),
            Method::GET,
            AxumPath(path.to_owned()),
            HeaderMap::new(),
        )
        .await)
    }
}

#[tokio::test]
async fn signed_http_ranges_expiry_revision_and_path_binding() -> TestResult {
    let fixture = Assets::new()?;
    let original = fixture.root.join("movie clip.mp4");
    fs::write(&original, b"0123456789")?;
    let resource = json!({"_tag":"media-file","threadId":"t","path":original,"hostOnly":true,"disposition":"attachment"});
    let first = fixture.mint(resource.clone()).await?;
    let second = fixture.mint(resource.clone()).await?;
    assert_eq!(first["fileRevision"], second["fileRevision"]);
    assert_ne!(first["relativeUrl"], second["relativeUrl"]);
    assert_eq!(first["sourcePath"], resolved_source(&original)?);
    assert_eq!(first["expiresAt"], fixture.session.expires_at * 1000);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let url = format!("{base}{}", first["relativeUrl"].as_str().ok_or("URL")?);
    let server = axum::serve(listener, fixture.store.clone().router());
    let checks = async {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(5))
            .build()?;
        let head = client.head(&url).send().await?;
        assert_eq!(head.status(), 200);
        assert_eq!(head.headers()[header::CONTENT_LENGTH], "10");
        assert_eq!(head.headers()[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(
            head.headers()[header::CONTENT_DISPOSITION],
            "attachment; filename*=UTF-8''movie%20clip.mp4"
        );
        assert!(head.bytes().await?.is_empty());
        for (range, content_range, body) in [
            ("bytes=2-4", "bytes 2-4/10", "234"),
            ("bytes=-2", "bytes 8-9/10", "89"),
            ("bytes=7-", "bytes 7-9/10", "789"),
        ] {
            let partial = client.get(&url).header(header::RANGE, range).send().await?;
            assert_eq!(partial.status(), 206);
            assert_eq!(partial.headers()[header::CONTENT_RANGE], content_range);
            assert_eq!(partial.bytes().await?, body);
        }
        let bad = client
            .get(&url)
            .header(header::RANGE, "bytes=10-")
            .send()
            .await?;
        assert_eq!(bad.status(), 416);
        assert_eq!(bad.headers()[header::CONTENT_RANGE], "bytes */10");
        assert_eq!(
            client.get(format!("{url}.html")).send().await?.status(),
            404
        );
        assert_eq!(
            client
                .get(url.replace("/assets/", "/assets/x"))
                .send()
                .await?
                .status(),
            404
        );
        let token = url.rsplit('/').nth(1).ok_or("token")?;
        let mut claims: Value = fixture.store.signer.verify_and_decode(token)?;
        let calls = || {
            fixture
                .store
                .resolve_calls
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        let before = calls();
        for (key, value) in [("version", json!(2)), ("expiresAt", json!(now_ms() - 1))] {
            let old = claims[key].take();
            claims[key] = value;
            let invalid = url.replace(token, &fixture.store.signer.sign(&claims)?);
            assert_eq!(client.get(invalid).send().await?.status(), 404);
            assert_eq!(calls(), before);
            claims[key] = old;
        }
        fs::write(&original, b"updated")?;
        assert_eq!(client.get(&url).send().await?.status(), 404);
        let changed = fixture.mint(resource).await?;
        assert_ne!(first["fileRevision"], changed["fileRevision"]);
        Ok::<_, Box<dyn Error>>(())
    };
    tokio::select! {
        result = checks => result,
        result = async { server.await } => Err(format!("unexpected server shutdown: {result:?}").into()),
    }
}

#[tokio::test]
async fn sources_dimensions_authoritative_icon_and_sandbox() -> TestResult {
    let f = Assets::new()?;
    let icon = f.root.join("icon.png");
    for resource in [
        json!({"_tag":"project-favicon","cwd":f.root,"path":"not-the-icon.svg"}),
        json!({"_tag":"workspace-file","threadId":"t","path":"icon.png"}),
        json!({"_tag":"draft-workspace-file","cwd":f.root,"path":icon}),
        json!({"_tag":"tool-output-image","itemId":"i","threadId":"t","index":1}),
        json!({"_tag":"tool-output-image","itemId":"i","threadId":"t","index":2}),
    ] {
        let result = f.mint(resource).await?;
        assert_eq!(result["imageDimensions"], json!({"width":1,"height":1}));
        let response = f.get(&result).await?;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(
            to_bytes(response.into_body(), 1024).await?,
            STANDARD.decode(PNG)?
        );
    }
    for ext in ["html", "svg"] {
        fs::write(
            f.root.join(format!("script.{ext}")),
            b"<script>alert(1)</script>",
        )?;
        let result = f
            .mint(json!({"_tag":"workspace-file","threadId":"t","path":format!("script.{ext}")}))
            .await?;
        let response = f.get(&result).await?;
        let csp = response.headers()[header::CONTENT_SECURITY_POLICY].to_str()?;
        assert!(csp.contains("sandbox") && !csp.contains("allow-same-origin"));
        assert_eq!(csp.contains("allow-scripts"), ext == "html");
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
    }
    let id = format!("pending-{}-html", uuid());
    fs::write(f.store.dir.join(format!("{id}.html")), b"<h1>app</h1>")?;
    let result = f
        .mint(json!({
            "_tag":"attachment","attachmentId":id,"renderIntent":"mcp-app",
            "disposition":"inline","fileName":"app.html"
        }))
        .await?;
    assert!(
        f.get(&result).await?.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()?
            .starts_with("sandbox ")
    );
    Ok(())
}

#[tokio::test]
async fn rejects_untrusted_clients_protected_paths_and_wrong_image_indexes() -> TestResult {
    let mut f = Assets::new()?;
    let protected = f.dir.0.join("userdata/private.png");
    fs::copy(f.root.join("icon.png"), &protected)?;
    let outside = f.dir.0.join("outside.png");
    fs::copy(f.root.join("icon.png"), &outside)?;
    fs::write(f.root.join("script.js"), b"alert(1)")?;
    for resource in [
        json!({"_tag":"media-file","threadId":"t","path":protected}),
        json!({"_tag":"draft-workspace-file","cwd":f.root,"path":protected}),
        json!({"_tag":"workspace-file","threadId":"t","path":outside}),
        json!({"_tag":"workspace-file","threadId":"t","path":"../outside.png"}),
        json!({"_tag":"workspace-file","threadId":"t","path":"script.js"}),
        json!({"_tag":"media-file","threadId":"missing","path":outside}),
        json!({"_tag":"tool-output-image","itemId":"i","threadId":"other","index":1}),
        json!({"_tag":"tool-output-image","itemId":"i","threadId":"t","index":0}),
        json!({"_tag":"tool-output-image","itemId":"i","threadId":"t","index":3}),
        json!({"_tag":"tool-output-image","itemId":"i","threadId":"t","index":8}),
    ] {
        assert!(
            matches!(
                f.mint(resource.clone()).await,
                Err(GatewayError::RpcFailure { .. } | GatewayError::BadRequest { .. })
            ),
            "{resource}"
        );
    }
    let media = json!({"_tag":"media-file","threadId":"t","path":outside});
    assert!(f.mint(media.clone()).await.is_ok());
    f.session.is_mobile_access = true;
    assert!(matches!(
        f.mint(media.clone()).await,
        Err(GatewayError::Forbidden { .. })
    ));
    f.session.is_mobile_access = false;
    f.session.is_mcp_client = true;
    assert!(matches!(
        f.mint(media.clone()).await,
        Err(GatewayError::Forbidden { .. })
    ));
    f.session.is_mcp_client = false;
    f.session.scopes.pop();
    assert!(matches!(
        f.mint(media).await,
        Err(GatewayError::MissingScope {
            scope: "filesystem:read",
            ..
        })
    ));
    f.session.scopes.clear();
    assert!(matches!(
        f.mint(json!({"_tag":"tool-output-image","threadId":"t","itemId":"i","index":1}))
            .await,
        Err(GatewayError::MissingScope {
            scope: "orchestration:read",
            ..
        })
    ));
    Ok(())
}

#[tokio::test]
async fn worktree_resolution_rechecks_projection_and_session() -> TestResult {
    let mut f = Assets::new()?;
    let checkout = f.dir.0.join("checkout");
    fs::create_dir(&checkout)?;
    let page = checkout.join("page.html");
    fs::write(&page, b"<p>worktree</p>")?;
    fs::write(f.root.join("page.html"), b"<p>project</p>")?;
    f.db.submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json=?1 WHERE thread_id='t'",
            [json!({"worktreePath":checkout}).to_string()],
        )?;
        Ok(())
    })?;
    let resource = json!({"_tag":"workspace-file","threadId":"t","path":"page.html"});
    let first = f.mint(resource.clone()).await?;
    assert_eq!(first["sourcePath"], resolved_source(&page)?);
    assert_eq!(
        to_bytes(f.get(&first).await?.into_body(), 128).await?,
        "<p>worktree</p>"
    );
    f.db.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json='{}' WHERE thread_id='t'",
            [],
        )?;
        Ok(())
    })?;
    assert_eq!(f.get(&first).await?.status(), 404);
    let project = f.mint(resource.clone()).await?;
    assert_eq!(project["sourcePath"], resolved_source(&f.root.join("page.html"))?);
    let missing = f
        .mint(json!({"_tag":"media-file","threadId":"t","path":"gone.mp4"}))
        .await;
    assert!(matches!(missing, Err(GatewayError::RpcFailure { error })
        if error["_tag"] == "AssetWorkspaceAssetNotFoundError" && error["checkedPath"] == json!(f.root.join("gone.mp4"))));
    f.session.expires_at = crate::auth::unix_now_secs() - 1;
    assert!(matches!(
        f.mint(resource).await,
        Err(GatewayError::Unauthorized { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn trusted_local_hardlinks_and_archive_ranges_keep_managed_files_isolated() -> TestResult {
    let f = Assets::new()?;
    let document = f.dir.0.join("original");
    fs::write(&document, b"%PDF-1.7\n")?;
    fs::hard_link(&document, f.root.join("paper"))?;
    let archive = f.root.join("backup.zip");
    let empty_zip = [b"PK\x05\x06".as_slice(), &[0; 18]].concat();
    fs::write(&archive, &empty_zip)?;
    fs::hard_link(&archive, f.root.join("linked.zip"))?;
    for (resource, mime, body) in [
        (
            json!({"_tag":"workspace-file","threadId":"t","path":"paper"}),
            "application/pdf",
            b"%PDF-1.7\n".as_slice(),
        ),
        (
            json!({"_tag":"media-file","threadId":"t","path":"linked.zip"}),
            "application/zip",
            empty_zip.as_slice(),
        ),
        (
            json!({"_tag":"draft-workspace-file","cwd":f.root,"path":"linked.zip"}),
            "application/zip",
            empty_zip.as_slice(),
        ),
    ] {
        let result = f.mint(resource).await?;
        let response = f.get(&result).await?;
        assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
        assert_eq!(to_bytes(response.into_body(), 128).await?, body);
    }
    let resource = json!({"_tag":"media-file","threadId":"t","path":"linked.zip"});
    let url = f.mint(resource).await?;
    let path = url["relativeUrl"]
        .as_str()
        .and_then(|url| url.strip_prefix("/api/assets/"))
        .ok_or("URL")?;
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, "bytes=0-3".parse()?);
    let partial = attachment_asset(
        State(f.store.clone()),
        Method::GET,
        AxumPath(path.to_owned()),
        headers,
    )
    .await;
    assert_eq!(partial.status(), 206);
    assert_eq!(
        to_bytes(partial.into_body(), 4).await?,
        b"PK\x05\x06".as_slice()
    );

    let id = format!("pending-{}-zip", uuid());
    fs::hard_link(&archive, f.store.dir.join(format!("{id}.zip")))?;
    assert!(
        f.mint(json!({"_tag":"attachment","attachmentId":id}))
            .await
            .is_err()
    );
    fs::hard_link(f.root.join("icon.png"), f.root.join("link.png"))?;
    assert!(
        f.mint(json!({"_tag":"project-favicon","cwd":f.root}))
            .await
            .is_err()
    );

    fs::write(f.root.join("source.js"), b"alert(1)")?;
    let download = f.mint(json!({"_tag":"media-file","threadId":"t","path":"source.js","disposition":"attachment"})).await?;
    let response = f.get(&download).await?;
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert!(
        response.headers()[header::CONTENT_DISPOSITION]
            .to_str()?
            .starts_with("attachment;")
    );
    Ok(())
}

#[test]
fn mobile_question_upload_checks_the_exact_owner_and_live_reference() -> TestResult {
    use crate::mobile_files::{MobileFileRoot, MobileFilesConfig, MobileFilesService};
    let fixture = Assets::new()?;
    let files = MobileFilesService::new(MobileFilesConfig {
        roots: vec![MobileFileRoot {
            name: "project".into(),
            path: fixture.root.clone(),
        }],
        ..Default::default()
    });
    let id = format!("{}-{}", claim::thread_sha_prefix("t"), uuid());
    let other = format!("{}-{}", claim::thread_sha_prefix("unregistered"), uuid());
    let record = json!({"questionAnswer":{"attachmentsByQuestionId":{"a":[{"id":id},{"id":other}]}}});
    fixture.db.submit_write(move |tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
             VALUES ('question','t',2,'user_input_request','completed','t',?1)",
            [record.to_string()],
        )?;
        Ok(())
    })?;
    assert!(mobile::allows_attachment(&fixture.db, &files, &id));
    assert!(!mobile::allows_attachment(&fixture.db, &files, &other));
    fixture.db.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_threads SET deleted_at='t'", [])?;
        Ok(())
    })?;
    assert!(!mobile::allows_attachment(&fixture.db, &files, &id));
    Ok(())
}
