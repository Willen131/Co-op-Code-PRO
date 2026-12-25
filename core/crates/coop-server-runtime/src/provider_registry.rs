//! @layer L3
//! @purpose Built-in registry of all 11 provider drivers in canonical baseline `builtInDrivers.ts` order
//! @invariants Server-safe L3 assembly over L2 `coop-provider-*` crates; zero GUI dependencies
//! @public-surface BUILT_IN_DRIVER_COUNT, BUILT_IN_USAGE_DRIVER_KINDS, built_in_provider_drivers

use std::sync::Arc;

use coop_provider_acp::{
    AcpRegistryDriver, AntigravityDriver, FxDriver, GrokDriver, KiroDriver,
};
use coop_provider_claude::ClaudeDriver;
use coop_provider_codex::CodexDriver;
use coop_provider_core::ProviderDriver;
use coop_provider_cursor::CursorDriver;
use coop_provider_muse::MuseDriver;
use coop_provider_rpc_http::{OpenCodeGeneration, OpenCodeProviderDriver, PiProviderDriver};

pub const BUILT_IN_DRIVER_COUNT: usize = 11;

pub const BUILT_IN_USAGE_DRIVER_KINDS: [&str; 7] = [
    "claudeAgent",
    "codex",
    "grok",
    "pi",
    "opencode",
    "muse",
    "antigravity",
];

/// Returns all 11 built-in `ProviderDriver` implementations in baseline `BUILT_IN_DRIVERS` order:
/// Codex, Claude, Cursor, Grok, Fx, OpenCode, Antigravity, Kiro, Pi, Muse, AcpRegistry.
pub fn built_in_provider_drivers() -> Vec<Arc<dyn ProviderDriver>> {
    vec![
        Arc::new(CodexDriver::new()),
        Arc::new(ClaudeDriver::new()),
        Arc::new(CursorDriver::new()),
        Arc::new(GrokDriver::new()),
        Arc::new(FxDriver::new()),
        Arc::new(OpenCodeProviderDriver::new(OpenCodeGeneration::default())),
        Arc::new(AntigravityDriver::new()),
        Arc::new(KiroDriver::new()),
        Arc::new(PiProviderDriver::new()),
        Arc::new(MuseDriver::new()),
        Arc::new(AcpRegistryDriver::new()),
    ]
}

#[cfg(test)]
mod tests {
    use super::{BUILT_IN_DRIVER_COUNT, BUILT_IN_USAGE_DRIVER_KINDS, built_in_provider_drivers};

    #[test]
    fn registry_contains_all_eleven_drivers_in_baseline_order() {
        let drivers = built_in_provider_drivers();
        assert_eq!(drivers.len(), BUILT_IN_DRIVER_COUNT);
        let kinds: Vec<&str> = drivers.iter().map(|d| d.metadata().driver_kind).collect();
        assert_eq!(
            kinds,
            vec![
                "codex",
                "claudeAgent",
                "cursor",
                "grok",
                "fx",
                "opencode",
                "antigravity",
                "kiro",
                "pi",
                "muse",
                "acpRegistry",
            ]
        );
        assert_eq!(BUILT_IN_USAGE_DRIVER_KINDS.len(), 7);
    }
}
