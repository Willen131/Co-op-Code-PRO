//! @layer L0
//! @purpose Generated wire contracts, RPC envelopes, IPC and HTTP schemas for every transport
//! @invariants Depends on coop-primitives only; no I/O, runtime, OS or FFI coupling
//! @public-surface RpcClientFrame, RpcServerFrame, EffectExit, EffectOption, FramePartJoiner, TurnItem, OrchestrationCommand, OrchestrationDomainEvent, ShellStreamItem, ThreadStreamItem, MobileFileRequest, ContractsError

pub mod generated;
pub mod id_table;
pub mod mobile_http;
pub mod orchestration;
pub mod orchestration_items;
pub mod rpc_envelope;
pub mod wire_transforms;

pub use id_table::{
    decode_with_id_table, encode_with_id_table, expand_record_ids, intern_record_ids,
};
pub use mobile_http::{
    MOBILE_ACCESS_CONTROL_PATH, MOBILE_ACCESS_SUBJECT, MOBILE_DELEGATION_PATH,
    MOBILE_FILES_PATH, MOBILE_FILE_CHUNK_MAX_BYTES, MOBILE_FILE_CHUNK_MIN_BYTES,
    MobileFileEntries, MobileFileEntry, MobileFileMode, MobileFileRequest, MobileLocatedFile,
};
pub use orchestration::{
    EventBase, OrchestrationCommand, OrchestrationDomainEvent, ShellStreamItem,
    ShellThreadLocation, ThreadStreamItem, UnknownDomainEventPayload, is_known_server_command,
    is_public_ws_command,
};
pub use orchestration_items::{DedupedMarkers, TurnItem};
pub use rpc_envelope::{
    EffectCause, EffectExit, EffectFailureReason, RpcClientFrame, RpcServerFrame,
    SOCKET_HEARTBEAT_FRAME,
};
pub use wire_transforms::{
    EffectOption, FramePartJoiner, SOCKET_FRAME_PARTS_QUERY_PARAM, SOCKET_FRAME_PART_BYTES,
    SOCKET_FRAME_PART_PREFIX, deserialize_forward_compatible_vec, split_socket_frame_parts,
};

#[derive(Debug, thiserror::Error)]
pub enum ContractsError {
    #[error("malformed wire frame: {reason}")]
    MalformedFrame { reason: String },
    #[error("id table index {index} out of bounds for table of length {table_len}")]
    IdTableOutOfBounds { index: String, table_len: usize },
    #[error("invalid mobile file request: {reason}")]
    InvalidMobileFileRequest { reason: String },
    #[error("unknown orchestration command: {command_type}")]
    UnknownCommand { command_type: String },
    #[error("json codec error: {0}")]
    Json(#[from] serde_json::Error),
}
