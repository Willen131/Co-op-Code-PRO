use super::*;

#[test]
fn step_usage_counts_reasoning_and_both_cache_directions() {
    let tokens = serde_json::json!({"input":10,"output":2,"reasoning":3,"cache":{"read":4,"write":5}});
    assert_eq!(step_tokens(&tokens), Some(24));
    assert_eq!(step_tokens(&serde_json::json!({"input":u64::MAX,"output":0,"reasoning":1})), None);
}
#[tokio::test]
async fn previous_execution_can_end_before_current_message_exists() -> Result {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| "bind")?;
    let addr = listener.local_addr().map_err(|_| "address")?;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        assert!(stream.read(&mut [0; 1024]).await? > 0);
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
            .await
    });
    let message = current_message(
        Client::builder()
            .no_proxy()
            .build()
            .map_err(|_| "client")?
            .get(format!("http://{addr}/message/current")),
    )
    .await?;
    server
        .await
        .map_err(|_| "server")?
        .map_err(|_| "response")?;
    assert!(message.is_none());
    Ok(())
}
#[test]
fn only_owned_loopback_origins_are_accepted() {
    assert_eq!(
        local_origin("http://127.0.0.1:9812/").as_deref(),
        Ok("http://127.0.0.1:9812")
    );
    for url in [
        "http://localhost:9812",
        "http://127.0.0.1:0",
        "http://127.0.0.1:9812@host",
        "http://127.0.0.1:9812/path",
    ] {
        assert!(local_origin(url).is_err());
    }
}
#[test]
fn native_completion_requires_matching_session_or_execution() -> Result {
    let mut message = json!({"info":{"role":"assistant","sessionID":"s","id":"m","time":{"completed":1}},"parts":[{"type":"text","text":"ok"}]});
    assert_eq!(v1_message(&message, "s")?.1, "ok");
    message["info"]["summary"] = json!(true);
    let list = json!([message]);
    assert!(new_summaries(&list, &list, "s").is_empty());
    let mut next = message.clone();
    next["info"]["id"] = json!("next");
    let summaries = new_summaries(&json!([]), &json!([message, next, next]), "s");
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0]["text"], "ok");
    assert_eq!(summaries[1]["id"], "next");
    let mut summary = json!({"type":"compaction","id":"m","status":"running","summary":""});
    assert!(!confirmed_summary(&summary, "m")?);
    summary["status"] = json!("completed");
    assert!(confirmed_summary(&summary, "m").is_err());
    summary["summary"] = json!("ok");
    assert!(confirmed_summary(&summary, "other").is_err());
    assert!(confirmed_summary(&summary, "m")?);
    assert!(v1_message(&message, "other").is_err());
    message["info"]["error"] = json!({});
    assert!(v1_message(&message, "s").is_err());
    let mut reply = Reply::default();
    assert!(!reply.observe("session.execution.succeeded", &json!({}))?);
    reply.observe("session.execution.started", &json!({"executionID":"a"}))?;
    let text = json!({"assistantMessageID":"m","ordinal":1,"text":"ok"});
    reply.observe("session.text.delta", &json!({"assistantMessageID":"m","ordinal":1,"delta":"o"}))?;
    assert_eq!(reply.text, "o");
    reply.observe("session.text.ended", &text)?;
    reply.observe("session.text.ended", &text)?;
    assert_eq!(reply.text, "ok");
    assert!(
        reply
            .observe("session.execution.succeeded", &json!({"executionID":"b"}))
            .is_err()
    );
    assert!(reply.observe("session.execution.succeeded", &json!({"executionID":"a"}))?);
    Ok(())
}
