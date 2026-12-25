//! @layer L2
//! @purpose Thread and shell projection state models (schema version 2)
//! @invariants Zero I/O; preserves sticky projection fields and exact V2 wire structure
//! @public-surface SCHEMA_VERSION, ThreadProjection, ThreadRecord, ThreadLineage, ShellProjection, ProjectedTurnItem

use coop_primitives::{EventSequence, InteractionMode, RuntimeMode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::indexes::ProjectionIndexes;

pub const SCHEMA_VERSION: u32 = 2;
pub const ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION: u32 = SCHEMA_VERSION;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLineage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relationship_to_parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_thread_id: Option<String>,
    #[serde(default)]
    pub side_chat: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub runtime_mode: RuntimeMode,
    #[serde(default)]
    pub interaction_mode: InteractionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_provider_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<Value>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub lineage: ThreadLineage,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_order_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_order_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_settle_disabled_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_visited_at: Option<String>,
    #[serde(default)]
    pub unread: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_share: Option<Value>,
    #[serde(default)]
    pub pull_requests: Vec<Value>,
    #[serde(default)]
    pub issues: Vec<Value>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
}

impl ThreadRecord {
    pub fn empty(thread_id: impl Into<String>) -> Self {
        Self {
            id: thread_id.into(),
            project_id: None,
            title: String::new(),
            runtime_mode: RuntimeMode::default(),
            interaction_mode: InteractionMode::default(),
            provider_instance_id: None,
            active_provider_thread_id: None,
            model_selection: None,
            tags: Vec::new(),
            lineage: ThreadLineage::default(),
            created_at: String::new(),
            updated_at: String::new(),
            archived_at: None,
            deleted_at: None,
            settled_at: None,
            snoozed_until: None,
            pinned_at: None,
            pin_order_key: None,
            active_order_key: None,
            auto_settle_disabled_at: None,
            last_visited_at: None,
            unread: false,
            guest_share: None,
            pull_requests: Vec::new(),
            issues: Vec::new(),
            extra: Map::new(),
        }
    }

    pub fn is_read_only(&self) -> bool {
        self.tags
            .iter()
            .any(|t| t == "coop:read-only" || t == "read-only")
    }

    pub fn to_wire_value(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or_else(|_| Value::Object(Map::new()));
        if let Some(obj) = value.as_object_mut() {
            obj.remove("extra");
            for (k, v) in &self.extra {
                obj.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        value
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedTurnItem {
    pub position: usize,
    pub visibility: String,
    pub source_thread_id: String,
    pub source_item_id: String,
    pub item: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadProjection {
    pub schema_version: u32,
    pub exists: bool,
    pub thread: ThreadRecord,
    pub messages: Vec<Value>,
    pub runs: Vec<Value>,
    pub run_attempts: Vec<Value>,
    pub nodes: Vec<Value>,
    pub provider_sessions: Vec<Value>,
    pub provider_threads: Vec<Value>,
    pub provider_turns: Vec<Value>,
    pub turn_items: Vec<Value>,
    pub visible_turn_items: Vec<ProjectedTurnItem>,
    pub checkpoints: Vec<Value>,
    pub checkpoint_scopes: Vec<Value>,
    pub runtime_requests: Vec<Value>,
    pub subagents: Vec<Value>,
    pub plans: Vec<Value>,
    pub context_handoffs: Vec<Value>,
    pub context_transfers: Vec<Value>,
    #[serde(skip)]
    pub(super) indexes: ProjectionIndexes,
    pub last_sequence: EventSequence,
    #[serde(default)]
    pub updated_at: String,
}

impl ThreadProjection {
    pub fn empty(thread_id: impl Into<String>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            exists: false,
            thread: ThreadRecord::empty(thread_id),
            messages: Vec::new(),
            runs: Vec::new(),
            run_attempts: Vec::new(),
            nodes: Vec::new(),
            provider_sessions: Vec::new(),
            provider_threads: Vec::new(),
            provider_turns: Vec::new(),
            turn_items: Vec::new(),
            visible_turn_items: Vec::new(),
            checkpoints: Vec::new(),
            checkpoint_scopes: Vec::new(),
            runtime_requests: Vec::new(),
            subagents: Vec::new(),
            plans: Vec::new(),
            context_handoffs: Vec::new(),
            context_transfers: Vec::new(),
            indexes: ProjectionIndexes::default(),
            last_sequence: EventSequence(0),
            updated_at: String::new(),
        }
    }

    /// Call after editing row IDs or reordering public vectors outside the reducer.
    pub fn invalidate_indexes(&mut self) {
        self.indexes = ProjectionIndexes::default();
    }

    pub fn active_run(&self) -> Option<&Value> {
        self.runs.iter().rev().find(|run| {
            run.get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| matches!(s, "pending" | "starting" | "running" | "waiting" | "preparing"))
        })
    }

    pub fn next_run_ordinal(&self) -> i64 {
        self.runs
            .iter()
            .filter_map(|r| r.get("ordinal").and_then(Value::as_i64))
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OlderSettledSummary {
    pub before: Option<String>,
    pub as_of_sequence: u64,
    pub total_count: usize,
    pub counts_by_project: std::collections::BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellProjection {
    pub as_of_sequence: u64,
    pub projects: Vec<Value>,
    pub threads: Vec<Value>,
    pub archived_threads: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_settled: Option<OlderSettledSummary>,
}
