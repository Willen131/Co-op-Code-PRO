//! Authenticate both the token and the current session before granting MCP access.
use super::{AuthService, AuthorizationRequest, HeaderMap, McpAccess, header, unix_now_secs};
use crate::auth::AuthenticatedSession;

pub(super) struct Approver {
    pub(super) holder: String,
    session: AuthenticatedSession,
}

impl Approver {
    pub(super) fn allows(&self, access: McpAccess) -> bool {
        access
            .scopes()
            .iter()
            .all(|scope| self.session.has_scope(scope))
    }
}

pub(super) fn approver(
    service: &AuthService,
    headers: &HeaderMap,
    auth: &AuthorizationRequest,
    path: &str,
) -> Option<Approver> {
    let now = unix_now_secs();
    let htu = format!("{}{path}", auth.issuer);
    let mut session = service
        .authenticate_http_headers(headers, "POST", &htu, now)
        .ok()?;
    let current = service
        .load_active_session_by_id(&session.session_id, now)
        .ok()?;
    if session.jkt != current.jkt
        || session.subject != current.subject
        || session.is_mobile_access
        || session.is_mcp_client
    {
        return None;
    }
    session.scopes = current
        .scopes
        .iter()
        .filter(|s| session.has_scope(s))
        .cloned()
        .collect();
    if !session.has_scope("access:write") || !session.has_scope("orchestration:read") {
        return None;
    }
    let holder = match &session.jkt {
        Some(key)
            if headers
                .get(header::AUTHORIZATION)?
                .to_str()
                .ok()?
                .starts_with("DPoP ") =>
        {
            format!("dpop:{key}")
        }
        Some(_) => return None,
        None => format!("session:{}", session.session_id),
    };
    Some(Approver { holder, session })
}
