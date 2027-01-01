//! Bound the HTTP drain before shutting down the services used by handlers.
use std::{io, time::Duration};

use axum::{
    Router,
    extract::{Request, State},
    http::StatusCode,
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
};
use tokio::{sync::watch, task::JoinHandle, time::timeout};

use crate::connections;

const REQUEST_GRACE: Duration = Duration::from_secs(1);
const SERVER_GRACE: Duration = Duration::from_secs(2);

pub(super) async fn start(
    listener: connections::Observed,
    router: Router,
    stop: watch::Sender<bool>,
    quit: impl Future<Output = ()> + Send + 'static,
) -> JoinHandle<io::Result<()>> {
    let router = router
        .layer(from_fn_with_state(stop.subscribe(), drain_request))
        .layer(axum::middleware::from_fn(connections::observe));
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let _ = ready_tx.send(());
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<connections::Peer>(),
        )
        .with_graceful_shutdown(async move {
            quit.await;
            stop.send_replace(true);
        })
        .await
    });
    let _ = ready_rx.await;
    tokio::task::yield_now().await;
    server
}

async fn stopping(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopping| *stopping).await;
}

// Axum spawns connection tasks independently of the listener. Aborting the
// listener alone would leave handlers waiting on incomplete request bodies.
async fn drain_request(
    State(stop): State<watch::Receiver<bool>>,
    request: Request,
    next: Next,
) -> Response {
    if *stop.borrow() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let response = next.run(request);
    tokio::pin!(response);
    tokio::select! {
        result = &mut response => result,
        () = stopping(stop) => {
            timeout(REQUEST_GRACE, response).await
                .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
        }
    }
}

pub(super) async fn wait(
    mut server: JoinHandle<io::Result<()>>,
    stop: watch::Receiver<bool>,
) -> io::Result<()> {
    let result = tokio::select! {
        result = &mut server => result,
        () = stopping(stop) => {
            match timeout(SERVER_GRACE, &mut server).await {
                Ok(result) => result,
                Err(_) => {
                    tracing::warn!("HTTP gateway drain timed out, stopping listener");
                    server.abort();
                    match server.await {
                        Err(err) if err.is_cancelled() => return Ok(()),
                        result => result,
                    }
                }
            }
        }
    };
    result.map_err(|err| io::Error::other(format!("http server task panicked: {err}")))?
}

#[cfg(test)]
#[path = "shutdown_tests.rs"]
mod tests;
