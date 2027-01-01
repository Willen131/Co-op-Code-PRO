use super::*;
use axum::{
    Router,
    http::{StatusCode, Uri},
    response::{IntoResponse, Redirect, Response},
    routing::get,
};

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;
const RAW: &str = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-old\n+new\ndiff --git a/b b/b\n--- a/b\n+++ b/b\n@@ -1 +1 @@\n-X\n+Y\n";

async fn fixture(uri: Uri) -> Response {
    let path = uri.path();
    match path {
        "/api/v4/projects/group%2Fsub%2Frepo/merge_requests/8/changes"
            if uri.query() == Some("access_raw_diffs=true") =>
                axum::Json(json!({"overflow":true,"changes":[{"old_path":"a","new_path":"a","diff":"+legacy"}]})).into_response(),
        "/org/project/_apis/git/repositories/repo/pullRequests/7/commits" =>
            axum::Json(json!({"value":[{"commitId":"b".repeat(40)}]})).into_response(),
        _ if path==format!("/org/project/_apis/git/repositories/repo/commits/{}","b".repeat(40)) =>
            axum::Json(json!({"commitId":"b".repeat(40),"parents":["a".repeat(40)]})).into_response(),
        _ if path==format!("/org/project/_apis/git/repositories/repo/commits/{}/changes","b".repeat(40)) =>
            axum::Json(json!({"changes":[{"changeType":"edit","item":{"path":"/a"}}]})).into_response(),
        "/api/v4/projects/group%2Fsub%2Frepo/merge_requests/7/diffs" => {
            if uri.query()==Some("per_page=30&page=2"){
                return axum::Json(json!(vec![json!({"old_path":"x","new_path":"x","new_file":true,"b_mode":"100755","diff":"@@ -0,0 +1 @@\n+x\n"});30])).into_response()
            }
            if uri.query()!=Some("per_page=30&page=1"){return StatusCode::BAD_REQUEST.into_response()}
            axum::Json(json!([{"old_path":"old","new_path":"new","renamed_file":true,"diff":"@@ -1 +1 @@\n-old\n+new"},
                {"old_path":"b","new_path":"b","collapsed":true,"diff":""}])).into_response()
        }
        "/api/v4/projects/group%2Fsub%2Frepo/merge_requests/7/raw_diffs" |
        "/api/v1/repos/group/repo/pulls/7.diff" |
        "/2.0/repositories/group/repo/diff/fixture" => RAW.into_response(),
        "/2.0/repositories/group/repo/pullrequests/7/diff" => Redirect::temporary("/2.0/repositories/group/repo/diff/fixture").into_response(),
        "/2.0/repositories/group/repo/pullrequests/8/diff" => Redirect::temporary("/api/v1/repos/group/repo/pulls/7.diff").into_response(),
        "/2.0/repositories/group/repo/pullrequests/9/diff" => Redirect::temporary("http://127.0.0.1:1/other").into_response(),
        "/api/v1/repos/group/repo/pulls/7/commits" => axum::Json(json!([{"sha":"a".repeat(40)}])).into_response(),
        _ if path==format!("/api/v1/repos/group/repo/git/commits/{}.diff","a".repeat(40)) => RAW.into_response(),
        "/org/project/_apis/git/repositories/repo/pullRequests/7/iterations" => axum::Json(json!({"value":[
            {"id":2,"commonRefCommit":{"commitId":"a".repeat(40)},"sourceRefCommit":{"commitId":"b".repeat(40)}},
            {"id":1,"commonRefCommit":{"commitId":"c".repeat(40)},"sourceRefCommit":{"commitId":"d".repeat(40)}}]})).into_response(),
        "/org/project/_apis/git/repositories/repo/pullRequests/7/iterations/2/changes" => axum::Json(json!({"nextSkip":2,"changeEntries":[
            {"changeType":"edit","item":{"path":"/a"}},{"changeType":"add","item":{"path":"/b"}}]})).into_response(),
        "/org/project/_apis/git/repositories/repo/pullRequests/7/iterations/1/changes"
            if uri.query().is_some_and(|q|q.contains("$skip=2&")) => axum::Json(json!({"changeEntries":[
            {"changeType":"delete","sourceServerItem":"/gone"},{"changeType":"add","item":{"path":"/binary"}},
            {"changeType":"rename","originalPath":"/before","item":{"path":"/after"}}]})).into_response(),
        "/org/project/_apis/git/repositories/repo/items" => {
            let query = uri.query().unwrap_or_default();
            let text=|value:&str|axum::Json(json!({"content":value})).into_response();
            if !query.contains("includeContentMetadata=true") {return StatusCode::BAD_REQUEST.into_response()}
            if query.contains("path=%2Fa&") && query.contains(&"a".repeat(40)) { text("old\n") }
            else if query.contains("path=%2Fa&") && query.contains(&"b".repeat(40)) { text("new\n") }
            else if query.contains("path=%2Fb&") && query.contains(&"b".repeat(40)) { text("added") }
            else if query.contains("path=%2Fgone&") && query.contains(&"c".repeat(40)) { text("gone\n") }
            else if query.contains("path=%2Fbinary&") && query.contains(&"d".repeat(40)) {
                axum::Json(json!({"contentMetadata":{"isBinary":true}})).into_response()
            }
            else {StatusCode::BAD_REQUEST.into_response()}
        }
        _ => StatusCode::NOT_FOUND.into_response()
    }
}

#[tokio::test]
async fn provider_diffs_use_bound_routes_and_file_sections() -> TestResult {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let task =
        tokio::spawn(
            async move { axum::serve(listener, Router::new().fallback(get(fixture))).await },
        );
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;
    let read = async |host: &str, repository: &str, mut p: Value| -> Output {
        p["repository"] = json!(repository);
        p["host"] = json!(host);
        if p.get("number").is_none() {
            p["number"] = json!(7);
        }
        let mut target = Diff::bind(&format!("https://{host}/{repository}"), &p)?;
        target.base =
            Url::parse(&format!("http://{addr}{}", target.base.path())).map_err(|_| invalid())?;
        target.read(&client).await
    };
    for host in ["bitbucket.org", "gitea.com", "codeberg.org", "forgejo.org"] {
        let full = read(host, "group/repo", json!({})).await?;
        assert_eq!(
            full,
            json!({"patch":RAW,"truncated":false,"nextCursor":null})
        );
        let file = read(host, "group/repo", json!({"path":"b","cursor":"ignored"})).await?;
        assert_eq!(
            file["patch"],
            &RAW[RAW.find("diff --git a/b").ok_or("section")?..]
        );
    }
    for n in [8, 9] {
        assert!(
            read("bitbucket.org", "group/repo", json!({"number":n}))
                .await
                .is_err()
        );
    }
    let gitlab = read("gitlab.com", "group/sub/repo", json!({})).await?;
    assert!(
        gitlab["patch"]
            .as_str()
            .ok_or("patch")?
            .contains("rename from old\nrename to new\n")
    );
    assert_eq!(gitlab["truncated"], true);
    assert_eq!(gitlab["withheldFilesReadable"], true);
    let more = read("gitlab.com", "group/sub/repo", json!({"cursor":"2"})).await?;
    assert_eq!(more["nextCursor"], "3");
    assert!(
        more["patch"]
            .as_str()
            .ok_or("patch")?
            .contains("new file mode 100755")
    );
    let file = read("gitlab.com", "group/sub/repo", json!({"path":"a"})).await?;
    assert!(file["patch"].as_str().ok_or("patch")?.ends_with("+new\n"));
    assert_eq!(
        read(
            "codeberg.org",
            "group/repo",
            json!({"commit":"a".repeat(40)})
        )
        .await?["patch"],
        RAW
    );
    assert!(matches!(
        read(
            "codeberg.org",
            "group/repo",
            json!({"commit":"b".repeat(40)})
        )
        .await,
        Err(GatewayError::BadRequest { .. })
    ));
    let azure = read("dev.azure.com", "org/project/_git/repo", json!({})).await?;
    let patch = azure["patch"].as_str().ok_or("patch")?;
    assert!(patch.contains("@@ -1 +1 @@\n-old\n+new\n"));
    assert!(
        patch.contains(
            "--- /dev/null\n+++ b/b\n@@ -0,0 +1 @@\n+added\n\\ No newline at end of file\n"
        )
    );
    assert_eq!(azure["nextCursor"], "2:2");
    let pinned = read(
        "dev.azure.com",
        "org/project/_git/repo",
        json!({"cursor":"1:2"}),
    )
    .await?;
    assert_eq!(pinned["truncated"], true);
    let patch = pinned["patch"].as_str().ok_or("patch")?;
    assert!(patch.contains("+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n"));
    assert!(patch.contains("Binary files a/binary and b/binary differ"));
    assert!(patch.contains("similarity index 100%\nrename from before\nrename to after"));
    assert!(
        read(
            "dev.azure.com",
            "org/project/_git/repo",
            json!({"cursor":"9:0"})
        )
        .await
        .is_err()
    );
    let old = read("gitlab.com", "group/sub/repo", json!({"number":8})).await?;
    assert_eq!(old["truncated"], true);
    assert!(old["nextCursor"].is_null());
    assert!(
        old["patch"]
            .as_str()
            .ok_or("legacy patch")?
            .contains("+legacy")
    );
    assert!(
        read(
            "gitlab.com",
            "group/sub/repo",
            json!({"number":8,"cursor":"2"})
        )
        .await
        .is_err()
    );
    let one = read(
        "dev.azure.com",
        "org/project/_git/repo",
        json!({"commit":"b".repeat(40)}),
    )
    .await?;
    assert!(
        one["patch"]
            .as_str()
            .ok_or("commit patch")?
            .contains("-old\n+new")
    );
    assert!(one["nextCursor"].is_null());
    assert!(
        read(
            "dev.azure.com",
            "org/project/_git/repo",
            json!({"commit":"e".repeat(40)})
        )
        .await
        .is_err()
    );
    task.abort();
    Ok(())
}

#[test]
fn repository_and_host_are_never_taken_from_client_urls() {
    let body = json!({"repository":"group/repo","number":1});
    for origin in [
        "https://gitlab.attacker.invalid/group/repo",
        "https://gitea.com:8443/group/repo",
        "https://gitlab.com:8443/group/repo",
        "https://example.invalid/group/repo",
        "https://127.0.0.1/group/repo",
        "https://bitbucket.org/other/repo",
    ] {
        assert!(Diff::bind(origin, &body).is_err(), "{origin}");
    }
    let azure = "git@ssh.dev.azure.com:v3/org/project/repo";
    assert!(
        Diff::bind(
            azure,
            &json!({"host":"dev.azure.com","repository":"other/project/_git/repo","number":1})
        )
        .is_err()
    );
    assert!(
        Diff::bind(
            azure,
            &json!({"host":"dev.azure.com","repository":"org/project/_git/repo","number":1})
        )
        .is_ok()
    );
}
