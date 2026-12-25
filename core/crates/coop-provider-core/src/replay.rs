//! @layer L2
//! @purpose Deterministic provider replay transcript codec, wildcard frame matcher, and driver replay runner
//! @invariants Zero I/O and zero unwrap/expect; supports `<workspace>` materialization and `<any>` wildcard matching
//! @public-surface ReplayTranscript, ReplayEntry, ReplayExitStatus, parse_replay_ndjson, frame_matches, materialize_workspace_placeholder, materialize_replay_transcript_workspace, run_driver_replay

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::driver::ProviderDriver;
use crate::error::ProviderCoreError;
use crate::events::ProviderAdapterEvent;

pub const WORKSPACE_PLACEHOLDER: &str = "<workspace>";
pub const ANY_PLACEHOLDER: &str = "<any>";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayExitStatus {
    Success,
    Error,
    Cancelled,
}

impl ReplayExitStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
        }
    }
}

/// NDJSON replay entry matching `ProviderReplayNdjsonRecord`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReplayEntry {
    TranscriptStart {
        provider: String,
        protocol: String,
        version: String,
        scenario: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Map<String, Value>>,
    },
    ExpectOutbound {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        frame: Value,
    },
    EmitInbound {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        frame: Value,
        #[serde(rename = "afterMs", default, skip_serializing_if = "Option::is_none")]
        after_ms: Option<u64>,
    },
    RuntimeExit {
        status: ReplayExitStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Value>,
    },
}

/// Decoded provider replay transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayTranscript {
    pub provider: String,
    pub protocol: String,
    pub version: String,
    pub scenario: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    pub entries: Vec<ReplayEntry>,
}

fn require_non_blank(field: &str, value: String, line_number: usize) -> Result<String, ProviderCoreError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ProviderCoreError::ReplayParse {
            line_number,
            reason: format!("header field `{field}` must not be blank"),
        });
    }
    Ok(trimmed.to_owned())
}

struct TranscriptHeader {
    provider: String,
    protocol: String,
    version: String,
    scenario: String,
    metadata: Option<Map<String, Value>>,
}

/// Parses an NDJSON provider replay transcript whose first non-empty record is `transcript_start`.
pub fn parse_replay_ndjson(ndjson: &str) -> Result<ReplayTranscript, ProviderCoreError> {
    let mut header: Option<TranscriptHeader> = None;
    let mut entries = Vec::new();
    let mut non_empty_count = 0usize;

    for (idx, raw_line) in ndjson.lines().enumerate() {
        let line_number = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        non_empty_count += 1;
        let entry: ReplayEntry =
            serde_json::from_str(trimmed).map_err(|err| ProviderCoreError::ReplayParse {
                line_number,
                reason: err.to_string(),
            })?;
        match entry {
            ReplayEntry::TranscriptStart {
                provider,
                protocol,
                version,
                scenario,
                metadata,
            } => {
                if header.is_some() {
                    return Err(ProviderCoreError::ReplayParse {
                        line_number,
                        reason: String::from("duplicate transcript_start header"),
                    });
                }
                header = Some(TranscriptHeader {
                    provider: require_non_blank("provider", provider, line_number)?,
                    protocol: require_non_blank("protocol", protocol, line_number)?,
                    version: require_non_blank("version", version, line_number)?,
                    scenario: require_non_blank("scenario", scenario, line_number)?,
                    metadata,
                });
            }
            other => {
                if header.is_none() {
                    return Err(ProviderCoreError::ReplayMissingHeader);
                }
                entries.push(other);
            }
        }
    }

    if non_empty_count == 0 {
        return Err(ProviderCoreError::ReplayEmpty);
    }
    let Some(TranscriptHeader {
        provider,
        protocol,
        version,
        scenario,
        metadata,
    }) = header
    else {
        return Err(ProviderCoreError::ReplayMissingHeader);
    };
    Ok(ReplayTranscript {
        provider,
        protocol,
        version,
        scenario,
        metadata,
        entries,
    })
}

/// Recursively replaces `<workspace>` placeholders in JSON strings with `workspace`.
pub fn materialize_workspace_placeholder(value: &Value, workspace: &str) -> Value {
    match value {
        Value::String(text) if text.contains(WORKSPACE_PLACEHOLDER) => {
            Value::String(text.replace(WORKSPACE_PLACEHOLDER, workspace))
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| materialize_workspace_placeholder(item, workspace))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), materialize_workspace_placeholder(v, workspace)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Materializes `<workspace>` placeholders across all `ExpectOutbound` frames in `transcript`.
pub fn materialize_replay_transcript_workspace(
    transcript: &ReplayTranscript,
    workspace: &str,
) -> ReplayTranscript {
    let entries = transcript
        .entries
        .iter()
        .map(|entry| match entry {
            ReplayEntry::ExpectOutbound { label, frame } => ReplayEntry::ExpectOutbound {
                label: label.clone(),
                frame: materialize_workspace_placeholder(frame, workspace),
            },
            other => other.clone(),
        })
        .collect();
    ReplayTranscript {
        provider: transcript.provider.clone(),
        protocol: transcript.protocol.clone(),
        version: transcript.version.clone(),
        scenario: transcript.scenario.clone(),
        metadata: transcript.metadata.clone(),
        entries,
    }
}

/// Compares an expected replay frame against an actual JSON frame, supporting `<any>` wildcards
/// (matching any JSON value) and `<workspace>` substitution when `workspace` is supplied.
pub fn frame_matches(expected: &Value, actual: &Value, workspace: Option<&str>) -> bool {
    if expected.as_str() == Some(ANY_PLACEHOLDER) {
        return true;
    }
    match (expected, actual) {
        (Value::String(exp), Value::String(act)) => match workspace {
            Some(ws) if exp.contains(WORKSPACE_PLACEHOLDER) => {
                exp.replace(WORKSPACE_PLACEHOLDER, ws) == *act
            }
            _ => exp == act,
        },
        (Value::Array(exp), Value::Array(act)) => {
            exp.len() == act.len()
                && exp
                    .iter()
                    .zip(act.iter())
                    .all(|(e, a)| frame_matches(e, a, workspace))
        }
        (Value::Object(exp), Value::Object(act)) => {
            exp.len() == act.len()
                && exp
                    .iter()
                    .all(|(k, e)| act.get(k).is_some_and(|a| frame_matches(e, a, workspace)))
        }
        _ => expected == actual,
    }
}

/// Feeds every `EmitInbound` frame in `transcript` through `driver.normalize_raw_frame` in order.
pub fn run_driver_replay(
    driver: &dyn ProviderDriver,
    transcript: &ReplayTranscript,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let mut emitted = Vec::new();
    for entry in &transcript.entries {
        match entry {
            ReplayEntry::EmitInbound { frame, .. } => {
                let mut events = driver.normalize_raw_frame(frame)?;
                emitted.append(&mut events);
            }
            ReplayEntry::RuntimeExit { status, error } => {
                if *status == ReplayExitStatus::Error {
                    let reason = error
                        .as_ref()
                        .and_then(|v| {
                            v.as_str()
                                .map(ToOwned::to_owned)
                                .or_else(|| serde_json::to_string(v).ok())
                        })
                        .unwrap_or_else(|| String::from("runtime exited with error"));
                    return Err(ProviderCoreError::ReplayRuntimeExit {
                        status: status.as_str().to_owned(),
                        reason,
                    });
                }
                break;
            }
            ReplayEntry::ExpectOutbound { .. } | ReplayEntry::TranscriptStart { .. } => {}
        }
    }
    Ok(emitted)
}

/// Verifies `ExpectOutbound` frames against `outbound_frames` (with `<any>` / `<workspace>` matching)
/// while replaying all `EmitInbound` frames through `driver`.
pub fn run_driver_replay_with_outbound(
    driver: &dyn ProviderDriver,
    transcript: &ReplayTranscript,
    outbound_frames: &[Value],
    workspace: Option<&str>,
) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
    let mut outbound_cursor = 0usize;
    let mut emitted = Vec::new();
    for (index, entry) in transcript.entries.iter().enumerate() {
        match entry {
            ReplayEntry::ExpectOutbound { label, frame } => {
                let Some(actual) = outbound_frames.get(outbound_cursor) else {
                    return Err(ProviderCoreError::ReplayMismatch {
                        index,
                        reason: format!(
                            "missing outbound frame #{outbound_cursor} (label: {})",
                            label.as_deref().unwrap_or("none")
                        ),
                    });
                };
                if !frame_matches(frame, actual, workspace) {
                    return Err(ProviderCoreError::ReplayMismatch {
                        index,
                        reason: format!(
                            "outbound frame #{outbound_cursor} did not match expected pattern (label: {})",
                            label.as_deref().unwrap_or("none")
                        ),
                    });
                }
                outbound_cursor += 1;
            }
            ReplayEntry::EmitInbound { frame, .. } => {
                let mut events = driver.normalize_raw_frame(frame)?;
                emitted.append(&mut events);
            }
            ReplayEntry::RuntimeExit { status, error } => {
                if *status == ReplayExitStatus::Error {
                    let reason = error
                        .as_ref()
                        .and_then(|v| {
                            v.as_str()
                                .map(ToOwned::to_owned)
                                .or_else(|| serde_json::to_string(v).ok())
                        })
                        .unwrap_or_else(|| String::from("runtime exited with error"));
                    return Err(ProviderCoreError::ReplayRuntimeExit {
                        status: status.as_str().to_owned(),
                        reason,
                    });
                }
                break;
            }
            ReplayEntry::TranscriptStart { .. } => {}
        }
    }
    Ok(emitted)
}
