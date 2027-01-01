use super::{BlockingTestDispatcher, TEST_TIMEOUT, TestResult, spawn_test_server};
use crate::auth::{SessionGuard, WebSocketTicketUse, unix_now_secs};
use coop_contracts::MOBILE_ACCESS_SUBJECT;
use futures_util::{SinkExt, StreamExt};
use tokio::time::timeout;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest},
};

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn check_rpc(socket: &mut Socket) -> TestResult {
    socket
        .send(Message::Text(r#"{"_tag":"Ping"}"#.into()))
        .await?;
    let message = timeout(TEST_TIMEOUT, socket.next())
        .await?
        .ok_or("missing RPC pong")??;
    assert_eq!(message.to_text()?, coop_contracts::SOCKET_HEARTBEAT_FRAME);
    Ok(())
}

async fn check_voice(socket: &mut Socket) -> TestResult {
    socket
        .send(Message::Ping(b"voice".as_slice().into()))
        .await?;
    let message = timeout(TEST_TIMEOUT, socket.next())
        .await?
        .ok_or("missing voice pong")??;
    assert_eq!(message, Message::Pong(b"voice".as_slice().into()));
    Ok(())
}

async fn check_closed(socket: &mut Socket) -> TestResult {
    assert!(matches!(
        timeout(TEST_TIMEOUT, socket.next()).await?,
        Some(Ok(Message::Close(_)))
    ));
    Ok(())
}

#[tokio::test]
async fn mobile_disable_closes_rpc_and_voice_and_blocks_existing_credentials() -> TestResult {
    let (dispatcher, mut entered) = BlockingTestDispatcher::new();
    let (_dir, addr, state, desktop, _) = spawn_test_server("mobile", dispatcher.clone()).await?;
    *state.mobile_enabled.write() = true;
    let auth = &state.auth;
    let now = unix_now_secs();
    let (token, _) = auth.issue_session(
        MOBILE_ACCESS_SUBJECT,
        vec!["orchestration:read".into(), "orchestration:operate".into()],
        "browser-session-cookie",
        None,
        false,
        now,
    )?;
    let phone = auth.verify_session_token(&token, now)?;
    let (rpc_ticket, _) = auth.issue_ws_ticket(&phone, WebSocketTicketUse::Rpc, now)?;
    let (voice_ticket, _) = auth.issue_ws_ticket(&phone, WebSocketTicketUse::Media, now)?;
    let rpc = format!("ws://{addr}/ws?orchestrationProtocol=2");
    let voice = format!("ws://{addr}/ws/voice");
    let rpc_ticket_url = format!("{rpc}&wsTicket={rpc_ticket}");
    let voice_ticket_url = format!("{voice}?wsTicket={voice_ticket}");
    let cookie = |url: &str, value: &str| -> TestResult<_> {
        let mut request = url.into_client_request()?;
        request
            .headers_mut()
            .insert("cookie", format!("{}={value}", auth.cookie_name()).parse()?);
        Ok(request)
    };
    let (mut desktop_rpc, _) = connect_async(cookie(&rpc, &desktop)?).await?;
    let (mut desktop_voice, _) = connect_async(cookie(&voice, &desktop)?).await?;
    let (mut phone_rpc, _) = connect_async(rpc_ticket_url.as_str()).await?;
    let (mut phone_voice, _) = connect_async(cookie(&voice, &token)?).await?;
    check_voice(&mut phone_voice).await?;
    phone_rpc.send(Message::Text(
        r#"{"_tag":"Request","id":"active","tag":"orchestration.searchThreads","payload":{"slow":true}}"#.into()
    )).await?;
    assert_eq!(
        timeout(TEST_TIMEOUT, entered.recv()).await?.as_deref(),
        Some("orchestration.searchThreads")
    );

    // No yield between transitions. A handshake or an idle connection cannot
    // infer this revocation by reading only the current switch value.
    let during_upgrade = auth.subscribe_invalidation();
    *state.mobile_enabled.write() = false;
    auth.notify_mobile_disabled();
    *state.mobile_enabled.write() = true;
    assert!(SessionGuard::authorize(phone, Some(&state), during_upgrade).is_none());
    check_closed(&mut phone_rpc).await?;
    check_closed(&mut phone_voice).await?;
    dispatcher.wait_dropped_at_least(1).await?;

    let (mut phone_rpc, _) = connect_async(cookie(&rpc, &token)?).await?;
    let (mut phone_voice, _) = connect_async(voice_ticket_url.as_str()).await?;
    *state.mobile_enabled.write() = false;
    auth.notify_mobile_disabled();
    check_closed(&mut phone_rpc).await?;
    check_closed(&mut phone_voice).await?;
    check_rpc(&mut desktop_rpc).await?;
    check_voice(&mut desktop_voice).await?;
    for request in [
        rpc_ticket_url.as_str().into_client_request()?,
        voice_ticket_url.as_str().into_client_request()?,
        cookie(&rpc, &token)?,
        cookie(&voice, &token)?,
    ] {
        assert!(matches!(
            connect_async(request).await,
            Err(Error::Http(response)) if response.status() == 403
        ));
    }

    *state.mobile_enabled.write() = true;
    let (mut restored_rpc, _) = connect_async(rpc_ticket_url).await?;
    let (mut restored_voice, _) = connect_async(voice_ticket_url).await?;
    check_rpc(&mut restored_rpc).await?;
    check_voice(&mut restored_voice).await?;
    Ok(())
}
