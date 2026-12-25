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
    let base = std::env::temp_dir().join(format!("coop-files-{:x}", rand::random::<u128>()));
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
