//! Verify delivery through the desktop command path and the loopback MCP listener.
use coop_server_gateway::random_hex;
use serde_json::{Value, json};

#[path = "external_mcp/direct_http.rs"]
mod direct_http;
use direct_http::*;

#[tokio::test]
async fn direct_tools_report_unread_desktop_messages_until_progress_reads_them() -> TestResult {
    let home = TempDir::new("direct-messages")?;
    let workspace = home.0.join("project");
    std::fs::create_dir(&workspace)?;
    let token = random_hex(32);
    let server = spawn_direct_mcp(&home.0, vec![workspace.clone()], &token, "full-access").await?;
    let client = no_redirect_client()?;
    let call = |name, args: Value| mcp_ok(&client, server.addr, &token, &[], 1, name, args);
    let session = "coop_direct_session";
    let start = call(
        session,
        json!({
            "action":"start","workspacePath":workspace,"title":"Messages",
            "prompt":"Initial prompt","runtimeMode":"full-access"
        }),
    )
    .await?;
    let id = start["threadId"].as_str().ok_or("missing thread")?;
    let dispatch = |text: &str| {
        server.shell.dispatch_command(&json!({
            "type":"message.dispatch","threadId":id,"commandId":random_hex(16),
            "messageId":random_hex(16),"text":text,"attachments":[],
            "dispatchMode":{"type":"queue_after_active"}
        }))
    };
    let edit = |text: &str| {
        call(
            "coop_direct_edit",
            json!({
                "threadId":id,"operations":[{"op":"write","path":"note.txt","content":text}]
            }),
        )
    };
    assert_eq!(edit("first").await?["pendingUserMessages"], 0);
    dispatch("Please check")?;
    dispatch("Please update")?;
    assert_eq!(edit("second").await?["pendingUserMessages"], 2);
    assert_eq!(
        std::fs::read_to_string(workspace.join("note.txt"))?,
        "second"
    );
    let exec = call(
        "coop_direct_exec",
        json!({
            "threadId":id,"mode":"run","command":"git","args":["--version"]
        }),
    )
    .await?;
    assert_eq!(exec["pendingUserMessages"], 2);
    assert!(
        exec["stdout"]
            .as_str()
            .is_some_and(|s| s.contains("git version"))
    );
    let args = json!({"action":"progress","threadId":id,"message":"Received"});
    let (status, body) = mcp_raw(
        &client,
        server.addr,
        &token,
        &[],
        2,
        session,
        json!({"action":"progress","threadId":id,"afterSequence":-1}),
    )
    .await?;
    assert_rejected(status, &body, "invalid cursor");
    let (status, body) = mcp_raw(
        &client,
        server.addr,
        &token,
        &[("Coop-Mode-Limit", "auto/plan")],
        3,
        session,
        args.clone(),
    )
    .await?;
    assert_forbidden(status, &body, "plan mode cannot consume messages");
    let read = call(session, args).await?;
    assert_eq!(read["userMessages"][0]["text"], "Please check");
    assert_eq!(read["userMessages"][1]["text"], "Please update");
    assert_eq!(edit("third").await?["pendingUserMessages"], 0);
    call(
        session,
        json!({"action":"complete","threadId":id,"summary":"Done"}),
    )
    .await?;
    Ok(())
}
