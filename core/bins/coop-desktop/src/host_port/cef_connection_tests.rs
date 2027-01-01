use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

async fn exchange(
    peer: &mut BufReader<DuplexStream>,
    method: &str,
    params: Value,
    mut reply: Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut frame = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), peer.read_until(0, &mut frame)).await??;
    assert_eq!(frame.pop(), Some(0));
    let command: Value = serde_json::from_slice(&frame)?;
    assert_eq!(command["sessionId"], "tab-a");
    assert_eq!(command["method"], method);
    assert_eq!(command["params"], params);
    reply["id"] = command["id"].clone();
    reply["sessionId"] = command["sessionId"].clone();
    peer.write_all(format!("{reply}\0").as_bytes()).await?;
    Ok(())
}

#[tokio::test]
async fn failed_hide_then_same_tab_restore_resends_visibility()
-> Result<(), Box<dyn std::error::Error>> {
    hide_and_restore(false).await
}

#[tokio::test]
async fn failed_hide_retries_without_layout_and_stops_after_success()
-> Result<(), Box<dyn std::error::Error>> {
    hide_and_restore(true).await
}

async fn hide_and_restore(wait_for_retry: bool) -> Result<(), Box<dyn std::error::Error>> {
    let (host, peer) = duplex(4096);
    let (reader, writer) = tokio::io::split(host);
    let (control, _io) = CefControl::attach(writer, reader, None);
    let conn = Connection::new(1, Handle::current(), control);
    let mut peer = BufReader::new(peer);
    let config = json!({"pixelWidth":800,"pixelHeight":600});
    let show = LayoutCommand::Show {
        session: "tab-a".into(),
        config: config.clone(),
        closed: Default::default(),
    };
    let ok = json!({"result":{}});
    let hide = json!({"visible":false});
    let resume = json!({"visible":true});
    let visibility = "Coop.setVisibility";
    let configure = "Coop.setSurfaceConfig";
    conn.layout.send_replace(Some(show.clone()));
    exchange(&mut peer, configure, config.clone(), ok.clone()).await?;
    exchange(&mut peer, visibility, resume.clone(), ok.clone()).await?;

    conn.layout.send_replace(Some(LayoutCommand::Hide));
    let failure = json!({"error":{"code":-32000,"message":"hide failed"}});
    exchange(&mut peer, visibility, hide.clone(), failure).await?;
    if !wait_for_retry {
        conn.layout.send_replace(Some(show.clone()));
    }
    exchange(&mut peer, visibility, hide, ok.clone()).await?;
    if wait_for_retry {
        // A second automatic retry would arrive before the restore configuration.
        assert!(
            tokio::time::timeout(Duration::from_millis(150), peer.fill_buf())
                .await
                .is_err()
        );
        conn.layout.send_replace(Some(show));
    }
    exchange(&mut peer, configure, config, ok.clone()).await?;
    exchange(&mut peer, visibility, resume, ok).await
}

#[tokio::test]
async fn busy_hide_is_sent_when_the_pipe_drains() -> Result<(), Box<dyn std::error::Error>> {
    use std::task::{Context, Waker};

    let (host, peer) = duplex(4096);
    let (reader, writer) = tokio::io::split(host);
    let (control, _io) = CefControl::attach(writer, reader, None);
    let mut peer = BufReader::new(peer);
    let (_tx, rx) = watch::channel(None);
    let closed = Default::default();
    let mut pause = std::pin::pin!(pause_surface(&control, "tab-a", &closed, &rx));
    {
        // On the current-thread runtime the writer cannot drain until we yield.
        let mut cx = Context::from_waker(Waker::noop());
        let mut pending = Vec::new();
        for _ in 0..8 {
            let mut call = Box::pin(control.call(None, "Page.enable", json!({}), DEADLINE));
            assert!(call.as_mut().poll(&mut cx).is_pending());
            pending.push(call);
        }
        let probe = control.call(None, "Page.enable", json!({}), DEADLINE);
        assert!(matches!(
            std::pin::pin!(probe).poll(&mut cx),
            std::task::Poll::Ready(Err(TransportError::Busy))
        ));
        assert!(pause.as_mut().poll(&mut cx).is_pending());
        // The writer skips cancelled requests as it frees the eight slots.
    }
    let (paused, result) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(2), pause),
        exchange(
            &mut peer,
            "Coop.setVisibility",
            json!({"visible":false}),
            json!({"result":{}})
        )
    );
    result?;
    assert!(paused?);
    Ok(())
}

#[tokio::test]
async fn repeated_pause_errors_exhaust_the_retry_budget() -> Result<(), Box<dyn std::error::Error>>
{
    let (host, peer) = duplex(4096);
    let (reader, writer) = tokio::io::split(host);
    let (control, _io) = CefControl::attach(writer, reader, None);
    let mut peer = BufReader::new(peer);
    let (_tx, rx) = watch::channel(None);
    let closed = Default::default();
    let (paused, result) = tokio::join!(
        tokio::time::timeout(
            Duration::from_secs(2),
            pause_surface(&control, "tab-a", &closed, &rx)
        ),
        async {
            for _ in 0..4 {
                exchange(
                    &mut peer,
                    "Coop.setVisibility",
                    json!({"visible":false}),
                    json!({"error":{"code":-32000,"message":"hide failed"}}),
                )
                .await?;
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        }
    );
    result?;
    assert!(!paused?);
    Ok(())
}
