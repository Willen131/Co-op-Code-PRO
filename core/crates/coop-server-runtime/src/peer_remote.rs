//! @layer L3
//! @purpose PeerLinks (headless MCP OAuth client, Coop-Peer-Hop fence, Coop-Mode-Limit clamp, rolling renewal) & RemoteDelegation follower reconnect
//! @invariants Zero HTTP redirects; unfenced peers rejected; anti-chaining forbids transitive links; follower reconnects with 2s->5m backoff and 3-defect cap
//! @public-surface FOLLOW_INITIAL_BACKOFF_MS, FOLLOW_MAX_BACKOFF_MS, FOLLOW_MAX_CONSECUTIVE_DEFECTS, PeerEnvironmentProbe, PeerLinkRecord, PeerLinks, RemoteDelegationRequest, RemoteWaitResult, RemoteFinalError, RemoteWaitError, RemoteDelegationTransport, RemoteFollowOutcome, RemoteDelegation

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use coop_mcp::MCP_PEER_LINK_SOFTWARE_ID;
use coop_mcp::oauth::compute_pkce_challenge;
use coop_primitives::{InteractionMode, RuntimeMode};
use coop_sqlite::SqliteKernel;
use parking_lot::Mutex;
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::RuntimeError;
pub use crate::peer_http::{
    COOP_PEER_HOP_HEADER, ModeLimitCeiling, PEER_LINK_DEFAULT_TTL_SECS, PEER_LINK_REDIRECT_URI,
    PeerHttpResponse, PeerHttpTransport, ReqwestPeerHttpTransport, assert_not_chained,
    build_outbound_peer_headers, clamp_mode_limit, extract_query_param, extract_rolling_expires_at,
    namespace_client_request_id, parse_peer_hop_header, validate_peer_origin,
};
pub use crate::remote_delegation::{
    BoxSleepFuture, BoxWaitFuture, FOLLOW_INITIAL_BACKOFF_MS, FOLLOW_MAX_BACKOFF_MS,
    FOLLOW_MAX_CONSECUTIVE_DEFECTS, RemoteDelegation, RemoteDelegationRequest,
    RemoteDelegationTransport, RemoteFinalError, RemoteFollowOutcome, RemoteWaitError,
    RemoteWaitResult, ValidatedRemoteDelegation,
};
use crate::secrets::ServerSecretStore;

pub const PEER_PROBE_TIMEOUT_SECS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerEnvironmentCapabilities {
    #[serde(default)]
    pub mcp_mode_limit_header: bool,
    #[serde(default)]
    pub link_fence: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerEnvironmentProbe {
    pub environment_id: String,
    #[serde(default)]
    pub label: String,
    pub capabilities: PeerEnvironmentCapabilities,
}

impl PeerEnvironmentProbe {
    pub fn link_limits_hold(&self) -> bool {
        self.capabilities.mcp_mode_limit_header && self.capabilities.link_fence
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerLinkRecord {
    pub environment_id: String,
    pub secret_name: String,
    pub label: String,
    pub urls: Vec<String>,
    pub access_ceiling: ModeLimitCeilingSpec,
    pub linked_at_ms: i64,
    pub expires_at_ms: i64,
    pub fenced: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeLimitCeilingSpec {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
}

impl From<ModeLimitCeiling> for ModeLimitCeilingSpec {
    fn from(value: ModeLimitCeiling) -> Self {
        Self {
            runtime_mode: value.runtime_mode,
            interaction_mode: value.interaction_mode,
        }
    }
}

impl From<ModeLimitCeilingSpec> for ModeLimitCeiling {
    fn from(value: ModeLimitCeilingSpec) -> Self {
        Self {
            runtime_mode: value.runtime_mode,
            interaction_mode: value.interaction_mode,
        }
    }
}

/// Manages outbound peer environment links with headless MCP OAuth, anti-chaining,
/// mode-ceiling clamping, and silent rolling token renewal.
pub struct PeerLinks {
    transport: Arc<dyn PeerHttpTransport>,
    secrets: Arc<ServerSecretStore>,
    kernel: Option<Arc<SqliteKernel>>,
    links: Mutex<HashMap<String, PeerLinkRecord>>,
    timeout: Duration,
}

impl PeerLinks {
    pub fn new(
        transport: Arc<dyn PeerHttpTransport>,
        secrets: Arc<ServerSecretStore>,
        kernel: Option<Arc<SqliteKernel>>,
    ) -> Self {
        Self {
            transport,
            secrets,
            kernel,
            links: Mutex::new(HashMap::new()),
            timeout: Duration::from_secs(PEER_PROBE_TIMEOUT_SECS),
        }
    }

    pub fn get_link(&self, environment_id: &str) -> Option<PeerLinkRecord> {
        self.links.lock().get(environment_id).cloned()
    }

    pub fn insert_link_for_test(&self, record: PeerLinkRecord) {
        self.links
            .lock()
            .insert(record.environment_id.clone(), record);
    }

    /// Probes `<origin>/.well-known/coop/environment` and ensures `mcpModeLimitHeader && linkFence`.
    pub async fn probe_environment(&self, origin: &str) -> Result<PeerEnvironmentProbe, RuntimeError> {
        let normalized = validate_peer_origin(origin)?;
        let url = format!("{normalized}/.well-known/coop/environment");
        let resp = self
            .transport
            .get(&url, &BTreeMap::new(), self.timeout)
            .await?;
        if resp.status != 200 {
            return Err(RuntimeError::PeerLink {
                reason: format!("environment probe returned HTTP {}", resp.status),
            });
        }
        serde_json::from_slice(&resp.body).map_err(|e| RuntimeError::PeerLink {
            reason: format!("decode environment probe: {e}"),
        })
    }

    /// Headless MCP OAuth pairing: probe -> register (`coop-code-peer-link`) -> PKCE S256 decision
    /// -> extract `code` from `redirectTo` -> token exchange -> store in `ServerSecretStore` + SQLite.
    pub async fn link_peer_headless(
        &self,
        origin: &str,
        pairing_code: &str,
        access_ceiling: ModeLimitCeiling,
        now_ms: i64,
    ) -> Result<PeerLinkRecord, RuntimeError> {
        let normalized = validate_peer_origin(origin)?;
        let probe = self.probe_environment(&normalized).await?;
        if !probe.link_limits_hold() {
            return Err(RuntimeError::PeerLink {
                reason: String::from("peer lacks required mcpModeLimitHeader / linkFence capabilities"),
            });
        }
        let empty = BTreeMap::new();
        let reg_body = serde_json::to_vec(&json!({
            "client_name": "Co-op Code Peer Link",
            "redirect_uris": [PEER_LINK_REDIRECT_URI],
            "software_id": MCP_PEER_LINK_SOFTWARE_ID,
        }))
        .map_err(|e| peer_err("serialize register", e))?;
        let reg_resp = self
            .transport
            .post_json(&format!("{normalized}/oauth/mcp/register"), &empty, &reg_body, self.timeout)
            .await?;
        if !(200..300).contains(&reg_resp.status) {
            return Err(RuntimeError::PeerLink {
                reason: format!("oauth register failed with HTTP {}", reg_resp.status),
            });
        }
        let reg_json: Value =
            serde_json::from_slice(&reg_resp.body).map_err(|e| peer_err("decode register", e))?;
        let client_id = reg_json
            .get("client_id")
            .and_then(Value::as_str)
            .ok_or_else(|| RuntimeError::PeerLink {
                reason: String::from("register response missing client_id"),
            })?;

        let mut verifier_raw = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut verifier_raw);
        let code_verifier = URL_SAFE_NO_PAD.encode(verifier_raw);
        let code_challenge = compute_pkce_challenge(&code_verifier);
        let resource = format!("{normalized}/mcp");

        let decision_body = serde_json::to_vec(&json!({
            "_tag": "pairing-code",
            "code": pairing_code,
            "clientId": client_id,
            "redirectUri": PEER_LINK_REDIRECT_URI,
            "codeChallenge": code_challenge,
            "codeChallengeMethod": "S256",
            "resource": resource,
        }))
        .map_err(|e| peer_err("serialize decision", e))?;
        let dec_resp = self
            .transport
            .post_json(
                &format!("{normalized}/oauth/mcp/decision"),
                &empty,
                &decision_body,
                self.timeout,
            )
            .await?;
        if !(200..300).contains(&dec_resp.status) {
            return Err(RuntimeError::PeerLink {
                reason: format!("oauth decision failed with HTTP {}", dec_resp.status),
            });
        }
        let dec_json: Value =
            serde_json::from_slice(&dec_resp.body).map_err(|e| peer_err("decode decision", e))?;
        let redirect_to = dec_json
            .get("redirectTo")
            .and_then(Value::as_str)
            .ok_or_else(|| RuntimeError::PeerLink {
                reason: String::from("decision response missing redirectTo"),
            })?;
        let auth_code = extract_query_param(redirect_to, "code").ok_or_else(|| {
            RuntimeError::PeerLink {
                reason: String::from("redirectTo missing authorization code"),
            }
        })?;

        let token_body = serde_json::to_vec(&json!({
            "grant_type": "authorization_code",
            "code": auth_code,
            "redirect_uri": PEER_LINK_REDIRECT_URI,
            "client_id": client_id,
            "code_verifier": code_verifier,
            "resource": resource,
        }))
        .map_err(|e| peer_err("serialize token request", e))?;
        let tok_resp = self
            .transport
            .post_json(&format!("{normalized}/oauth/mcp/token"), &empty, &token_body, self.timeout)
            .await?;
        if !(200..300).contains(&tok_resp.status) {
            return Err(RuntimeError::PeerLink {
                reason: format!("oauth token exchange failed with HTTP {}", tok_resp.status),
            });
        }
        let tok_json: Value =
            serde_json::from_slice(&tok_resp.body).map_err(|e| peer_err("decode token", e))?;
        let access_token = tok_json
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RuntimeError::PeerLink {
                reason: String::from("token response missing access_token"),
            })?;
        let expires_in_secs = tok_json
            .get("expires_in")
            .and_then(Value::as_u64)
            .unwrap_or(PEER_LINK_DEFAULT_TTL_SECS);
        let secret_name = format!("peer-link-{}", random_hex_16());
        self.secrets.set(&secret_name, access_token.as_bytes())?;

        let record = PeerLinkRecord {
            environment_id: probe.environment_id,
            secret_name,
            label: probe.label,
            urls: vec![normalized],
            access_ceiling: access_ceiling.into(),
            linked_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add((expires_in_secs as i64).saturating_mul(1_000)),
            fenced: true,
        };
        if let Some(kernel) = &self.kernel {
            persist_peer_link(kernel, &record)?;
        }
        self.links
            .lock()
            .insert(record.environment_id.clone(), record.clone());
        Ok(record)
    }

    /// Calls a linked peer's `/mcp` endpoint with:
    /// (1) `Coop-Peer-Hop` anti-chaining enforcement,
    /// (2) `fenced` & expiry check + pre-call `environmentId` probe verification,
    /// (3) `Coop-Mode-Limit` ceiling clamp,
    /// (4) rolling `Coop-Link-Expires-At` renewal persisted to SQLite.
    #[allow(clippy::too_many_arguments)]
    pub async fn call_peer_mcp(
        &self,
        environment_id: &str,
        inbound_hop: u8,
        inbound_peer_linked: bool,
        requested_mode: ModeLimitCeiling,
        caller_ceiling: Option<ModeLimitCeiling>,
        sender_thread: Option<&str>,
        jsonrpc_body: &[u8],
        now_ms: i64,
    ) -> Result<PeerHttpResponse, RuntimeError> {
        assert_not_chained(inbound_hop, inbound_peer_linked)?;
        let record = self
            .links
            .lock()
            .get(environment_id)
            .cloned()
            .ok_or_else(|| RuntimeError::PeerLink {
                reason: format!("unknown peer environment `{environment_id}`"),
            })?;
        if !record.fenced || record.expires_at_ms <= now_ms {
            return Err(RuntimeError::PeerLink {
                reason: format!("peer link `{environment_id}` is unfenced or expired"),
            });
        }
        let origin = record
            .urls
            .first()
            .ok_or_else(|| RuntimeError::PeerLink {
                reason: format!("peer link `{environment_id}` has no URLs"),
            })?
            .clone();
        // Verify peer identity and fence capabilities before sending Bearer token.
        let probe = self.probe_environment(&origin).await?;
        if probe.environment_id != environment_id || !probe.link_limits_hold() {
            return Err(RuntimeError::PeerLink {
                reason: format!(
                    "peer identity/fence mismatch for `{environment_id}` at `{origin}`"
                ),
            });
        }
        let secret = self
            .secrets
            .get(&record.secret_name)?
            .ok_or_else(|| RuntimeError::PeerLink {
                reason: format!("missing bearer secret `{}`", record.secret_name),
            })?;
        let token = std::str::from_utf8(secret.expose_secret()).map_err(|_| {
            RuntimeError::PeerLink {
                reason: String::from("bearer secret is not valid UTF-8"),
            }
        })?;
        let effective_mode = clamp_mode_limit(
            requested_mode,
            record.access_ceiling.into(),
            caller_ceiling,
        );
        let headers = build_outbound_peer_headers(token, effective_mode, sender_thread);
        let resp = self
            .transport
            .post_json(&format!("{origin}/mcp"), &headers, jsonrpc_body, self.timeout)
            .await?;
        if let Some(renewed_expires_at) = extract_rolling_expires_at(&resp.headers) {
            self.apply_rolling_renewal(environment_id, renewed_expires_at)?;
        }
        Ok(resp)
    }

    /// Monotonically advances `expires_at_ms` when a peer returns `Coop-Link-Expires-At`.
    pub fn apply_rolling_renewal(
        &self,
        environment_id: &str,
        new_expires_at_ms: i64,
    ) -> Result<bool, RuntimeError> {
        let updated = {
            let mut guard = self.links.lock();
            let Some(record) = guard.get_mut(environment_id) else {
                return Ok(false);
            };
            if new_expires_at_ms <= record.expires_at_ms {
                return Ok(false);
            }
            record.expires_at_ms = new_expires_at_ms;
            record.clone()
        };
        if let Some(kernel) = &self.kernel {
            let env_id = updated.environment_id.clone();
            let exp_str = updated.expires_at_ms.to_string();
            kernel
                .submit_write(move |tx| {
                    tx.execute(
                        "UPDATE peer_environment_links SET expires_at = ?1 WHERE environment_id = ?2",
                        (exp_str.as_str(), env_id.as_str()),
                    )?;
                    Ok(())
                })
                .map_err(|e| RuntimeError::PeerLink {
                    reason: e.to_string(),
                })?;
        }
        Ok(true)
    }
}

fn peer_err(ctx: &str, err: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::PeerLink {
        reason: format!("{ctx}: {err}"),
    }
}

fn random_hex_16() -> String {
    let mut raw = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut raw);
    let mut out = String::with_capacity(32);
    for b in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn persist_peer_link(kernel: &SqliteKernel, record: &PeerLinkRecord) -> Result<(), RuntimeError> {
    let urls_json =
        serde_json::to_string(&record.urls).map_err(|e| peer_err("serialize urls", e))?;
    let access = ModeLimitCeiling::from(record.access_ceiling).to_header_value();
    let env_id = record.environment_id.clone();
    let secret_name = record.secret_name.clone();
    let label = record.label.clone();
    let linked_at = record.linked_at_ms.to_string();
    let expires_at = record.expires_at_ms.to_string();
    let fenced = i64::from(record.fenced);
    kernel
        .submit_write(move |tx| {
            tx.execute(
                "INSERT INTO peer_environment_links \
                 (environment_id, secret_name, label, urls_json, access, linked_at, expires_at, \
                  last_reached_at, last_error, fenced) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8) \
                 ON CONFLICT(environment_id) DO UPDATE SET \
                  secret_name = excluded.secret_name, label = excluded.label, \
                  urls_json = excluded.urls_json, access = excluded.access, \
                  expires_at = excluded.expires_at, fenced = excluded.fenced",
                (
                    env_id.as_str(),
                    secret_name.as_str(),
                    label.as_str(),
                    urls_json.as_str(),
                    access.as_str(),
                    linked_at.as_str(),
                    expires_at.as_str(),
                    fenced,
                ),
            )?;
            Ok(())
        })
        .map_err(|e| peer_err("persist peer_environment_links", e))
}
