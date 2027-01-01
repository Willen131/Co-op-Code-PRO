//! HTTP, WebSocket and mobile gateway: origin guard, auth, DPoP, WS RPC dispatch, Tailscale serve, and mobile file streaming
//! Server-only: depends on server-safe L0-L2 crates and `coop-server-runtime`, never on a desktop-only or GUI crate

pub mod attachments;
pub mod auth;
pub mod mcp_tools;
pub mod auth_schema;
pub mod auth_tickets;
pub mod auth_types;
pub mod dpop;
mod compression;
mod delegation_worktree;
pub mod external_mcp;
pub mod provider_option_sanitizer;
pub mod http_auth_handlers;
pub mod http_desktop_handlers;
pub mod http_routes;
pub mod keybindings_store;
pub mod mobile_files;
pub mod mobile_files_fs;
mod mobile_projection;
pub mod origin_guard;
pub mod projection_sql_enrich;
pub mod projection_sql_history;
pub mod projection_sql_shell;
pub mod projection_sql_thread;
pub mod project_mutation;
mod preview;
mod project_memories;
mod peer_rpc;
mod client_activity;
mod usage_rpc;
mod forge_rpc;
mod forge_access;
mod editor;
mod mcp_apps;
mod text_generator_models;
mod checkpoint_diff;
mod thread_queries;
mod agent_presets;
mod agent_sessions;
mod thread_search;
pub mod provider_hydration;
mod oauth_approval;
pub mod scheduled;
mod rpc_permissions;
#[cfg(unix)]
mod unix_file;
mod vcs_rpc;
mod workspace_files;
pub(crate) mod workspace_roots;
mod provider_skills;
mod provider_rpc;
pub mod settings_secrets;
pub mod static_assets;
mod storage_rpc;
pub mod tailscale;
pub mod tailscale_funnel;
pub mod ws_rpc;
pub mod ws_rpc_fallback;
pub mod ws_rpc_live;
pub mod ws_rpc_settings;
pub mod ws_rpc_shell_codec;
pub mod ws_rpc_shell_store;
pub mod ws_rpc_terminal;
pub mod ws_rpc_window;
pub mod ws_voice;
#[cfg(test)]
mod fix_10b_tests;

pub use auth::{
    AUTH_RATE_LIMIT_MAX_ATTEMPTS, AUTH_RATE_LIMIT_MAX_BUCKETS, AUTH_RATE_LIMIT_WINDOW_SECS,
    AuthRateLimiter, AuthService, AuthenticatedSession, DEFAULT_SESSION_TTL_SECS,
    DPOP_RENEWABLE_ACCESS_TTL_SECS, HmacPayloadSigner, LEGACY_SESSION_COOKIE_NAME, SessionClaims,
    SessionInvalidationEvent, WS_TICKET_TTL_SECS, WebSocketTicketClaims, WebSocketTicketUse,
    build_session_cookie, constant_time_eq, random_hex, scoped_cookie_name, unix_now_secs,
};
pub use auth_schema::{
    AUTH_ADMIN_CLIENT_SCOPES, AUTH_STANDARD_CLIENT_SCOPES, DESKTOP_BOOTSTRAP_SESSION_ID,
    DESKTOP_READINESS_HMAC_PREFIX, DESKTOP_READINESS_PATH, compute_desktop_readiness_proof,
    expand_contract_scopes, format_unix_secs_rfc3339, normalize_session_method,
};
pub use dpop::{
    DPOP_CLOCK_SKEW_SECS, DpopError, DpopJwk, VerifiedDpopProof, compute_ath, jwk_thumbprint,
    normalize_htu, sign_dpop_proof, verify_dpop_proof,
};
pub use http_auth_handlers::GatewayState;
pub use http_routes::{
    AUTH_MAX_BODY_BYTES, DEFAULT_MAX_BODY_BYTES, GATEWAY_ROUTE_TABLE, GatewayRouter,
};
pub use mobile_files::{
    MAX_CONCURRENT_SHARED_FILE_READS, MOBILE_FILE_DEFAULT_CHUNK_BYTES, MOBILE_FILE_READ_MAX_BYTES,
    MOBILE_FILES_BODY_CAP_BYTES, MobileAccessControlRequest, MobileAccessControlResponse,
    MobileFileResponse, MobileFileRoot, MobileFileStat, MobileFilesConfig, MobileFilesService,
    is_private_name, sniff_file_mime,
};
pub use origin_guard::{
    DESKTOP_RENDERER_ORIGINS, MobileRequestClass, OriginDecision, OriginGuardConfig, ServerMode,
    classify_mobile_request, evaluate_origin, is_desktop_renderer_origin, is_loopback_hostname,
    is_loopback_ip, is_tailnet_hostname, origin_guard_middleware, validate_host_header,
};
pub use static_assets::{
    AssetPathError, ByteRange, RangeOutcome, StaticAssetsState, assets_handler,
    has_static_asset_extension, infer_mime_type, normalize_asset_path, parse_range_header,
    spa_fallback_handler,
};
pub use tailscale::{
    ServeRouteOwnership, TAILSCALE_SERVE_TIMEOUT_MS, TAILSCALE_STATUS_TIMEOUT_MS,
    TailscaleCommandOutput, TailscaleCommandRunner, TailscaleController, TailscaleStatus,
    TailscaleStderrDiagnostic, TokioTailscaleRunner, parse_mobile_serve_route,
    parse_tailscale_status, sanitize_tailscale_stderr,
};
pub use ws_rpc::{
    DefaultWsRpcDispatcher, MAX_CONCURRENT_WS_CONNECTIONS, ORCHESTRATION_PROTOCOL_VERSION,
    OutputWindowState, TERMINAL_OUTPUT_WINDOW_MAX_BYTES, WS_HEARTBEAT_INTERVAL_SECS,
    WS_OUTPUT_WINDOW_MAX_CHUNKS, WsRpcDispatcher, WsRpcHub, WsRpcOutcome, WsUpgradeQuery,
    apply_record_id_table, check_rpc_permission, handle_ws_upgrade, is_known_ws_method,
};
pub use ws_rpc_live::{LiveWsRpcConfig, LiveWsRpcDispatcher};
pub use ws_voice::{
    DEVICE_HUB_MAX_BODY_BYTES, DefaultVoiceStreamBackend, DeviceHubProxy, DeviceHubRouteKind,
    MAX_CONCURRENT_DEVICE_HUB_REQUESTS, VoiceStreamBackend, VoiceTranscriptUpdate, VoiceWsState,
    classify_device_hub_path, decode_pcm_f32_le, handle_device_hub_proxy, handle_voice_ws_upgrade,
    normalize_device_hub_path, sanitize_device_hub_query,
};

/// Errors raised by the gateway transports.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GatewayError {
    #[error("host `{host}` is not allowed")]
    HostRejected { host: String },
    #[error("origin `{origin}` is not allowed")]
    OriginRejected { origin: String },
    #[error("request is unauthorized: {reason}")]
    Unauthorized { reason: String },
    #[error("request is forbidden: {reason}")]
    Forbidden { reason: String },
    #[error("request is forbidden: {method} requires {scope}")]
    MissingScope { method: String, scope: &'static str },
    #[error("RPC failure: {error}")]
    RpcFailure { error: serde_json::Value },
    #[error("rpc method `{method}` is unknown")]
    UnknownMethod { method: String },
    #[error("bad request: {reason}")]
    BadRequest { reason: String },
    #[error("resource not found: {reason}")]
    NotFound { reason: String },
    #[error("payload exceeds maximum size of {max_bytes} bytes")]
    PayloadTooLarge { max_bytes: usize },
    #[error("rate limit exceeded: {reason}")]
    RateLimited { reason: String },
    #[error("service unavailable: {reason}")]
    ServiceUnavailable { reason: String },
    #[error("tailscale error ({diagnostic:?}): {reason}")]
    Tailscale {
        diagnostic: TailscaleStderrDiagnostic,
        reason: String,
    },
    #[error("internal gateway error: {reason}")]
    Internal { reason: String },
}

#[cfg(test)]
mod tests {
    use super::GatewayError;

    #[test]
    fn origin_rejected_error_names_the_origin() {
        let error = GatewayError::OriginRejected {
            origin: "https://evil.example".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "origin `https://evil.example` is not allowed"
        );
        assert!(format!("{error:?}").contains("OriginRejected"));
    }
}
