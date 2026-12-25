//! @layer L0
//! @purpose Pure identifiers, canonical paths, bounded buffers and L0 traits shared by every layer
//! @invariants Zero I/O and zero workspace dependencies; never imports tokio, rusqlite, axum, reqwest or std::process
//! @public-surface ThreadId, ProjectId, RunId, RpcClientId, CanonicalPath, WorkspaceRelPath, BoundedText, BoundedLru, SecretBytes, RuntimeMode, InteractionMode, OutboxLane, EventSequence, RunOrdinal, CoopErrorKind, CategorizedError, PrimitivesError
//!
//! Foundational L0 types shared across headless server and native desktop crates.

pub mod buffers;
pub mod error;
pub mod ids;
pub mod lru;
pub mod paths;
pub mod traits;

pub use crate::buffers::{BoundedText, SecretBytes, TRUNCATION_MARKER, truncate_for_transport};
pub use crate::error::{CategorizedError, CoopErrorKind, PrimitivesError};
pub use crate::ids::{
    AgentPresetId, ApprovalRequestId, AuthSessionId, BrowserProfileId, ChatAttachmentId,
    CheckpointId, CheckpointRef, CheckpointScopeId, CommandId, ComposerContextId,
    ComposerContextReferenceId, ContextHandoffId, ContextTransferId, DeviceHostId, DeviceId,
    EnvironmentId, EventId, GuestMessageId, GuestShareId, MessageId, NodeId, PlanId, PreviewTabId,
    ProjectId, ProviderInstanceId, ProviderItemId, ProviderSessionId, ProviderThreadId,
    ProviderTurnId, RawEventId, RpcClientId, RunAttemptId, RunId, RuntimeRequestId,
    ScheduledTaskId, ScheduledTaskWebhookDeliveryId, SecretProviderId, SecretRef, SessionId, TabId,
    ThreadId, TurnId, TurnItemId, UsageLimitSourceId,
};
pub use crate::lru::BoundedLru;
pub use crate::paths::{
    CanonicalPath, WorkspaceRelPath, is_windows_reserved_device_name, strip_win32_verbatim_prefix,
    to_safe_workspace_segment,
};
pub use crate::traits::{EventSequence, InteractionMode, OutboxLane, RunOrdinal, RuntimeMode};

#[cfg(test)]
mod tests {
    use super::PrimitivesError;

    #[test]
    fn error_enum_formats_its_message() {
        let error = PrimitivesError::InvalidId {
            value: String::from("thread_1"),
        };
        assert_eq!(error.to_string(), "invalid identifier: thread_1");
        assert!(format!("{error:?}").contains("InvalidId"));
    }
}
