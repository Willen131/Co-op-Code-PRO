use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::generated::{DOMAIN_EVENT_TYPES, INTERNAL_COMMAND_TYPES, PUBLIC_COMMAND_TYPES};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventBase {
    pub id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_event_id: Option<String>,
    pub occurred_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnknownDomainEventPayload {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

/// Forward-compatible `OrchestrationV2DomainEvent` preserving all known and unknown event types.
#[derive(Debug, Clone, PartialEq)]
pub struct OrchestrationDomainEvent {
    pub base: EventBase,
    pub event_type: String,
    pub payload: Value,
}

impl OrchestrationDomainEvent {
    pub fn is_known_type(&self) -> bool {
        DOMAIN_EVENT_TYPES.contains(&self.event_type.as_str())
    }
}

impl Serialize for OrchestrationDomainEvent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = match serde_json::to_value(&self.base) {
            Ok(Value::Object(m)) => m,
            Ok(_) => Map::new(),
            Err(err) => return Err(serde::ser::Error::custom(err)),
        };
        map.insert(String::from("type"), Value::String(self.event_type.clone()));
        map.insert(String::from("payload"), self.payload.clone());
        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for OrchestrationDomainEvent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut map = Map::<String, Value>::deserialize(deserializer)?;
        let Some(event_type) = map.remove("type").and_then(|v| match v {
            Value::String(s) => Some(s),
            _ => None,
        }) else {
            return Err(serde::de::Error::missing_field("type"));
        };
        let payload = map.remove("payload").unwrap_or(Value::Null);
        let base: EventBase = serde_json::from_value(Value::Object(map))
            .map_err(serde::de::Error::custom)?;
        Ok(Self { base, event_type, payload })
    }
}

/// Represents any of the 77 `OrchestrationV2ServerCommand` variants (59 public + 18 internal).
#[derive(Debug, Clone, PartialEq)]
pub struct OrchestrationCommand {
    pub command_type: String,
    pub fields: Map<String, Value>,
}

impl OrchestrationCommand {
    pub fn is_public_ws_command(&self) -> bool {
        is_public_ws_command(&self.command_type)
    }

    pub fn is_internal_command(&self) -> bool {
        INTERNAL_COMMAND_TYPES.contains(&self.command_type.as_str())
    }
}

pub fn is_public_ws_command(command_type: &str) -> bool {
    PUBLIC_COMMAND_TYPES.contains(&command_type)
}

pub fn is_known_server_command(command_type: &str) -> bool {
    PUBLIC_COMMAND_TYPES.contains(&command_type) || INTERNAL_COMMAND_TYPES.contains(&command_type)
}

impl Serialize for OrchestrationCommand {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = self.fields.clone();
        map.insert(String::from("type"), Value::String(self.command_type.clone()));
        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for OrchestrationCommand {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut map = Map::<String, Value>::deserialize(deserializer)?;
        let Some(command_type) = map.remove("type").and_then(|v| match v {
            Value::String(s) => Some(s),
            _ => None,
        }) else {
            return Err(serde::de::Error::missing_field("type"));
        };
        Ok(Self { command_type, fields: map })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShellThreadLocation {
    Active,
    Archive,
}

/// All 7 `OrchestrationV2ShellStreamItem` wire variants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ShellStreamItem {
    #[serde(rename = "synchronized")]
    Synchronized,
    #[serde(rename = "snapshot-required")]
    SnapshotRequired,
    #[serde(rename = "snapshot")]
    Snapshot {
        snapshot: Value,
        #[serde(
            rename = "resolvedRepositoryIdentityRoots",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        resolved_repository_identity_roots: Option<Vec<String>>,
    },
    #[serde(rename = "project.updated")]
    ProjectUpdated { sequence: u64, project: Value },
    #[serde(rename = "project.removed")]
    ProjectRemoved {
        sequence: u64,
        #[serde(rename = "projectId")]
        project_id: String,
    },
    #[serde(rename = "thread.updated")]
    ThreadUpdated {
        sequence: u64,
        location: ShellThreadLocation,
        thread: Value,
    },
    #[serde(rename = "thread.removed")]
    ThreadRemoved {
        sequence: u64,
        location: ShellThreadLocation,
        #[serde(rename = "threadId")]
        thread_id: String,
    },
}

/// `OrchestrationV2ThreadStreamItem` wire union (`kind: "text-delta"` intentionally omitted).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ThreadStreamItem {
    #[serde(rename = "synchronized")]
    Synchronized,
    #[serde(rename = "snapshot")]
    Snapshot {
        #[serde(rename = "snapshotSequence")]
        snapshot_sequence: u64,
        projection: Value,
        #[serde(rename = "historyCursor", default, skip_serializing_if = "Option::is_none")]
        history_cursor: Option<String>,
        #[serde(rename = "hasMoreHistory", default, skip_serializing_if = "Option::is_none")]
        has_more_history: Option<bool>,
        #[serde(
            rename = "latestLocalTurnOrdinal",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        latest_local_turn_ordinal: Option<u64>,
        #[serde(
            rename = "turnItemsOmitLocalVisible",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        turn_items_omit_local_visible: Option<bool>,
    },
    #[serde(rename = "event")]
    Event {
        sequence: u64,
        event: OrchestrationDomainEvent,
    },
    #[serde(rename = "unknown-event")]
    UnknownEvent {
        sequence: u64,
        #[serde(rename = "eventType")]
        event_type: String,
    },
}
