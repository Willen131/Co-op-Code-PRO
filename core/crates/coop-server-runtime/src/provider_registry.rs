//! Built-in registry of all 11 provider drivers in canonical baseline `builtInDrivers.ts` order
//! Server-safe L3 assembly over L2 `coop-provider-*` crates; zero GUI dependencies

use std::sync::Arc;

use coop_provider_acp::{AcpRegistryDriver, AntigravityDriver, FxDriver, GrokDriver, KiroDriver};
use coop_provider_claude::ClaudeDriver;
use coop_provider_codex::CodexDriver;
use coop_provider_core::{
    ProviderAdapterEvent, ProviderAvailabilitySnapshot, ProviderCoreError, ProviderDriver,
    ProviderDriverMetadata,
};
use coop_provider_cursor::CursorDriver;
use coop_provider_muse::MuseDriver;
use coop_provider_rpc_http::{OpenCodeGeneration, OpenCodeProviderDriver, PiProviderDriver};
use serde_json::Value;

pub const BUILT_IN_DRIVER_COUNT: usize = 11;

pub const BUILT_IN_USAGE_DRIVER_KINDS: [&str; BUILT_IN_DRIVER_COUNT] = [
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
];

pub(crate) const JS_MAX_SAFE_INTEGER: u64 = (1_u64 << 53) - 1;

/// Same per-turn admission rule as client-runtime/telemetry-output-rate.
/// Compare integers before aggregation. A rate of 500 tokens/s is one token per 2 ms.
pub fn valid_output_sample(tokens: u64, duration_ms: u64) -> bool {
    (3..=JS_MAX_SAFE_INTEGER).contains(&tokens)
        && (250..=JS_MAX_SAFE_INTEGER).contains(&duration_ms)
        && tokens * 2 < duration_ms
}

/// Token counts cross the JavaScript boundary in provider snapshots.
pub fn positive_token_count(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .filter(|n| (1..=JS_MAX_SAFE_INTEGER).contains(n))
}

/// Keep model catalog and handoff window selection in sync. A bare maxTokens
/// can be an output cap, so only callers with a usage-specific schema read it.
pub fn model_context_window(model: &Value) -> Option<u64> {
    [
        &model["maxContextTokens"],
        &model["contextUsage"]["maxTokens"],
        &model["modelContextWindow"],
        &model["contextWindow"],
        &model["context_window"],
        &model["contextWindowTokens"],
        &model["limit"]["input"],
        &model["limit"]["context"],
        &model["limits"]["input"],
        &model["limits"]["context"],
        &model["model"]["limit"]["input"],
        &model["model"]["limit"]["context"],
        &model["window"]["limit"],
    ]
    .into_iter()
    .find_map(positive_token_count)
}

// The server also meters native streams (ACP usage_update and Cursor SDK),
// independently of the adapter's standalone frame normalizer.
struct MeteredDriver<D> {
    adapter: D,
    metadata: ProviderDriverMetadata,
}

impl<D: ProviderDriver> ProviderDriver for MeteredDriver<D> {
    fn metadata(&self) -> &ProviderDriverMetadata {
        &self.metadata
    }

    fn probe_availability(&self) -> ProviderAvailabilitySnapshot {
        self.adapter.probe_availability()
    }

    fn normalize_raw_frame(
        &self,
        raw: &Value,
    ) -> Result<Vec<ProviderAdapterEvent>, ProviderCoreError> {
        self.adapter.normalize_raw_frame(raw)
    }
}

fn metered<D: ProviderDriver + 'static>(adapter: D) -> Arc<dyn ProviderDriver> {
    let mut metadata = adapter.metadata().clone();
    metadata.supports_usage = BUILT_IN_USAGE_DRIVER_KINDS.contains(&metadata.driver_kind);
    Arc::new(MeteredDriver { adapter, metadata })
}

/// Returns all 11 built-in `ProviderDriver` implementations in baseline `BUILT_IN_DRIVERS` order:
/// Codex, Claude, Cursor, Grok, Fx, OpenCode, Antigravity, Kiro, Pi, Muse, AcpRegistry.
pub fn built_in_provider_drivers() -> Vec<Arc<dyn ProviderDriver>> {
    vec![
        Arc::new(CodexDriver::new()),
        Arc::new(ClaudeDriver::new()),
        metered(CursorDriver::new()),
        metered(GrokDriver::new()),
        metered(FxDriver::new()),
        Arc::new(OpenCodeProviderDriver::new(OpenCodeGeneration::default())),
        metered(AntigravityDriver::new()),
        metered(KiroDriver::new()),
        Arc::new(PiProviderDriver::new()),
        Arc::new(MuseDriver::new()),
        metered(AcpRegistryDriver::new()),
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
        assert_eq!(BUILT_IN_USAGE_DRIVER_KINDS, kinds.as_slice());
        for driver in drivers {
            let meta = driver.metadata();
            assert_eq!(
                meta.supports_usage,
                BUILT_IN_USAGE_DRIVER_KINDS.contains(&meta.driver_kind),
                "{}",
                meta.driver_kind
            );
        }
    }
}
