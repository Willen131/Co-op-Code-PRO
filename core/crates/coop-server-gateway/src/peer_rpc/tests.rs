use super::*;
use axum::{
    Json, Router,
    routing::{get, post},
};
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn peer_identity_checked_before_oauth_and_credential_not_in_link_rows()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("peer-test-{}", crate::random_hex(12)));
    std::fs::create_dir_all(&root)?;
    let db = Arc::new(coop_sqlite::SqliteKernel::open(&root.join("test.sqlite"))?);
    let shell = ShellStore::new(db.clone(), root.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let registrations = Arc::new(AtomicUsize::new(0));
    let observed = registrations.clone();
    let router=Router::new()
        .route("/.well-known/coop/environment",get(||async{Json(json!({"environmentId":"other","label":"Sandbox","capabilities":{"mcpModeLimitHeader":true,"linkFence":true}}))}))
        .route("/oauth/mcp/register",post(move||{observed.fetch_add(1,Ordering::Relaxed);async{Json(json!({"client_id":"registered"}))}}))
        .route("/oauth/mcp/decision",post(|Json(request):Json<Value>|async move{
            let state=request["authorization"]["state"].as_str().unwrap_or_default();
            Json(json!({"redirectTo":format!("http://127.0.0.1/coop-peer-link?code=test-code&state={state}")}))
        }))
        .route("/oauth/mcp/token",post(||async{Json(json!({"access_token":"synthetic-test-link","expires_in":600}))}));
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let mut answer = json!({"urls":[url],"environmentId":"unrelated","access":"read-only","pairingCode":"synthetic-code"});
    assert!(oauth::connect(&shell, "local", &answer).await.is_err());
    assert_eq!(registrations.load(Ordering::Relaxed), 0);
    answer["environmentId"] = json!("other");
    oauth::connect(&shell, "local", &answer).await?;
    let links = list(&shell).await?;
    assert_eq!(links[0]["status"], "reachable");
    assert_eq!(links[0]["environmentId"], "other");
    assert!(!json!(links).to_string().contains("synthetic"));
    assert_eq!(registrations.load(Ordering::Relaxed), 1);
    task.abort();
    let _ = task.await;
    drop(shell);
    db.shutdown()?;
    drop(db);
    std::fs::remove_dir_all(root)?;
    Ok(())
}
