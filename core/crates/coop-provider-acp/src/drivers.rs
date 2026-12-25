//! @layer L2
//! @purpose Concrete `ProviderDriver` implementations for all 5 ACP-family drivers
//! @invariants Zero unwrap/expect; each driver shares `acp_wire` normalization without sibling provider deps
//! @public-surface AntigravityDriver, AcpRegistryDriver, GrokDriver, KiroDriver, FxDriver, BUILTIN_ACP_REGISTRY_PRESETS, AcpRegistryPreset, DevReplayInstanceConfig

use coop_primitives::RuntimeMode;
use coop_provider_core::{
    DiagnosticLogLevel, ProviderAdapterEvent, ProviderAvailabilitySnapshot, ProviderCoreError,
    ProviderDriver, ProviderDriverMetadata, SubagentCapabilities,
};
use serde_json::{Map, Value, json};

use crate::acp_wire::{
    AcpClientInfo, AcpPermissionDisposition, build_jsonrpc_request, evaluate_permission_policy,
    normalize_acp_frame, prefers_http_mcp_transport,
};
use crate::error::AcpProviderError;
pub use crate::policy::base_acp_capabilities;
use crate::watchdog::{
    AntigravityMcpSessionContext, antigravity_exposes_delegate_task,
    antigravity_session_system_prompt_append,
};

pub const ANTIGRAVITY_DRIVER_KIND: &str = "antigravity";
pub const ACP_REGISTRY_DRIVER_KIND: &str = "acpRegistry";
pub const GROK_DRIVER_KIND: &str = "grok";
pub const KIRO_DRIVER_KIND: &str = "kiro";
pub const FX_DRIVER_KIND: &str = "fx";

pub const ANTIGRAVITY_DEFAULT_AUTH_METHOD: &str = "oauth-personal";
pub const ANTIGRAVITY_ACP_ARGS: &[&str] = &["acp"];
pub const KIRO_ACP_ARGS: &[&str] = &["acp", "--agent-engine=v3", "--auth-method=cli"];
pub const FX_ACP_ARGS: &[&str] = &["acp"];

pub const FX_PROVIDER_CONFIG_ID: &str = "provider";
pub const FX_MODEL_CONFIG_ID: &str = "model";
pub const FX_MODE_CONFIG_ID: &str = "mode";
pub const FX_EFFORT_CONFIG_ID: &str = "effort";
pub const FX_DEFAULT_EFFORT: &str = "medium";
pub const FX_FULL_ACCESS_MODE_ID: &str = "full-access";

pub const XAI_INTERJECT_METHOD: &str = "_x.ai/interject";
pub const XAI_EXIT_PLAN_MODE_METHODS: &[&str] = &["x.ai/exit_plan_mode", "_x.ai/exit_plan_mode"];
pub const XAI_ASK_USER_QUESTION_METHODS: &[&str] =
    &["x.ai/ask_user_question", "_x.ai/ask_user_question"];

pub const KIRO_COMPACT_METHOD: &str = "_kiro/session/compact";
pub const KIRO_STEER_METHOD: &str = "_session/steer";
pub const KIRO_AUTOPILOT_CONFIG_ID: &str = "autopilot";
pub const KIRO_MODEL_CONFIG_ID: &str = "model";
pub const KIRO_EFFORT_CONFIG_ID: &str = "effortLevel";
pub const KIRO_AGENT_CONFIG_ID: &str = "mode";



fn parse_semver_triple(version: Option<&str>) -> Option<(u32, u32, u32)> {
    let raw = version?.trim().trim_start_matches('v');
    let core = raw.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

/// Returns `true` when `agy acp` >= 1.5.0 (subsequent prompt steers active turn).
pub fn antigravity_steers_with_prompt(agent_version: Option<&str>) -> bool {
    parse_semver_triple(agent_version).is_some_and(|v| v >= (1, 5, 0))
}

/// Older `agy acp` (< 1.5.1) allowlists editors such as `zed` for non-Gemini models.
pub fn antigravity_client_info(agent_version: Option<&str>, coop_version: &str) -> AcpClientInfo {
    if parse_semver_triple(agent_version).is_some_and(|v| v >= (1, 5, 1)) {
        AcpClientInfo {
            name: "coop-code".to_owned(),
            title: Some("Co-op Code".to_owned()),
            version: coop_version.to_owned(),
        }
    } else {
        AcpClientInfo {
            name: "zed".to_owned(),
            title: None,
            version: "0.0.0".to_owned(),
        }
    }
}

pub fn antigravity_session_meta(
    agent_capabilities: Option<&Value>,
    base_instructions: &str,
    mcp_session: Option<&AntigravityMcpSessionContext>,
) -> Option<Value> {
    let append_supported = agent_capabilities
        .and_then(|c| c.pointer("/_meta/antigravity/systemPrompt/append"))
        .and_then(Value::as_bool)
        == Some(true);
    if !append_supported {
        return None;
    }
    let exposed = antigravity_exposes_delegate_task(mcp_session);
    let text = antigravity_session_system_prompt_append(base_instructions, exposed);
    Some(json!({ "antigravity": { "systemPrompt": { "append": text } } }))
}

/// Preserves `Deny` for non-read tools under read-only mode even when `runtime_mode` is `Auto`.
pub fn antigravity_permission_disposition(
    read_only: bool,
    runtime_mode: RuntimeMode,
    tool_kind: Option<&str>,
    requires_review: bool,
) -> AcpPermissionDisposition {
    evaluate_permission_policy(read_only, runtime_mode, tool_kind, requires_review)
}

#[derive(Debug, Clone)]
pub struct AntigravityDriver {
    metadata: ProviderDriverMetadata,
}

impl Default for AntigravityDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl AntigravityDriver {
    pub fn new() -> Self {
        let mut capabilities = base_acp_capabilities();
        capabilities.sessions.supports_model_switch_in_session = true;
        capabilities.sessions.supports_runtime_mode_switch_in_session = true;
        capabilities.subagents = SubagentCapabilities {
            supports_subagents: true,
            exposes_subagent_thread_ids: true,
            emits_subagent_lifecycle: true,
            ..SubagentCapabilities::default()
        };
        Self {
            metadata: ProviderDriverMetadata {
                driver_kind: ANTIGRAVITY_DRIVER_KIND,
                display_name: "Antigravity",
                supports_usage: false,
                capabilities,
            },
        }
    }

    pub const fn spawn_args() -> &'static [&'static str] {
        ANTIGRAVITY_ACP_ARGS
    }

    pub const fn default_auth_method() -> &'static str {
        ANTIGRAVITY_DEFAULT_AUTH_METHOD
    }
}

impl ProviderDriver for AntigravityDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        ProviderAvailabilitySnapshot {
            driver_kind: ANTIGRAVITY_DRIVER_KIND.to_owned(),
            available: true,
            reason: None,
            models: Vec::new(),
        }
    }

    fn normalize_raw_frame(&self, raw: &Value) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        normalize_acp_frame(ANTIGRAVITY_DRIVER_KIND, raw)
            .map_err(|e| e.into_core_error(ANTIGRAVITY_DRIVER_KIND))
    }
}

pub use crate::registry_presets::{
    AcpRegistryPreset, BUILTIN_ACP_REGISTRY_PRESETS, DevReplayInstanceConfig, find_registry_preset,
    hydrate_dev_replay_instance,
};

#[derive(Debug, Clone)]
pub struct AcpRegistryDriver {
    metadata: ProviderDriverMetadata,
    presets: &'static [AcpRegistryPreset],
    dev_replay_instances: Vec<DevReplayInstanceConfig>,
}

impl Default for AcpRegistryDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl AcpRegistryDriver {
    pub fn new() -> Self {
        Self {
            metadata: ProviderDriverMetadata {
                driver_kind: ACP_REGISTRY_DRIVER_KIND,
                display_name: "ACP Registry",
                supports_usage: false,
                capabilities: base_acp_capabilities(),
            },
            presets: BUILTIN_ACP_REGISTRY_PRESETS,
            dev_replay_instances: Vec::new(),
        }
    }

    pub fn with_dev_replay_instance(mut self, instance: DevReplayInstanceConfig) -> Self {
        self.dev_replay_instances.push(instance);
        self
    }

    pub fn presets(&self) -> &'static [AcpRegistryPreset] {
        self.presets
    }

    pub fn dev_replay_instances(&self) -> &[DevReplayInstanceConfig] {
        &self.dev_replay_instances
    }

    pub fn should_use_http_mcp(&self, agent_id: &str, command_path: &str, args: &[String]) -> bool {
        find_registry_preset(agent_id).is_some_and(|p| p.uses_http_mcp_by_default)
            || prefers_http_mcp_transport(command_path, args)
    }
}

impl ProviderDriver for AcpRegistryDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        ProviderAvailabilitySnapshot {
            driver_kind: ACP_REGISTRY_DRIVER_KIND.to_owned(),
            available: true,
            reason: None,
            models: Vec::new(),
        }
    }

    fn normalize_raw_frame(&self, raw: &Value) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        if raw.get("method").and_then(Value::as_str) == Some("_session/retrying") {
            let mut extra = Map::new();
            extra.insert("retry".to_owned(), raw.get("params").cloned().unwrap_or(Value::Null));
            return Ok(vec![ProviderAdapterEvent::DiagnosticLog {
                driver: ACP_REGISTRY_DRIVER_KIND.to_owned(),
                level: DiagnosticLogLevel::Warn,
                message: "acp registry session retrying".to_owned(),
                frame: Some(raw.clone()),
                extra,
            }]);
        }
        normalize_acp_frame(ACP_REGISTRY_DRIVER_KIND, raw)
            .map_err(|e| e.into_core_error(ACP_REGISTRY_DRIVER_KIND))
    }
}

/// Returns Grok CLI argv overriding config so Supervised never inherits `--always-approve`.
pub fn grok_acp_spawn_args(runtime_mode: Option<RuntimeMode>) -> &'static [&'static str] {
    match runtime_mode {
        None => &["agent", "stdio"],
        Some(RuntimeMode::Auto) => &["--permission-mode", "auto", "agent", "stdio"],
        Some(RuntimeMode::FullAccess) => &["agent", "--always-approve", "stdio"],
        Some(RuntimeMode::ApprovalRequired | RuntimeMode::AutoAcceptEdits) => {
            &["--permission-mode", "default", "agent", "stdio"]
        }
    }
}

pub fn build_xai_interject_request(session_id: &str, text: &str, images: &[Value]) -> (&'static str, Value) {
    let mut params = Map::new();
    params.insert("sessionId".to_owned(), json!(session_id));
    params.insert("text".to_owned(), json!(text));
    if !images.is_empty() {
        params.insert("content".to_owned(), Value::Array(images.to_vec()));
    }
    (XAI_INTERJECT_METHOD, Value::Object(params))
}

/// Builds a complete JSON-RPC 2.0 `_x.ai/interject` steering request frame for Grok.
pub fn build_xai_interject_frame(
    id: impl Into<Value>,
    session_id: &str,
    text: &str,
    images: &[Value],
) -> Value {
    let (method, params) = build_xai_interject_request(session_id, text, images);
    build_jsonrpc_request(id, method, params)
}

pub fn is_xai_interject_queued(response: &Value) -> bool {
    response.pointer("/result/status").and_then(Value::as_str) == Some("queued")
}

#[derive(Debug, Clone)]
pub struct GrokDriver {
    metadata: ProviderDriverMetadata,
}

impl Default for GrokDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl GrokDriver {
    pub fn new() -> Self {
        let mut capabilities = base_acp_capabilities();
        capabilities.sessions.supports_model_switch_in_session = true;
        capabilities.threads.can_read_thread_snapshot = true;
        capabilities.threads.can_rollback_thread = false;
        capabilities.turns.supports_active_steering = true;
        capabilities.turns.active_steering_interrupts_tools = Some(false);
        capabilities.turns.supports_steering_by_interrupt_restart = false;
        capabilities.subagents = SubagentCapabilities {
            supports_subagents: true,
            exposes_subagent_thread_ids: true,
            emits_subagent_lifecycle: true,
            ..SubagentCapabilities::default()
        };
        capabilities.checkpointing.provider_can_read_conversation_snapshot = true;
        Self {
            metadata: ProviderDriverMetadata {
                driver_kind: GROK_DRIVER_KIND,
                display_name: "Grok",
                supports_usage: false,
                capabilities,
            },
        }
    }
}

impl ProviderDriver for GrokDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        ProviderAvailabilitySnapshot {
            driver_kind: GROK_DRIVER_KIND.to_owned(),
            available: true,
            reason: None,
            models: Vec::new(),
        }
    }

    fn normalize_raw_frame(&self, raw: &Value) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        let method = raw.get("method").and_then(Value::as_str);
        if let Some(m) = method
            && (XAI_EXIT_PLAN_MODE_METHODS.contains(&m) || XAI_ASK_USER_QUESTION_METHODS.contains(&m))
        {
            return Ok(vec![ProviderAdapterEvent::RuntimeRequestUpdated {
                driver: GROK_DRIVER_KIND.to_owned(),
                thread_id: None,
                runtime_request: raw.get("params").cloned().unwrap_or_else(|| raw.clone()),
                extra: Map::new(),
            }]);
        }
        normalize_acp_frame(GROK_DRIVER_KIND, raw).map_err(|e| e.into_core_error(GROK_DRIVER_KIND))
    }
}

pub fn kiro_autopilot_value(
    runtime_mode: RuntimeMode,
    has_approval_override: bool,
    has_sandbox_override: bool,
) -> &'static str {
    if runtime_mode == RuntimeMode::FullAccess && !has_approval_override && !has_sandbox_override {
        "on"
    } else {
        "off"
    }
}

pub fn kiro_compact_supported(agent_capabilities: Option<&Value>) -> bool {
    agent_capabilities
        .and_then(|c| c.pointer("/_meta/kiro/extensionMethods"))
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(KIRO_COMPACT_METHOD)))
}

pub fn build_kiro_compact_request(session_id: &str) -> (&'static str, Value) {
    (KIRO_COMPACT_METHOD, json!({ "sessionId": session_id }))
}

/// Builds a complete JSON-RPC 2.0 `_kiro/session/compact` request frame.
pub fn build_kiro_compact_frame(id: impl Into<Value>, session_id: &str) -> Value {
    let (method, params) = build_kiro_compact_request(session_id);
    build_jsonrpc_request(id, method, params)
}

/// `_session/steer` accepts text only; images cannot be sent over string steering.
pub fn build_kiro_steer_request(
    session_id: &str,
    message: &str,
    has_images: bool,
) -> Result<(&'static str, Value), AcpProviderError> {
    if has_images {
        return Err(AcpProviderError::RequestRejected {
            method: KIRO_STEER_METHOD.to_owned(),
            reason: "kiro _session/steer accepts text only and cannot carry images".to_owned(),
        });
    }
    Ok((KIRO_STEER_METHOD, json!({ "sessionId": session_id, "message": message })))
}

/// Builds a complete JSON-RPC 2.0 `_session/steer` request frame for Kiro.
pub fn build_kiro_steer_frame(
    id: impl Into<Value>,
    session_id: &str,
    message: &str,
    has_images: bool,
) -> Result<Value, AcpProviderError> {
    let (method, params) = build_kiro_steer_request(session_id, message, has_images)?;
    Ok(build_jsonrpc_request(id, method, params))
}

pub fn parse_kiro_steer_queued_id(response: &Value) -> Option<String> {
    if response.get("queued").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    response.get("messageId").and_then(Value::as_str).map(str::to_owned)
}

/// Correlates `session_info_update` carrying `_meta.kiro.kind == "steering_injected"`.
pub fn extract_kiro_steering_injected_id(update: &Value) -> Option<String> {
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("session_info_update") {
        return None;
    }
    let kiro = update.pointer("/_meta/kiro")?;
    if kiro.get("kind").and_then(Value::as_str) != Some("steering_injected") {
        return None;
    }
    kiro.get("messageId").and_then(Value::as_str).map(str::to_owned)
}

#[derive(Debug, Clone)]
pub struct KiroDriver {
    metadata: ProviderDriverMetadata,
}

impl Default for KiroDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl KiroDriver {
    pub fn new() -> Self {
        let mut capabilities = base_acp_capabilities();
        capabilities.sessions.supports_model_switch_in_session = true;
        capabilities.threads.can_fork_thread = true;
        capabilities.threads.can_fork_from_turn = true;
        capabilities.turns.supports_active_steering = true;
        capabilities.turns.active_steering_interrupts_tools = Some(false);
        capabilities.turns.active_steering_accepts_attachments = Some(false);
        capabilities.subagents.supports_subagents = true;
        capabilities.subagents.emits_subagent_lifecycle = true;
        Self {
            metadata: ProviderDriverMetadata {
                driver_kind: KIRO_DRIVER_KIND,
                display_name: "Kiro",
                supports_usage: false,
                capabilities,
            },
        }
    }

    pub const fn spawn_args() -> &'static [&'static str] {
        KIRO_ACP_ARGS
    }
}

impl ProviderDriver for KiroDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        ProviderAvailabilitySnapshot {
            driver_kind: KIRO_DRIVER_KIND.to_owned(),
            available: true,
            reason: None,
            models: Vec::new(),
        }
    }

    fn normalize_raw_frame(&self, raw: &Value) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        normalize_acp_frame(KIRO_DRIVER_KIND, raw).map_err(|e| e.into_core_error(KIRO_DRIVER_KIND))
    }
}

pub fn fx_session_meta() -> Value {
    json!({ "fx": { "profileMcpServers": true } })
}

pub fn is_cancelled_fx_command(update: &Value) -> bool {
    let Some(res) = update.get("command_result") else {
        return false;
    };
    res.get("exit_code").is_some_and(Value::is_null)
        && res.get("signal").is_some_and(Value::is_null)
        && res.get("timed_out").and_then(Value::as_bool) == Some(false)
        && res.get("termination_indeterminate").and_then(Value::as_bool) == Some(true)
}

/// Validates that fx advertises a `model` config option and returns config requests with default `effort: "medium"`.
pub fn build_fx_config_requests(
    session_id: &str,
    available_config_ids: &[String],
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Vec<(&'static str, Value)>, AcpProviderError> {
    if !available_config_ids.iter().any(|id| id == FX_MODEL_CONFIG_ID) {
        return Err(AcpProviderError::MissingConfigOption {
            driver: FX_DRIVER_KIND.to_owned(),
            config_id: FX_MODEL_CONFIG_ID.to_owned(),
        });
    }
    let mut requests = Vec::new();
    if let Some(m) = model.filter(|s| !s.is_empty() && *s != "default") {
        requests.push((
            crate::acp_wire::methods::SESSION_SET_CONFIG_OPTION,
            json!({ "sessionId": session_id, "configId": FX_MODEL_CONFIG_ID, "value": m }),
        ));
    }
    if available_config_ids.iter().any(|id| id == FX_EFFORT_CONFIG_ID) {
        let effort_value = effort.filter(|s| !s.is_empty()).unwrap_or(FX_DEFAULT_EFFORT);
        requests.push((
            crate::acp_wire::methods::SESSION_SET_CONFIG_OPTION,
            json!({ "sessionId": session_id, "configId": FX_EFFORT_CONFIG_ID, "value": effort_value }),
        ));
    }
    Ok(requests)
}

#[derive(Debug, Clone)]
pub struct FxDriver {
    metadata: ProviderDriverMetadata,
}

impl Default for FxDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl FxDriver {
    pub fn new() -> Self {
        let mut capabilities = base_acp_capabilities();
        capabilities.sessions.supports_model_switch_in_session = true;
        capabilities.threads.can_read_thread_snapshot = true;
        capabilities.checkpointing.provider_can_read_conversation_snapshot = true;
        capabilities.subagents.supports_subagents = true;
        capabilities.subagents.emits_subagent_lifecycle = true;
        Self {
            metadata: ProviderDriverMetadata {
                driver_kind: FX_DRIVER_KIND,
                display_name: "fx",
                supports_usage: false,
                capabilities,
            },
        }
    }

    pub const fn spawn_args() -> &'static [&'static str] {
        FX_ACP_ARGS
    }

    pub const fn default_effort() -> &'static str {
        FX_DEFAULT_EFFORT
    }
}

impl ProviderDriver for FxDriver {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        ProviderAvailabilitySnapshot {
            driver_kind: FX_DRIVER_KIND.to_owned(),
            available: true,
            reason: None,
            models: Vec::new(),
        }
    }

    fn normalize_raw_frame(&self, raw: &Value) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        normalize_acp_frame(FX_DRIVER_KIND, raw).map_err(|e| e.into_core_error(FX_DRIVER_KIND))
    }
}
