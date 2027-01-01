use super::*;
use crate::{
    GatewayRouter, Mutex, PtySessionPool, RuntimeResources, ServeOptions, ServerCliMode,
    ServerSecretStore, SqliteKernel, build_gateway_state, db_path_for, secrets_dir_for,
};
use std::{path::PathBuf, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

type Test = Result<(), Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn incomplete_mcp_upload_releases_gateway_and_database() -> Test {
    let home = Home(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!("shutdown-{}", coop_server_gateway::random_hex(12))),
    );
    let db = db_path_for(&home.0);
    crate::ensure_parent_dir(&db)?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = listener.local_addr()?;
    let opts = ServeOptions {
        home_dir: home.0.clone(),
        host: address.ip().to_string(),
        port: address.port(),
        allow_port_fallback: false,
        static_assets_dir: None,
        share: false,
        no_seed: true,
        mode: ServerCliMode::Server,
        bootstrap_fd: None,
    };
    let resources = RuntimeResources {
        sqlite: Arc::new(SqliteKernel::open(&db)?),
        pty_pool: PtySessionPool::default(),
        guarded_children: Mutex::default(),
    };
    let (_, state, shell) = build_gateway_state(
        &opts,
        None,
        address.port(),
        resources.sqlite.clone(),
        Arc::new(ServerSecretStore::new(secrets_dir_for(&home.0))?),
        resources.pty_pool.clone(),
    )?;
    let session = state
        .mcp_router
        .as_ref()
        .ok_or("missing MCP router")?
        .sessions()
        .issue(coop_mcp::McpSessionRequest::new("thread", "codex"));
    let (stop, stopped) = watch::channel(false);
    let (quit, quitting) = oneshot::channel();
    let server = start(
        connections::Observed(listener, watch::channel(0).0, watch::channel(0).0),
        GatewayRouter::build(state),
        stop,
        async move {
            let _ = quitting.await;
        },
    )
    .await;
    let mut client = TcpStream::connect(address).await?;
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {}\r\n\
         Content-Length: 100\r\nExpect: 100-continue\r\n\r\n",
        session.raw_token
    );
    client.write_all(request.as_bytes()).await?;
    // Hyper emits Continue only once the authenticated handler polls the body.
    let mut interim = [0; 25];
    timeout(Duration::from_secs(5), client.read_exact(&mut interim)).await??;
    assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
    client.write_all(b"{").await?;
    quit.send(()).map_err(|_| "listener already stopped")?;
    timeout(SERVER_GRACE + Duration::from_secs(1), wait(server, stopped)).await??;
    let mut status = [0; 12];
    timeout(Duration::from_secs(1), client.read_exact(&mut status)).await??;
    assert_eq!(&status, b"HTTP/1.1 503");
    drop(client);
    let _rebound = TcpListener::bind(address).await?;
    shell.shutdown_provider().await;
    drop(shell);
    resources.drain();
    drop(resources);
    SqliteKernel::open(&db)?.shutdown()?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn drain_deadline_aborts_and_joins_a_stuck_listener_even_after_early_signal() -> Test {
    let (stop, _) = watch::channel(false);
    let (held, mut dropped) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let _held = held;
        std::future::pending().await
    });
    stop.send_replace(true);
    let before = tokio::time::Instant::now();
    timeout(SERVER_GRACE * 2, wait(server, stop.subscribe())).await??;
    assert!(before.elapsed() >= SERVER_GRACE);
    assert_eq!(
        dropped.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    );
    Ok(())
}
