use super::dispatch;
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TestDirectory(PathBuf);
impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> Result<(TestDirectory, PathBuf, SqliteKernel), Box<dyn std::error::Error>> {
    let temp = std::env::temp_dir();
    #[cfg(unix)]
    let temp = temp.canonicalize()?;
    let base = temp.join(format!("coop-files-{:x}", rand::random::<u128>()));
    fs::create_dir(&base)?;
    let dir = TestDirectory(base);
    let root = dir.0.join("project");
    fs::create_dir(&root)?;
    fs::create_dir(dir.0.join("userdata"))?;
    let db = SqliteKernel::open(&dir.0.join("userdata/statev2.sqlite"))?;
    let workspace = root.display().to_string();
    db.submit_write(move |tx| {
        tx.execute("INSERT INTO projection_projects (project_id,title,workspace_root,scripts_json,created_at,updated_at) VALUES ('p','test',?1,'[]','t','t')", [workspace])?;
        Ok(())
    })?;
    Ok((dir, root, db))
}

#[test]
fn monorepo_previews_use_guarded_session_reads_without_expanding_write_or_mcp_access() -> TestResult {
    let (_dir, repo, db) = fixture()?;
    assert!(super::git::init(&repo));
    let cwd = repo.join("包 one");
    fs::create_dir(&cwd)?;
    let workspace = cwd.display().to_string();
    db.submit_write(move |tx| {
        tx.execute("UPDATE projection_projects SET workspace_root=?1 WHERE project_id='p'", [workspace])?;
        Ok(())
    })?;
    let path = repo.join("Makefile");
    fs::write(&path, "target:")?;
    let payload = json!({"cwd":cwd,"relativePath":path,"contents":"blocked"});
    let call = |method| super::dispatch_session(method, &payload, "", &db, &local());
    assert_eq!(call("projects.readFile")?["contents"], "target:");
    assert!(call("projects.writeFile").is_err());
    assert!(dispatch("projects.readFile", &payload, "", &db).is_err());
    assert_eq!(fs::read_to_string(&path)?, "target:");
    let (mut asset, actual) = super::open_local_asset(&db, &cwd.to_string_lossy(), &path.to_string_lossy())?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut asset, &mut bytes)?;
    assert_eq!(actual, path.canonicalize()?);
    assert_eq!(bytes, b"target:");
    db.shutdown()?;
    Ok(())
}

#[test]
fn writes_only_inside_registered_non_git_paths_and_preserves_bom() -> TestResult {
    let (dir, root, db) = fixture()?;
    let write = |cwd: &std::path::Path, path: &str| {
        dispatch(
            "projects.writeFile",
            &json!({"cwd":cwd,"relativePath":path,"contents":"new"}),
            "",
            &db,
        )
    };
    let outside = dir.0.join("outside");
    fs::create_dir(&outside)?;
    assert!(write(&outside, "file").is_err());
    fs::create_dir(root.join("bare"))?;
    fs::write(root.join("bare/HEAD"), "ref")?;
    fs::write(root.join("bare/commondir"), ".")?;
    for path in [
        "../outside/file",
        ".git/config",
        "GIT~1/hooks/pre-commit",
        "bare/config",
        ".Git. /file",
    ] {
        assert!(write(&root, path).is_err(), "{path}");
    }
    assert!(write(&root, &root.join("file").display().to_string()).is_err());
    assert!(!outside.join("file").exists());
    assert_eq!(
        write(&root, "tmp/../src/new")?,
        json!({"relativePath":"src/new"})
    );
    fs::write(root.join("src/new"), "\u{feff}previous")?;
    write(&root, "src/new")?;
    assert_eq!(fs::read_to_string(root.join("src/new"))?, "\u{feff}new");
    assert!(dispatch("projects.listEntries", &json!({"cwd":outside}), "", &db).is_err());
    assert!(
        dispatch(
            "projects.listEntries",
            &json!({"cwd":root,"directoryPath":"../outside"}),
            "",
            &db
        )
        .is_err()
    );
    db.shutdown()?;
    Ok(())
}

#[test]
fn rejects_binary_and_internal_files_and_handles_missing_and_split_utf8() -> TestResult {
    let (dir, root, db) = fixture()?;
    let read = |path: &str| {
        dispatch(
            "projects.readFile",
            &json!({"cwd":root,"relativePath":path,"allowMissing":true}),
            "",
            &db,
        )
    };
    assert_eq!(
        read("missing/path")?,
        json!({"relativePath":"missing/path","contents":"","byteLength":0,"truncated":false,"exists":false})
    );
    fs::write(root.join("binary"), [0xff])?;
    assert!(read("binary").is_err());
    fs::write(root.join("binary"), [0])?;
    assert!(read("binary").is_err());
    let private = dir.0.join("userdata/private");
    fs::write(&private, "private")?;
    assert!(read(&private.display().to_string()).is_err());
    let prefix = "x".repeat(1024 * 1024 - 1);
    fs::write(root.join("large"), format!("{prefix}界"))?;
    let result = read("large")?;
    assert_eq!(result["contents"], prefix);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["byteLength"], 1024 * 1024 + 2);
    fs::write(root.join("doc"), b"%PDF-")?;
    let metadata = dispatch(
        "filesystem.getMetadata",
        &json!({"paths":[private,root,root.join("doc"),"relative",root.join("doc")]}),
        "",
        &db,
    )?;
    assert_eq!(
        metadata["entries"],
        json!([null,{"kind":"directory"},{"kind":"file","byteLength":5,"mimeType":"application/pdf"},null,{"kind":"file","byteLength":5,"mimeType":"application/pdf"}])
    );
    db.shutdown()?;
    Ok(())
}

#[test]
fn finds_utf16_word_ranges_and_limits_filtered_results() -> TestResult {
    let (_dir, root, db) = fixture()?;
    assert!(super::git::init(&root));
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("src/file"),
        "🙂 NeEdle needlework needle\nneedle\n[invalid\n",
    )?;
    fs::write(root.join("photo.PNG"), [0xff])?;
    let call = |method: &str, mut data: Value| {
        data["cwd"] = json!(root);
        dispatch(method, &data, "", &db)
    };
    assert_eq!(
        call("filesystem.browse", json!({"partialPath":"./S"}))?["entries"],
        json!([{"name":"src","fullPath":root.join("src")}])
    );
    let result = call(
        "projects.searchEntries",
        json!({"query":"","imageOnly":true,"limit":1}),
    )?;
    assert_eq!(
        result,
        json!({"entries":[{"path":"photo.PNG","kind":"file"}],"truncated":false})
    );
    let result = call(
        "projects.searchContents",
        json!({"query":"needle","limit":1,"caseSensitive":false,"wholeWord":true,"useRegex":false}),
    )?;
    assert_eq!(result["truncated"], true);
    assert_eq!(
        result["matches"][0]["matchRanges"],
        json!([{"start":3,"end":9},{"start":21,"end":27}])
    );
    let fallback = call(
        "projects.searchContents",
        json!({"query":"[invalid","limit":5,"caseSensitive":true,"wholeWord":false,"useRegex":true}),
    )?;
    assert!(fallback["regexFallbackError"].is_string());
    assert_eq!(fallback["matches"][0]["lineNumber"], 3);
    db.shutdown()?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_escape_even_when_descendants_are_missing() -> TestResult {
    let (dir, root, db) = fixture()?;
    std::os::unix::fs::symlink(&dir.0, root.join("link"))?;
    std::os::unix::fs::symlink(dir.0.join("missing"), root.join("dangling"))?;
    for path in ["link/missing", "dangling"] {
        for method in ["projects.readFile", "projects.writeFile"] {
            assert!(
                dispatch(
                    method,
                    &json!({"cwd":root,"relativePath":path,"allowMissing":true,"contents":"oops"}),
                    "",
                    &db
                )
                .is_err()
            );
        }
    }
    assert!(!dir.0.join("missing").exists());
    db.shutdown()?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn nofollow_rejects_a_live_symlink_and_directory_listing_stays_pinned() -> TestResult {
    let (_dir, root, db) = fixture()?;
    let folder = root.join("sub");
    fs::create_dir(&folder)?;
    fs::write(folder.join("original"), "safe")?;
    let link = root.join("link");
    std::os::unix::fs::symlink(folder.join("original"), &link)?;
    assert!(crate::mobile_files_fs::open_nofollow(&link).is_err());
    assert!(super::open_local_asset(&db, &root.to_string_lossy(), "link").is_err());

    let pinned = super::Directory::open(&folder).map_err(super::Fault::gateway)?;
    let mut entries = pinned.entries()?;
    fs::rename(&folder, root.join("renamed"))?;
    fs::create_dir(&folder)?;
    fs::write(folder.join("replacement"), "different")?;
    let entry = entries.next().ok_or("missing original entry")??;
    assert_eq!(entry.file_name(), "original");
    assert!(entries.next().is_none());
    assert!(pinned.verify().is_err());
    assert!(pinned.entries().is_err());
    db.shutdown()?;
    Ok(())
}

#[test]
fn lists_ignored_files_without_descending_into_ignored_directories() -> TestResult {
    let (_dir, root, db) = fixture()?;
    assert!(super::git::init(&root));
    fs::write(root.join(".gitignore"), "*.log\nbuild/\n")?;
    fs::write(root.join("a.log"), "1234")?;
    fs::write(root.join("keep.txt"), "hello")?;
    fs::create_dir(root.join("build"))?;
    fs::write(root.join("build/out.log"), "ignored")?;
    let files = dispatch(
        "projects.listIgnoredFiles",
        &json!({"cwd":root,"query":"A.L"}),
        "",
        &db,
    )?;
    assert_eq!(
        files,
        json!({"files":[{"path":"a.log","byteLength":4}],"truncated":false})
    );
    let direct = dispatch(
        "projects.listEntries",
        &json!({"cwd":root,"directoryPath":""}),
        "",
        &db,
    )?;
    assert!(direct["entries"].as_array().is_some_and(|items| {
        items.contains(&json!({"path":"a.log","kind":"file","ignored":true}))
    }));
    let index = dispatch("projects.listEntries", &json!({"cwd":root}), "", &db)?;
    assert_eq!(
        index["entries"],
        json!([{"path":".gitignore","kind":"file"},{"path":"keep.txt","kind":"file"}])
    );
    db.shutdown()?;
    Ok(())
}

fn local() -> crate::auth::AuthenticatedSession {
    crate::auth::AuthenticatedSession {
        session_id: "test-desktop".into(),
        subject: "desktop".into(),
        scopes: vec!["filesystem:read".into(), "filesystem:write".into()],
        method: "desktop".into(),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: i64::MAX,
        renewable: false,
    }
}

fn file_failure(
    result: super::Result<Value>,
    tag: &str,
    failure: &str,
    operation: &str,
) -> TestResult {
    let Err(crate::GatewayError::RpcFailure { error }) = result else {
        return Err(format!("expected a typed RPC failure, got {result:?}").into());
    };
    assert_eq!(error["_tag"], tag);
    assert_eq!(error["failure"], failure);
    assert_eq!(error["operation"], operation);
    for key in ["message", "operationPath", "cwd", "relativePath"] {
        assert!(
            error[key].as_str().is_some_and(|v| !v.is_empty()),
            "{error}"
        );
    }
    Ok(())
}

#[test]
fn distinguishes_lexical_protected_binary_and_io_errors() -> TestResult {
    let (dir, root, db) = fixture()?;
    fs::create_dir(root.join("sub"))?;
    fs::write(root.join("nul-byte"), [0])?;
    fs::write(root.join("bad-utf8"), [255])?;
    fs::write(dir.0.join("userdata/private"), "secret")?;
    let call = |method: &str, cwd: &std::path::Path, path: &str| {
        super::dispatch_session(
            method,
            &json!({"cwd":cwd,"relativePath":path,"contents":"no"}),
            "",
            &db,
            &local(),
        )
    };
    for (method, tag) in [
        ("projects.readFile", "ProjectReadFileError"),
        ("projects.writeFile", "ProjectWriteFileError"),
    ] {
        for path in [".", "sub", "sub/.."] {
            file_failure(call(method, &root, path), tag, "path_not_file", "stat")?;
        }
        file_failure(
            call(method, &root, "../outside"),
            tag,
            "workspace_path_outside_root",
            "realpath-target",
        )?;
        file_failure(
            call(method, &root.join("missing"), "a"),
            tag,
            "operation_failed",
            "realpath-workspace-root",
        )?;
        file_failure(
            call(method, &dir.0.join("userdata"), "private"),
            tag,
            "resolved_path_outside_root",
            "realpath-workspace-root",
        )?;
    }
    let read = |path: &str| call("projects.readFile", &root, path);
    for path in ["nul-byte", "bad-utf8"] {
        file_failure(read(path), "ProjectReadFileError", "binary_file", "read")?;
    }
    file_failure(
        read("missing"),
        "ProjectReadFileError",
        "operation_failed",
        "open",
    )?;
    file_failure(
        read(&dir.0.join("userdata/private").to_string_lossy()),
        "ProjectReadFileError",
        "resolved_path_outside_root",
        "realpath-target",
    )?;
    file_failure(
        call("projects.writeFile", &root, ".git/config"),
        "ProjectWriteFileError",
        "resolved_path_outside_root",
        "realpath-target",
    )?;
    assert_eq!(
        fs::read_to_string(dir.0.join("userdata/private"))?,
        "secret"
    );
    db.shutdown()?;
    Ok(())
}

#[test]
fn local_hardlinks_preserve_bom_and_support_assets_metadata_and_search() -> TestResult {
    use std::io::Read;
    let (dir, root, db) = fixture()?;
    assert!(super::git::init(&root));
    let origin = dir.0.join("origin");
    fs::write(&origin, "\u{feff}previous")?;
    fs::hard_link(&origin, root.join("alias"))?;
    let call = |method: &str, p: &Value| super::dispatch_session(method, p, "", &db, &local());
    let payload = json!({"cwd":root,"relativePath":"alias","contents":"needle"});
    assert_eq!(call("projects.readFile", &payload)?["contents"], "previous");
    for method in ["projects.readFile", "projects.writeFile"] {
        assert!(dispatch(method, &payload, "", &db).is_err());
    }
    assert_eq!(fs::read_to_string(&origin)?, "\u{feff}previous");
    call("projects.writeFile", &payload)?;
    assert_eq!(fs::read_to_string(&origin)?, "\u{feff}needle");
    let doc = dir.0.join("doc");
    fs::write(&doc, b"%PDF-test")?;
    fs::hard_link(&doc, root.join("paper"))?;
    let metadata = json!({"paths":[root.join("paper")]});
    assert_eq!(
        call("filesystem.getMetadata", &metadata)?["entries"][0]["mimeType"],
        "application/pdf"
    );
    assert_eq!(
        dispatch("filesystem.getMetadata", &metadata, "", &db)?["entries"],
        json!([null])
    );
    let (mut file, path) = super::open_local_asset(&db, &root.to_string_lossy(), "paper")?;
    assert_eq!(path, root.join("paper").canonicalize()?);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    assert_eq!(bytes, b"%PDF-test");
    drop(file);
    assert!(super::open_local_asset(&db, &root.to_string_lossy(), "../doc").is_err());
    assert!(
        super::open_local_asset(
            &db,
            &root.to_string_lossy(),
            &dir.0.join("userdata/statev2.sqlite").to_string_lossy()
        )
        .is_err()
    );
    fs::write(dir.0.join("rules"), "skip.txt\n")?;
    fs::hard_link(dir.0.join("rules"), root.join(".gitignore"))?;
    fs::write(root.join("skip.txt"), "needle")?;
    fs::write(root.join("private.txt"), "needle")?;
    let search = json!({"cwd":root,"query":"needle","limit":20,"caseSensitive":true,"wholeWord":false,"useRegex":false});
    let hits = call("projects.searchContents", &search)?;
    let hits = hits["matches"].as_array().ok_or("matches")?;
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0]["path"], "alias");
    assert_eq!(hits[1]["path"], "private.txt");
    let canon = root.canonicalize()?;
    let external = |method: &str, p: &Value| {
        super::inspect_external(method, p, &canon, &db, |s| s == "private.txt")
    };
    for name in ["alias", "private.txt"] {
        assert!(external("projects.readFile", &json!({"relativePath":name})).is_err());
    }
    let hits = external("projects.searchContents", &search)?;
    assert!(
        !hits["matches"]
            .as_array()
            .ok_or("matches")?
            .iter()
            .any(|hit| hit["path"] == "alias" || hit["path"] == "private.txt")
    );
    db.shutdown()?;
    Ok(())
}

#[test]
fn only_scoped_local_clients_can_list_one_host_level() -> TestResult {
    let (dir, root, db) = fixture()?;
    let host = dir.0.join("host");
    fs::create_dir_all(host.join("sub"))?;
    fs::write(host.join("sub/file"), "ok")?;
    let p = json!({"cwd":host,"directoryPath":""});
    let list = |session: &crate::auth::AuthenticatedSession, p: &Value| {
        super::dispatch_session("projects.listEntries", p, "", &db, session)
    };
    assert_eq!(
        list(&local(), &p)?,
        json!({"entries":[{"kind":"directory","path":"sub"}],"truncated":false})
    );
    assert_eq!(
        list(&local(), &json!({"cwd":host,"directoryPath":"sub"}))?["entries"],
        json!([{"kind":"file","path":"sub/file"}])
    );
    assert!(dispatch("projects.listEntries", &p, "", &db).is_err());
    assert!(list(&local(), &json!({"cwd":host})).is_err());
    assert!(list(&local(), &json!({"cwd":host,"directoryPath":"../project"})).is_err());
    assert!(
        list(
            &local(),
            &json!({"cwd":dir.0.join("userdata"),"directoryPath":""})
        )
        .is_err()
    );
    let visible = list(&local(), &json!({"cwd":dir.0,"directoryPath":""}))?;
    assert!(
        !visible["entries"]
            .as_array()
            .ok_or("entries")?
            .iter()
            .any(|e| e["path"] == "userdata")
    );
    let mut phone = local();
    phone.is_mobile_access = true;
    let mut mcp = local();
    mcp.is_mcp_client = true;
    let mut writer = local();
    writer.scopes.remove(0);
    for session in [phone, mcp, writer] {
        assert!(list(&session, &p).is_err());
        assert!(
            super::dispatch_session(
                "projects.readFile",
                &json!({"cwd":root,"relativePath":"a","allowMissing":true}),
                "",
                &db,
                &session
            )
            .is_err()
        );
    }
    let mut reader = local();
    reader.scopes.truncate(1);
    assert_eq!(list(&reader, &p)?["entries"][0]["path"], "sub");
    assert!(
        super::dispatch_session(
            "projects.writeFile",
            &json!({"cwd":root,"relativePath":"bad","contents":"x"}),
            "",
            &db,
            &reader
        )
        .is_err()
    );
    for method in [
        "projects.searchEntries",
        "projects.searchContents",
        "projects.listIgnoredFiles",
        "projects.writeFile",
    ] {
        let data = json!({"cwd":host,"query":"ok","limit":10,"caseSensitive":true,"wholeWord":false,"useRegex":false,"relativePath":"bad","contents":"x","directoryPath":""});
        assert!(super::dispatch_session(method, &data, "", &db, &local()).is_err());
    }
    assert!(!host.join("bad").exists());
    assert!(!root.join("bad").exists());
    for n in 0..4096 {
        fs::File::create(host.join(format!("f{n}")))?;
    }
    let result = list(&reader, &p)?;
    assert_eq!(result["entries"].as_array().ok_or("entries")?.len(), 4096);
    assert_eq!(result["truncated"], true);
    db.shutdown()?;
    Ok(())
}

#[cfg(windows)]
#[test]
fn junctions_devices_and_unc_are_never_followed() -> TestResult {
    use std::os::windows::process::CommandExt;
    let (dir, root, db) = fixture()?;
    let outside = dir.0.join("outside");
    fs::create_dir(&outside)?;
    fs::write(outside.join("file"), "safe")?;
    let link = root.join("junction");
    let status=std::process::Command::new("powershell.exe")
        .args(["-NoProfile","-NonInteractive","-Command","New-Item -ItemType Junction -Path $env:LINK_DIR -Target $env:TARGET_DIR -ErrorAction Stop | Out-Null"])
        .creation_flags(0x0800_0000)
        .env("LINK_DIR",&link).env("TARGET_DIR",&outside).status()?;
    assert!(status.success());
    for (method, tag) in [
        ("projects.readFile", "ProjectReadFileError"),
        ("projects.writeFile", "ProjectWriteFileError"),
    ] {
        for path in ["junction/file", "junction/nested/new"] {
            let p = json!({"cwd":root,"relativePath":path,"contents":"unsafe","allowMissing":true});
            file_failure(
                super::dispatch_session(method, &p, "", &db, &local()),
                tag,
                "resolved_path_outside_root",
                "realpath-target",
            )?;
        }
    }
    assert_eq!(fs::read_to_string(outside.join("file"))?, "safe");
    assert!(!outside.join("nested").exists());
    assert!(super::open_local_asset(&db, &root.to_string_lossy(), "junction/file").is_err());
    let result = super::dispatch_session(
        "projects.listEntries",
        &json!({"cwd":root,"directoryPath":""}),
        "",
        &db,
        &local(),
    )?;
    assert_eq!(result["entries"], json!([]));
    fs::remove_dir(link)?;
    for path in [
        r"\\server\share\file",
        r"\\?\C:\file",
        r"\\.\NUL",
        r"F:relative",
        "con.txt",
        "conout$.txt",
        "COM\u{b9}.txt",
        "LPT0",
        "a:stream",
        "NUL. ",
    ] {
        assert!(super::validate_path(path).is_err(), "{path}");
    }
    db.shutdown()?;
    Ok(())
}

#[test]
fn protected_subtrees_are_absent_from_local_file_directory_search_and_asset_access() -> TestResult {
    let (_dir, root, db) = fixture()?;
    // A sandbox under an ignored build tree must not inherit the outer repository's rules.
    assert!(super::git::init(&root));
    let call = |method: &str, p: Value| super::dispatch_session(method, &p, "", &db, &local());
    fs::write(root.join("visible.txt"), "needle")?;
    for folder in [".coop-code", ".ssh", ".SSH", "credentials"] {
        fs::create_dir_all(root.join(folder))?;
        let path = format!("{folder}/hidden.txt");
        fs::write(root.join(&path), "needle")?;
        file_failure(
            call("projects.readFile", json!({"cwd":root, "relativePath":path})),
            "ProjectReadFileError", "resolved_path_outside_root", "realpath-target",
        )?;
        assert!(call("projects.listEntries", json!({"cwd":root, "directoryPath":folder})).is_err());
        assert!(super::open_local_asset(&db, &root.to_string_lossy(), &path).is_err());
    }
    let list = call("projects.listEntries", json!({"cwd":root,"directoryPath":""}))?;
    assert_eq!(list["entries"].as_array().ok_or("entries")?.len(), 1);
    assert_eq!(list["entries"][0]["path"], "visible.txt");
    let hits = call("projects.searchContents", json!({
        "cwd":root, "query":"needle", "limit":20,
        "caseSensitive":true, "wholeWord":false, "useRegex":false
    }))?;
    assert_eq!(hits["matches"].as_array().ok_or("matches")?.len(), 1);
    assert_eq!(hits["matches"][0]["path"], "visible.txt");
    db.shutdown()?;
    Ok(())
}

#[test]
fn verified_handle_detects_changes_before_returning_data() -> TestResult {
    let (_dir, root, db) = fixture()?;
    let path = root.join("file");
    fs::write(&path, "first")?;
    let mut roots = super::Roots::load(&db)?;
    roots.trusted = true;
    let opened = super::Regular::open(&roots, &path, false).map_err(super::Fault::gateway)?;
    fs::write(&path, "different length")?;
    assert!(opened.verify().is_err());
    drop(opened);
    db.shutdown()?;
    Ok(())
}
