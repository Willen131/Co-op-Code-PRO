//! @layer L2
//! @purpose Frozen canonical provider driver trait and request/metadata/availability contracts
//! @invariants Zero I/O; sibling `coop-provider-*` crates implement `ProviderDriver` against these exact signatures
//! @public-surface ResolvedAttachment, ProviderTurnRequest, ProviderDriverMetadata, ProviderAvailabilitySnapshot, ProviderDriver

use std::path::PathBuf;

use coop_primitives::{InteractionMode, RuntimeMode, ThreadId, TurnId};
use serde::{Deserialize, Serialize};

use crate::error::ProviderCoreError;
use crate::events::{ProviderAdapterEvent, ProviderCapabilities};

pub const RESOLVED_ATTACHMENTS_OPTION_KEY: &str = "coopResolvedAttachments";

/// Claimed attachment metadata resolved on disk for multi-modal provider drivers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAttachment {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub mime_type: String,
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extracted_text_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Canonical provider turn execution request shared across all driver adapters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTurnRequest {
    pub thread_id: ThreadId,
    pub turn_id: TurnId,
    pub model: String,
    pub prompt: String,
    pub cwd: Option<PathBuf>,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
    pub read_only: bool,
    pub mcp_endpoint: Option<String>,
    pub mcp_auth_token: Option<String>,
    pub options: serde_json::Map<String, serde_json::Value>,
}

impl ProviderTurnRequest {
    pub fn resolved_attachments(&self) -> Vec<ResolvedAttachment> {
        self.options
            .get(RESOLVED_ATTACHMENTS_OPTION_KEY)
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub fn set_resolved_attachments(&mut self, attachments: &[ResolvedAttachment]) {
        if attachments.is_empty() {
            self.options.remove(RESOLVED_ATTACHMENTS_OPTION_KEY);
        } else if let Ok(value) = serde_json::to_value(attachments) {
            self.options
                .insert(RESOLVED_ATTACHMENTS_OPTION_KEY.to_owned(), value);
        }
    }
}

/// Static identity and capability metadata advertised by a `ProviderDriver`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDriverMetadata {
    pub driver_kind: &'static str,
    pub display_name: &'static str,
    pub supports_usage: bool,
    pub capabilities: ProviderCapabilities,
}

/// Point-in-time availability probe result returned by a `ProviderDriver`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAvailabilitySnapshot {
    pub driver_kind: String,
    pub available: bool,
    pub reason: Option<String>,
    pub models: Vec<String>,
}

/// Core adapter trait implemented by every `coop-provider-*` driver crate.
pub trait ProviderDriver: Send + Sync {
    fn metadata(&self) -> &ProviderDriverMetadata;
    fn probe_availability(&self) -> ProviderAvailabilitySnapshot;
    fn normalize_raw_frame(
        &self,
        raw: &serde_json::Value,
    ) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError>;
}
