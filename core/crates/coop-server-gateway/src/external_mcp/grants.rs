//! Pair and revoke external MCP clients without affecting desktop or phone sessions.
//! Persist only bearer digests and display metadata. Serialize consent, exchange and revocation.
use super::ExternalMcpContext;
use crate::{GatewayError, auth::unix_now_secs, settings_secrets::persist_json_atomic_safe};
use coop_mcp::{
    McpError, McpOAuthUrls, McpTokenRequest, McpTokenResponse, oauth::McpAccess,
    registry::sha256_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

#[derive(Default)]
pub(crate) struct Registry(Option<Grants>);

#[derive(Default, Clone, Serialize, Deserialize)]
struct Grants {
    clients: BTreeMap<String, Client>,
    disabled_static: BTreeSet<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Client {
    id: String,
    name: String,
    level: McpAccess,
    expires_at_ms: u64,
}

fn file(ctx: &ExternalMcpContext) -> PathBuf {
    ctx.shell
        .home_dir()
        .join("userdata/external-mcp-grants.json")
}

fn unavailable() -> GatewayError {
    GatewayError::Internal {
        reason: "External grants unavailable".into(),
    }
}

impl Registry {
    fn load(&mut self, ctx: &ExternalMcpContext) -> Result<&Grants, GatewayError> {
        if self.0.is_none() {
            self.0 = Some(match std::fs::read(file(ctx)) {
                Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| unavailable())?,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Grants::default(),
                Err(_) => return Err(unavailable()),
            });
        }
        self.0.as_ref().ok_or_else(unavailable)
    }

    fn save(&mut self, ctx: &ExternalMcpContext, next: Grants) -> Result<(), GatewayError> {
        persist_json_atomic_safe(&file(ctx), &json!(next))?;
        self.0 = Some(next);
        Ok(())
    }
}

const REVOKE_PENDING: &str = "UPDATE auth_pairing_links SET revoked_at=?1
    WHERE subject GLOB 'mcp-approval:gemini:*' AND method='one-time-token'
    AND consumed_at IS NULL AND revoked_at IS NULL";

pub(super) fn pair(ctx: &ExternalMcpContext, level: &str) -> Result<Value, GatewayError> {
    let access: McpAccess =
        serde_json::from_value(json!(level)).map_err(|_| GatewayError::BadRequest {
            reason: "Invalid access level".into(),
        })?;
    let scopes = serde_json::to_string(access.scopes()).map_err(|_| unavailable())?;
    let id = format!("pair_{}", crate::auth::random_hex(12));
    let code = crate::auth::random_b64url(32);
    let digest = format!("sha256:{}", sha256_hex(&code));
    let subject = format!("mcp-approval:gemini:{level}");
    let _guard = ctx.state.auth.external_grants.lock();
    let now = unix_now_secs();
    // The pairing limiter reconciles live credential IDs before checking the lock.
    // Rotate both rows in one transaction so a failed insert leaves the old PIN valid.
    ctx.state
        .auth
        .sqlite
        .submit_write(move |tx| {
            tx.execute(REVOKE_PENDING, [now.to_string()])?;
            tx.execute(
                "INSERT INTO auth_pairing_links
             (id, credential, method, scopes, subject, label, created_at, expires_at)
             VALUES (?1, ?2, 'one-time-token', ?3, ?4, 'Gemini', ?5, ?6)",
                (
                    id,
                    digest,
                    scopes,
                    subject,
                    now.to_string(),
                    (now + 600).to_string(),
                ),
            )?;
            Ok(())
        })
        .map_err(|_| unavailable())?;
    ctx.state.auth.pairing_limits.begin_external_pair();
    Ok(json!({"level":level,"code":code,"expiresAtMs":(now + 600)*1000}))
}

fn now_ms() -> u64 {
    unix_now_secs().max(0) as u64 * 1000
}

pub(super) fn exchange(
    ctx: &ExternalMcpContext,
    urls: &McpOAuthUrls,
    request: &McpTokenRequest,
) -> Result<McpTokenResponse, McpError> {
    let failed = || McpError::OAuth {
        error: "invalid_grant".into(),
        description: "External authorization unavailable".into(),
    };
    let mut registry = ctx.state.auth.external_grants.lock();
    let token = ctx.state.mcp_oauth.exchange_code(urls, request)?;
    if token.claims.method != "external-mcp" {
        return Err(failed());
    }
    let mut next = registry.load(ctx).map_err(|_| failed())?.clone();
    let now = now_ms();
    next.clients.retain(|_, client| client.expires_at_ms > now);
    if next.clients.len() >= 256 {
        return Err(failed());
    }
    next.clients.insert(
        sha256_hex(&token.access_token),
        Client {
            id: crate::auth::random_hex(12),
            name: token.claims.sub.clone(),
            level: token.claims.rtc.ok_or_else(failed)?,
            expires_at_ms: token.claims.exp.saturating_mul(1000),
        },
    );
    registry.save(ctx, next).map_err(|_| failed())?;
    Ok(token)
}

pub(super) fn authorized(ctx: &ExternalMcpContext, token: &str, is_static: bool) -> bool {
    let digest = sha256_hex(token);
    ctx.state
        .auth
        .external_grants
        .lock()
        .load(ctx)
        .is_ok_and(|grants| {
            if is_static {
                !grants.disabled_static.contains(&digest)
            } else {
                grants.clients.contains_key(&digest)
            }
        })
}

pub(super) fn active_namespace(ctx: &ExternalMcpContext, owner: &str) -> bool {
    let Some(key) = owner.strip_prefix("external:") else {
        return false;
    };
    ctx.state
        .auth
        .external_grants
        .lock()
        .load(ctx)
        .is_ok_and(|g| {
            g.clients
                .get(key)
                .is_some_and(|c| c.expires_at_ms > now_ms())
                || ctx
                    .config
                    .static_bearer_token
                    .as_deref()
                    .is_some_and(|token| {
                        sha256_hex(token) == key && !g.disabled_static.contains(key)
                    })
        })
}

pub(super) fn clients(ctx: &ExternalMcpContext) -> Vec<Value> {
    let now = now_ms();
    let mut registry = ctx.state.auth.external_grants.lock();
    let Ok(grants) = registry.load(ctx) else {
        return vec![];
    };
    grants
        .clients
        .values()
        .filter(|client| client.expires_at_ms > now)
        .map(|client| json!(client))
        .collect()
}

pub(super) async fn revoke(
    ctx: Arc<ExternalMcpContext>,
    client_id: Option<String>,
) -> Result<(), GatewayError> {
    // Finish stopping jobs even if the desktop disconnects after the grant write.
    tokio::spawn(async move {
        let direct = &ctx.shell.direct;
        let _starts = direct.starts.write().await;
        let target = ctx.clone();
        let owners = tokio::task::spawn_blocking(move || match client_id {
            Some(id) => revoke_client(&target, &id).map(Some),
            None => revoke_all(&target).map(|()| None),
        })
        .await
        .map_err(|_| unavailable())??;
        direct.stop_matching(&ctx.shell, owners.as_ref()).await
    })
    .await
    .map_err(|_| unavailable())?
}

fn revoke_client(
    ctx: &ExternalMcpContext,
    client_id: &str,
) -> Result<BTreeSet<String>, GatewayError> {
    let mut registry = ctx.state.auth.external_grants.lock();
    let mut next = registry.load(ctx)?.clone();
    let mut owners = BTreeSet::new();
    next.clients.retain(|digest, client| {
        if client.id != client_id {
            return true;
        }
        owners.insert(format!("external:{digest}"));
        false
    });
    if !owners.is_empty() {
        registry.save(ctx, next)?;
    }
    Ok(owners)
}

fn revoke_all(ctx: &ExternalMcpContext) -> Result<(), GatewayError> {
    let mut registry = ctx.state.auth.external_grants.lock();
    ctx.state.mcp_oauth.revoke_external_codes();
    let now = unix_now_secs().to_string();
    ctx.state
        .auth
        .sqlite
        .submit_write(move |tx| {
            tx.execute(REVOKE_PENDING, [now])?;
            Ok(())
        })
        .map_err(|_| unavailable())?;
    let mut next = registry.load(ctx)?.clone();
    next.clients.clear();
    if let Some(token) = ctx.config.static_bearer_token.as_deref() {
        next.disabled_static.insert(sha256_hex(token));
    }
    registry.save(ctx, next)
}
