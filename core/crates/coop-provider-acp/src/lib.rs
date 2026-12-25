//! @layer L2
//! @purpose ACP driver family (Antigravity, ACP Registry, Grok, Kiro, fx) over dual v1/v2 JSON-RPC NDJSON with a subagent watchdog
//! @invariants Depends only on L0/L1 and `coop-provider-core`; never imports a sibling provider crate or another L2 crate
//! @public-surface AcpProviderError, acp_wire, policy, registry_presets, watchdog, drivers, AntigravityDriver, AcpRegistryDriver, GrokDriver, KiroDriver, FxDriver

pub mod acp_wire;
pub mod drivers;
pub mod error;
pub mod multimodal;
pub mod policy;
pub mod registry_presets;
pub mod watchdog;

pub use crate::acp_wire::{
    ACP_MAX_LINE_BYTES, ACP_PROTOCOL_VERSION_V1, ACP_PROTOCOL_VERSION_V2,
    ACP_RAW_NOTIFICATION_LIMIT, ACP_RAW_NOTIFICATION_MAX_BYTES, AcpClientInfo, AcpJsonRpcFrame,
    AcpMcpServerConfig, AcpNameValue, AcpPromptCompletionTracker, AcpProtocolGeneration,
    COOP_CODE_ACP_MCP_AUTHORIZATION_ENV, COOP_CODE_ACP_MCP_ENDPOINT_ENV,
    COOP_CODE_ACP_MCP_ENTRYPOINT_ENV, COOP_CODE_ACP_MCP_NODE_ENV, COOP_CODE_THREAD_ID_ENV,
    ELECTRON_RUN_AS_NODE_ENV, NegotiatedInitialize, build_auth_request_method,
    build_jsonrpc_error, build_jsonrpc_notification, build_jsonrpc_request,
    build_jsonrpc_response, build_negotiating_initialize_request, build_session_cancel_notification,
    build_session_fork_request, build_session_load_or_resume_request, build_session_new_request,
    build_session_prompt_request, build_session_set_config_option_request,
    build_session_set_mode_request, build_session_set_model_request, methods,
    negotiate_initialize_response, parse_jsonrpc_frame,
};
pub use crate::drivers::{
    ACP_REGISTRY_DRIVER_KIND, ANTIGRAVITY_ACP_ARGS, ANTIGRAVITY_DEFAULT_AUTH_METHOD,
    ANTIGRAVITY_DRIVER_KIND, AcpRegistryDriver, AntigravityDriver, FX_ACP_ARGS, FX_DEFAULT_EFFORT,
    FX_DRIVER_KIND, FX_EFFORT_CONFIG_ID, FX_FULL_ACCESS_MODE_ID, FX_MODE_CONFIG_ID,
    FX_MODEL_CONFIG_ID, FX_PROVIDER_CONFIG_ID, FxDriver, GROK_DRIVER_KIND, GrokDriver,
    KIRO_ACP_ARGS, KIRO_AGENT_CONFIG_ID, KIRO_AUTOPILOT_CONFIG_ID, KIRO_COMPACT_METHOD,
    KIRO_DRIVER_KIND, KIRO_EFFORT_CONFIG_ID, KIRO_MODEL_CONFIG_ID, KIRO_STEER_METHOD, KiroDriver,
    XAI_ASK_USER_QUESTION_METHODS, XAI_EXIT_PLAN_MODE_METHODS, XAI_INTERJECT_METHOD,
    antigravity_client_info, antigravity_permission_disposition, antigravity_session_meta,
    antigravity_steers_with_prompt, build_fx_config_requests, build_kiro_compact_frame,
    build_kiro_compact_request, build_kiro_steer_frame, build_kiro_steer_request,
    build_xai_interject_frame, build_xai_interject_request, extract_kiro_steering_injected_id,
    fx_session_meta, grok_acp_spawn_args, is_cancelled_fx_command, is_xai_interject_queued,
    kiro_autopilot_value, kiro_compact_supported, parse_kiro_steer_queued_id,
};
pub use crate::error::AcpProviderError;
pub use crate::multimodal::{
    ACP_MAX_IMAGE_BYTES, acp_supports_image_prompts, build_acp_image_block, build_acp_image_blocks,
    build_acp_prompt_blocks, is_acp_native_image_mime,
};
pub use crate::policy::{
    AcpPermissionDisposition, base_acp_capabilities, build_acp_mcp_bridge_env,
    build_acp_spawn_spec, build_permission_response, evaluate_permission_policy, is_acp_read_kind,
    normalize_acp_frame, prefers_http_mcp_transport,
};
pub use crate::registry_presets::{
    AcpRegistryPreset, BUILTIN_ACP_REGISTRY_PRESETS, DevReplayInstanceConfig, find_registry_preset,
    hydrate_dev_replay_instance,
};
pub use crate::watchdog::{
    ACP_OUTLIVING_SUBAGENT_POLL_INTERVAL_MS, ACTIVE_DETACHED_SUBAGENT_STATES,
    ANTIGRAVITY_DELEGATE_TASK_TOOL_NAME, AntigravityChildWork, AntigravityChildrenWorkState,
    AntigravityMcpSessionContext, DetachedChildRecord, DetachedSubagentSettledStatus,
    OutlivingSubagentWatchdog, WatchdogPollOutcome, antigravity_exposes_delegate_task,
    antigravity_session_system_prompt_append, detached_subagent_settled_status,
    is_active_detached_subagent_state,
};

#[cfg(test)]
mod tests;
