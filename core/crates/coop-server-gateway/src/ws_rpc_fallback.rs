//! @layer L3
//! @purpose Report unavailable methods and publish the initial server lifecycle.
//! @invariants A known method without a service cannot report successful work.
//! @public-surface unavailable, server_lifecycle

use serde_json::Value;
use tokio::sync::mpsc;
use crate::GatewayError;
use crate::ws_rpc_window::WsRpcOutcome;

// Welcome and ready occur once per connection. The next server boot creates a new connection.
pub(crate) fn server_lifecycle(initial_chunks: Vec<Value>) -> WsRpcOutcome {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move { tx.closed().await });
    WsRpcOutcome::LiveStream { initial_chunks, rx, is_terminal: false }
}

pub(crate) fn unavailable(method: &str) -> Result<WsRpcOutcome, GatewayError> {
    Err(GatewayError::ServiceUnavailable {
        reason: format!("rpc method {method} is unavailable on this server"),
    })
}
