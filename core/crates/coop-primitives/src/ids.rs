//! @layer L0
//! @purpose Strongly-typed entity identifier newtypes with trim-and-reject-blank invariants
//! @invariants Zero I/O; no implicit cross-ID conversions; every string ID is trimmed and non-empty
//! @public-surface ThreadId, ProjectId, EnvironmentId, CommandId, EventId, RunId, RpcClientId, and all domain IDs

use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::error::PrimitivesError;

macro_rules! define_string_id {
    ($($name:ident),+ $(,)?) => {
        $(
            #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
            pub struct $name(String);

            impl $name {
                pub fn new(raw: impl AsRef<str>) -> Result<Self, PrimitivesError> {
                    let trimmed = raw.as_ref().trim();
                    if trimmed.is_empty() {
                        return Err(PrimitivesError::BlankId {
                            kind: stringify!($name),
                        });
                    }
                    Ok(Self(trimmed.to_owned()))
                }

                pub fn as_str(&self) -> &str {
                    &self.0
                }

                pub fn into_inner(self) -> String {
                    self.0
                }
            }

            impl AsRef<str> for $name {
                fn as_ref(&self) -> &str {
                    &self.0
                }
            }

            impl Borrow<str> for $name {
                fn borrow(&self) -> &str {
                    &self.0
                }
            }

            impl fmt::Display for $name {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str(&self.0)
                }
            }

            impl TryFrom<String> for $name {
                type Error = PrimitivesError;

                fn try_from(value: String) -> Result<Self, Self::Error> {
                    let trimmed = value.trim();
                    if trimmed.is_empty() {
                        return Err(PrimitivesError::BlankId {
                            kind: stringify!($name),
                        });
                    }
                    if trimmed.len() == value.len() {
                        Ok(Self(value))
                    } else {
                        Ok(Self(trimmed.to_owned()))
                    }
                }
            }

            impl TryFrom<&str> for $name {
                type Error = PrimitivesError;

                fn try_from(value: &str) -> Result<Self, Self::Error> {
                    Self::new(value)
                }
            }

            impl FromStr for $name {
                type Err = PrimitivesError;

                fn from_str(s: &str) -> Result<Self, Self::Err> {
                    Self::new(s)
                }
            }

            impl From<$name> for String {
                fn from(value: $name) -> Self {
                    value.0
                }
            }

            impl Serialize for $name {
                fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                    serializer.serialize_str(&self.0)
                }
            }

            impl<'de> Deserialize<'de> for $name {
                fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                    let raw = String::deserialize(deserializer)?;
                    Self::try_from(raw).map_err(de::Error::custom)
                }
            }
        )+
    };
}

define_string_id!(
    ThreadId,
    ProjectId,
    EnvironmentId,
    CommandId,
    EventId,
    MessageId,
    TurnId,
    RunId,
    RunAttemptId,
    NodeId,
    GuestShareId,
    GuestMessageId,
    AuthSessionId,
    ProviderItemId,
    ProviderSessionId,
    ProviderThreadId,
    ProviderTurnId,
    TurnItemId,
    RuntimeRequestId,
    ScheduledTaskId,
    ScheduledTaskWebhookDeliveryId,
    SecretRef,
    SecretProviderId,
    ApprovalRequestId,
    CheckpointRef,
    CheckpointId,
    CheckpointScopeId,
    ContextHandoffId,
    ContextTransferId,
    RawEventId,
    PlanId,
    ProviderInstanceId,
    UsageLimitSourceId,
    ComposerContextId,
    ComposerContextReferenceId,
    ChatAttachmentId,
    BrowserProfileId,
    DeviceId,
    DeviceHostId,
    PreviewTabId,
    AgentPresetId,
    SessionId,
    TabId,
);

/// Strongly-typed non-negative RPC client identifier matching `baseSchemas.ts:276`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct RpcClientId(pub i64);

impl RpcClientId {
    pub const fn new(value: i64) -> Result<Self, PrimitivesError> {
        if value < 0 {
            return Err(PrimitivesError::NegativeRpcClientId { value });
        }
        Ok(Self(value))
    }

    pub const fn as_i64(self) -> i64 {
        self.0
    }
}

impl fmt::Display for RpcClientId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl TryFrom<i64> for RpcClientId {
    type Error = PrimitivesError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl<'de> Deserialize<'de> for RpcClientId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = i64::deserialize(deserializer)?;
        Self::new(value).map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! assert_string_id_behavior {
        ($($ty:ident),+ $(,)?) => {
            $(
                {
                    let trimmed = $ty::new("  abc-123  ")?;
                    assert_eq!(trimmed.as_str(), "abc-123");
                    assert_eq!(trimmed.to_string(), "abc-123");
                    let parsed: $ty = "  xyz  ".parse()?;
                    assert_eq!(parsed.as_str(), "xyz");
                    let from_string = $ty::try_from(String::from("exact"))?;
                    assert_eq!(from_string.into_inner(), "exact");
                    assert_eq!(
                        $ty::new("   \t\n "),
                        Err(PrimitivesError::BlankId { kind: stringify!($ty) })
                    );
                    assert_eq!(
                        $ty::new(""),
                        Err(PrimitivesError::BlankId { kind: stringify!($ty) })
                    );
                    let encoded = serde_json::to_string(&trimmed)?;
                    assert_eq!(encoded, "\"abc-123\"");
                    let decoded: $ty = serde_json::from_str("\"  abc-123  \"")?;
                    assert_eq!(decoded, trimmed);
                    let blank_err = serde_json::from_str::<$ty>("\"   \"");
                    assert!(blank_err.is_err());
                }
            )+
        };
    }

    #[test]
    fn every_string_id_trims_validates_and_roundtrips() -> Result<(), Box<dyn std::error::Error>> {
        assert_string_id_behavior!(
            ThreadId,
            ProjectId,
            EnvironmentId,
            CommandId,
            EventId,
            MessageId,
            TurnId,
            RunId,
            RunAttemptId,
            NodeId,
            GuestShareId,
            GuestMessageId,
            AuthSessionId,
            ProviderItemId,
            ProviderSessionId,
            ProviderThreadId,
            ProviderTurnId,
            TurnItemId,
            RuntimeRequestId,
            ScheduledTaskId,
            ScheduledTaskWebhookDeliveryId,
            SecretRef,
            SecretProviderId,
            ApprovalRequestId,
            CheckpointRef,
            CheckpointId,
            CheckpointScopeId,
            ContextHandoffId,
            ContextTransferId,
            RawEventId,
            PlanId,
            ProviderInstanceId,
            UsageLimitSourceId,
            ComposerContextId,
            ComposerContextReferenceId,
            ChatAttachmentId,
            BrowserProfileId,
            DeviceId,
            DeviceHostId,
            PreviewTabId,
            AgentPresetId,
            SessionId,
            TabId,
        );
        Ok(())
    }

    #[test]
    fn rpc_client_id_validates_non_negative_and_roundtrips() -> Result<(), Box<dyn std::error::Error>>
    {
        let zero = RpcClientId::new(0)?;
        assert_eq!(zero, RpcClientId(0));
        assert_eq!(zero.as_i64(), 0);
        assert_eq!(zero.to_string(), "0");
        assert_eq!(
            RpcClientId::new(-1),
            Err(PrimitivesError::NegativeRpcClientId { value: -1 })
        );
        let encoded = serde_json::to_string(&RpcClientId(42))?;
        assert_eq!(encoded, "42");
        let decoded: RpcClientId = serde_json::from_str("42")?;
        assert_eq!(decoded, RpcClientId(42));
        assert!(serde_json::from_str::<RpcClientId>("-5").is_err());
        Ok(())
    }
}
