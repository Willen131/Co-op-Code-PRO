use super::*;
#[cfg(test)]
#[path = "http_pr_diff_tests.rs"]
mod tests;
use crate::forge_access::pr_diff::pull_diff;

pub(super) async fn pull_requests_diff(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let session = match require_api_auth(&state, &headers, "POST", "/api/pull-requests/diff").await
    {
        Ok(session) => session,
        Err(resp) => return resp,
    };
    if !session.has_scope("orchestration:read") || session.is_mcp_client {
        return gateway_err_response(GatewayError::Forbidden {
            reason: "Pull request diff requires orchestration:read".into(),
        });
    }
    match pull_diff(&state.auth.sqlite, &body).await {
        Ok(result) => Json(result).into_response(),
        Err(e) => gateway_err_response(e),
    }
}
