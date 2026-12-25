//! @layer L2
//! @purpose Built-in ACP registry preset catalog (7 presets) and `devReplay` instance hydration
//! @invariants Zero I/O; zero unwrap/expect
//! @public-surface AcpRegistryPreset, BUILTIN_ACP_REGISTRY_PRESETS, find_registry_preset, DevReplayInstanceConfig, hydrate_dev_replay_instance

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcpRegistryPreset {
    pub preset_id: &'static str,
    pub agent_id: &'static str,
    pub display_name: &'static str,
    pub uses_http_mcp_by_default: bool,
    pub supports_elicitation_form: bool,
    pub supports_subagent_routing: bool,
}

/// The 7 built-in ACP registry presets hydrated under `AcpRegistryDriver`.
pub const BUILTIN_ACP_REGISTRY_PRESETS: &[AcpRegistryPreset] = &[
    AcpRegistryPreset {
        preset_id: "claudeAcp",
        agent_id: "claude-acp",
        display_name: "Claude ACP",
        uses_http_mcp_by_default: false,
        supports_elicitation_form: false,
        supports_subagent_routing: true,
    },
    AcpRegistryPreset {
        preset_id: "copilotAcp",
        agent_id: "github-copilot-cli",
        display_name: "GitHub Copilot CLI",
        uses_http_mcp_by_default: true,
        supports_elicitation_form: false,
        supports_subagent_routing: true,
    },
    AcpRegistryPreset {
        preset_id: "devinAcp",
        agent_id: "devin",
        display_name: "Devin ACP",
        uses_http_mcp_by_default: false,
        supports_elicitation_form: false,
        supports_subagent_routing: true,
    },
    AcpRegistryPreset {
        preset_id: "droidAcp",
        agent_id: "factory-droid",
        display_name: "Factory Droid",
        uses_http_mcp_by_default: false,
        supports_elicitation_form: true,
        supports_subagent_routing: false,
    },
    AcpRegistryPreset {
        preset_id: "kimiAcp",
        agent_id: "kimi-code",
        display_name: "Kimi Code",
        uses_http_mcp_by_default: false,
        supports_elicitation_form: false,
        supports_subagent_routing: false,
    },
    AcpRegistryPreset {
        preset_id: "ompAcp",
        agent_id: "omp",
        display_name: "OMP ACP",
        uses_http_mcp_by_default: false,
        supports_elicitation_form: true,
        supports_subagent_routing: false,
    },
    AcpRegistryPreset {
        preset_id: "opencodeAcp",
        agent_id: "opencode",
        display_name: "OpenCode ACP",
        uses_http_mcp_by_default: false,
        supports_elicitation_form: true,
        supports_subagent_routing: false,
    },
];

pub fn find_registry_preset(id: &str) -> Option<&'static AcpRegistryPreset> {
    BUILTIN_ACP_REGISTRY_PRESETS
        .iter()
        .find(|p| p.preset_id == id || p.agent_id == id)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevReplayInstanceConfig {
    pub instance_id: String,
    pub display_name: String,
    pub transcript_path: String,
    pub protocol: String,
}

/// Hydrates a `devReplay` instance descriptor backed by `AcpRegistryDriver`.
pub fn hydrate_dev_replay_instance(instance_id: &str, transcript_path: &str) -> DevReplayInstanceConfig {
    DevReplayInstanceConfig {
        instance_id: instance_id.to_owned(),
        display_name: "Replay (dev)".to_owned(),
        transcript_path: transcript_path.to_owned(),
        protocol: "acp.ndjson-jsonrpc".to_owned(),
    }
}
