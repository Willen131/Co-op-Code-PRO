//! Bootstrap input and stdout control frames for desktop and headless clients.
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapEnvelope {
    pub mode: String,
    /// Absent on older clients which expect serverReady as their first stdout frame.
    #[serde(default)]
    pub startup_progress: bool,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_lease: Option<String>,
    #[serde(default)]
    pub no_browser: bool,
    pub port: u16,
    #[serde(default)]
    pub allow_port_fallback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_assets_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coop_home: Option<PathBuf>,
    pub host: String,
    pub desktop_bootstrap_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_bootstrap_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_readiness_secret: Option<String>,
    #[serde(default)]
    pub desktop_mobile_access: bool,
    #[serde(default)]
    pub tailscale_serve_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_serve_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_monitor_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp_traces_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp_metrics_url: Option<String>,
}

impl BootstrapEnvelope {
    pub fn parse_ndjson_line(line: &str) -> Result<Self, String> {
        let trimmed = line.trim_start_matches('\u{feff}').trim();
        if trimmed.is_empty() {
            return Err(String::from("bootstrap descriptor line is empty"));
        }
        serde_json::from_str(trimmed)
            .map_err(|err| format!("invalid bootstrap descriptor JSON: {err}"))
    }

    pub fn effective_readiness_secret(&self) -> Option<&str> {
        self.desktop_readiness_secret
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                self.desktop_bootstrap_secret
                    .as_deref()
                    .filter(|s| !s.is_empty())
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ControlFrame {
    StartupProgress {
        pid: u32,
        seq: u64,
        stage: String,
        heavy: bool,
    },
    ServerReady {
        port: u16,
        host: String,
        #[serde(rename = "environmentId")]
        environment_id: String,
        mode: String,
    },
    Heartbeat {
        pid: u32,
        port: u16,
        #[serde(rename = "seq")]
        seq: u64,
        #[serde(rename = "activeSessions")]
        active_sessions: usize,
        #[serde(rename = "tsUnixSecs")]
        ts_unix_secs: u64,
    },
    Shutdown {
        pid: u32,
        reason: String,
    },
}

impl ControlFrame {
    pub fn encode_ndjson(&self) -> Result<String, String> {
        serde_json::to_string(self)
            .map(|s| format!("{s}\n"))
            .map_err(|err| format!("encode control frame failed: {err}"))
    }
}
