//! @layer L2
//! @purpose OpenCode provider drivers (HTTP + SSE, v1 and v2) and the Pi JSONL RPC provider driver
//! @invariants Depends only on L0/L1 and `coop-provider-core`; never imports a sibling provider crate or another L2 crate
//! @public-surface RpcHttpProviderError, OpenCodeGeneration, OpenCodeProviderDriver, PiProviderDriver, OpenCodeV1LaunchSpec, OpenCode2ServerConfig, OpenCode2Client, OpenCode2Route, OpenCode2StreamEvent, PiRpcLaunchConfig, PiRpcLaunchSpec, PiRpcCodec, JsonlFramer, PiUiReply, SseDecoder, SseFrame

pub mod opencode_driver;
pub mod opencode_v1;
pub mod opencode_v1_protocol;
pub mod opencode_v2;
pub mod opencode_v2_events;
pub mod opencode_v2_payloads;
pub mod pi_driver;
pub mod pi_rpc;
pub mod sse;

pub use crate::opencode_driver::{
    OPENCODE_DRIVER_KIND, OpenCodeGeneration, OpenCodeProviderDriver, opencode_capabilities,
    select_opencode_generation,
};
pub use crate::opencode_v1::{
    OPENCODE_CONFIG_CONTENT_ENV, OPENCODE_NATIVE_FILE_PART_MAX_BYTES, OPENCODE_SERVER_PASSWORD_ENV,
    OPENCODE_V1_DEFAULT_HOSTNAME, OPENCODE_V1_DEFAULT_TIMEOUT, OpenCodeQuestionDescriptor,
    OpenCodeV1LaunchSpec, OpenCodeV1Route, OpenCodeV1StreamState, ParsedOpenCodeModelSlug,
    basic_auth_header, build_opencode_v1_file_parts, build_opencode_v1_launch,
    build_opencode_v1_mcp_add_body, build_opencode_v1_prompt_async_body,
    build_opencode_v1_prompt_parts, classify_startup_exit, is_opencode_v1_native_file_mime,
    normalize_v1_event, normalize_v1_event_with_state, open_code_question_id,
    parse_open_code_model_slug, parse_server_url_from_output, parse_v1_sse_envelope,
    resolve_opencode_v1_password, to_permission_reply, to_question_answers, v1_routes,
    wait_for_server_ready,
};
pub use crate::opencode_v2::{
    OPENCODE_LEGACY_PASSWORD_ENV, OPENCODE_PASSWORD_ENV, OPENCODE_V2_EXECUTION_ENDS,
    OPENCODE_V2_INFO_TIMEOUT, OPENCODE_V2_SILENT_STREAM_MESSAGE,
    OPENCODE_V2_SILENT_STREAM_TIMEOUT, OPENCODE_V2_SUBSCRIPTION_TIMEOUT, OpenCode2Client,
    OpenCode2Event, OpenCode2Route, OpenCode2ServerConfig, OpenCode2StreamEvent,
    await_sse_with_liveness, basic_auth_header_v2, build_v2_server_env, decode_v2_sse_event,
    encode_opencode2_password, extra_routes, generate_opencode2_password, routes,
};
pub use crate::opencode_v2_events::normalize_v2_event;
pub use crate::opencode_v2_payloads::{
    OPENCODE_V2_MAX_IMAGE_BYTES, build_v2_form_cancel_body, build_v2_form_reply_body,
    build_v2_mcp_put_body, build_v2_prompt_body, build_v2_prompt_files, build_v2_revert_stage_body,
    is_opencode_v2_native_image_mime, session_mcp_server_name,
};
pub use crate::pi_driver::{PiProviderDriver, PiStreamState, normalize_pi_event, pi_capabilities};
pub use crate::pi_rpc::{
    COOP_CODE_MCP_BEARER_ENV, COOP_CODE_MCP_URL_ENV, COOP_CODE_PI_MCP_EXTENSION_PATH_ENV,
    COOP_CODE_PI_RUNTIME_MODE_ENV, DEFAULT_MAX_PI_RECORD_CHARS, DEFAULT_PI_REQUEST_TIMEOUT,
    FramerOutput, JsonlFramer, PI_DRIVER_KIND, PI_ERROR_DETAIL_MAX_CHARS, PiInboundOutcome,
    PiMcpSessionConfig, PiRpcCodec, PiRpcLaunchConfig, PiRpcLaunchSpec, PiUiReply,
    build_extension_ui_response, build_extension_ui_response_for_request, build_pi_compact_fields,
    build_pi_compact_request, build_pi_fork_request, build_pi_get_entries_request,
    build_pi_rpc_launch, extract_pi_session_file, is_pi_fork_cancelled, summarize_pi_error,
};
pub use crate::sse::{
    SseDecoder, SseFrame, encode_basic_auth, path_to_file_url, percent_encode_segment,
};

/// Errors produced by the OpenCode and Pi provider drivers.
#[derive(Debug, thiserror::Error)]
pub enum RpcHttpProviderError {
    #[error("rpc transport `{endpoint}` failed: {reason}")]
    Transport { endpoint: String, reason: String },
    #[error("rpc endpoint `{endpoint}` rejected the credentials")]
    Unauthorized { endpoint: String },
    #[error("rpc frame from `{endpoint}` is malformed: {reason}")]
    MalformedFrame { endpoint: String, reason: String },
}

#[cfg(test)]
mod tests;