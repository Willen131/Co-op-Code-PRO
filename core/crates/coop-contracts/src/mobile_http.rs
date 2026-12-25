use serde::{Deserialize, Serialize};

use crate::ContractsError;

pub const MOBILE_ACCESS_CONTROL_PATH: &str = "/api/desktop/mobile-access";
pub const MOBILE_ACCESS_SUBJECT: &str = "mobile-access";
pub const MOBILE_FILES_PATH: &str = "/api/mobile/files";
pub const MOBILE_DELEGATION_PATH: &str = "/api/mobile/api-delegation";
pub const MOBILE_FILE_CHUNK_MIN_BYTES: u32 = 1;
pub const MOBILE_FILE_CHUNK_MAX_BYTES: u32 = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MobileFileMode {
    Project,
    Folders,
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileLocatedFile {
    pub root: String,
    pub path: String,
    pub directory: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileFileEntry {
    pub name: String,
    pub directory: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileFileEntries {
    pub entries: Vec<MobileFileEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum MobileFileRequest {
    Roots {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Locate {
        path: String,
    },
    List {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Read {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Stat {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Chunk {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        offset: u64,
        length: u32,
        revision: String,
    },
}

impl MobileFileRequest {
    pub fn validate(&self) -> Result<(), ContractsError> {
        match self {
            Self::Locate { path } if path.is_empty() => {
                Err(ContractsError::InvalidMobileFileRequest {
                    reason: String::from("locate path must not be empty"),
                })
            }
            Self::Chunk { length, revision, .. } => {
                if !(MOBILE_FILE_CHUNK_MIN_BYTES..=MOBILE_FILE_CHUNK_MAX_BYTES).contains(length) {
                    return Err(ContractsError::InvalidMobileFileRequest {
                        reason: format!(
                            "chunk length must be within {MOBILE_FILE_CHUNK_MIN_BYTES}..={MOBILE_FILE_CHUNK_MAX_BYTES}, got {length}"
                        ),
                    });
                }
                if revision.is_empty() {
                    return Err(ContractsError::InvalidMobileFileRequest {
                        reason: String::from("chunk revision must not be empty"),
                    });
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}
