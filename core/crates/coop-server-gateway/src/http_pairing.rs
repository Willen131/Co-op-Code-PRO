//! @layer L3
//! @purpose Pairing grants and revocation on authenticated HTTP sessions.
//! @invariants The issuer may delegate only scopes held by the current session.
//! @public-surface auth_pairing_token, auth_revoke_pairing_link, auth_revoke_client
use super::*;

fn may_manage_access(session: &crate::auth::AuthenticatedSession) -> bool {
    !session.is_mobile_access && !session.is_mcp_client && session.has_scope("access:write")
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PairingTokenBody {
    pub access: Option<coop_mcp::oauth::McpAccess>,
    pub purpose: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub label: Option<String>,
}

pub async fn auth_pairing_token(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(body): Json<PairingTokenBody>,
) -> Response {
    let now = unix_now_secs();
    let (origin, _) = request_origin_info(&headers);
    let htu = format!("{origin}/api/auth/pairing-token");
    let issuer = match state
        .auth
        .authenticate_http_headers(&headers, "POST", &htu, now)
    {
        Ok(s) if may_manage_access(&s) => s,
        Ok(_) => return StatusCode::FORBIDDEN.into_response(),
        Err(err) => return gateway_err_response(err),
    };
    let peer = match body.purpose.as_deref() {
        None => false,
        Some("peer-link") if body.access.is_some() => true,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let (subject, scopes) = match body.access {
        Some(access) => {
            let prefix = if peer {
                "mcp-approval:peer-link:"
            } else {
                "mcp-approval:"
            };
            let subject = format!("{prefix}{}", json!(access).as_str().unwrap_or_default());
            (
                subject,
                access.scopes().iter().map(|s| (*s).to_owned()).collect(),
            )
        }
        None => (
            "paired-client".to_owned(),
            body.scopes.unwrap_or_else(|| {
                crate::auth_schema::AUTH_STANDARD_CLIENT_SCOPES
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect()
            }),
        ),
    };
    if scopes.is_empty()
        || expand_contract_scopes(&scopes) != scopes
        || body.label.as_deref().is_some_and(|s| s.trim().is_empty())
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if !scopes.iter().all(|scope| issuer.has_scope(scope)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ttl = 180;
    match state
        .auth
        .create_pairing_credential(&subject, &scopes, ttl, body.label.as_deref(), now)
    {
        Ok((id, credential)) => (
            StatusCode::OK,
            Json(json!({
                "id": id,
                "credential": credential,
                "expiresAt": format_unix_secs_rfc3339(now + ttl),
            })),
        )
            .into_response(),
        Err(err) => gateway_err_response(err),
    }
}

#[derive(Debug, Deserialize)]
pub struct RevokeIdBody {
    #[serde(alias = "sessionId")]
    pub id: String,
}

pub async fn auth_revoke_pairing_link(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(body): Json<RevokeIdBody>,
) -> Response {
    let now = unix_now_secs();
    let (origin, _) = request_origin_info(&headers);
    match state.auth.authenticate_http_headers(
        &headers,
        "POST",
        &format!("{origin}/api/auth/pairing-links/revoke"),
        now,
    ) {
        Ok(s) if may_manage_access(&s) => {}
        Ok(_) => return StatusCode::FORBIDDEN.into_response(),
        Err(err) => return gateway_err_response(err),
    }
    match state.auth.revoke_pairing_link(&body.id, now) {
        Ok(revoked) => (StatusCode::OK, Json(json!({ "revoked": revoked }))).into_response(),
        Err(err) => gateway_err_response(err),
    }
}

pub async fn auth_revoke_client(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(body): Json<RevokeIdBody>,
) -> Response {
    let now = unix_now_secs();
    let (origin, _) = request_origin_info(&headers);
    match state.auth.authenticate_http_headers(
        &headers,
        "POST",
        &format!("{origin}/api/auth/clients/revoke"),
        now,
    ) {
        Ok(s) if may_manage_access(&s) && s.session_id != body.id => {}
        Ok(_) => return StatusCode::FORBIDDEN.into_response(),
        Err(err) => return gateway_err_response(err),
    }
    match state.auth.revoke_session(&body.id, now) {
        Ok(revoked) => (StatusCode::OK, Json(json!({ "revoked": revoked }))).into_response(),
        Err(err) => gateway_err_response(err),
    }
}
