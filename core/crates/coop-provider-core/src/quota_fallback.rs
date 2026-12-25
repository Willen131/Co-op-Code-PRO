//! @layer L2
//! @purpose Exact Rust port of `59b088b1` quota/billing classifier and cooldown fallback scheduler
//! @invariants Zero unwrap/expect; billing/402 runs before `transport_error` exclusion; cooldown >= 1 min
//! @public-surface is_explicit_quota_or_billing_failure, QuotaFallbackScheduler, FallbackCandidate, FallbackExhaustionReason, FallbackResolution, FallbackRequest, model_supports_vision_input

use std::collections::HashMap;
use std::sync::LazyLock;

use coop_primitives::ProviderInstanceId;
use parking_lot::Mutex;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::events::{ProviderFailure, ProviderFailureClass};
use crate::subagent_projection::SubagentRunStatus;

pub const DEFAULT_QUOTA_COOLDOWN_MINUTES: u64 = 15;
pub const MIN_QUOTA_COOLDOWN_MINUTES: u64 = 1;
const MILLIS_PER_MINUTE: i64 = 60_000;

static EXPLICIT_QUOTA_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b429\b|rate_limit_exceeded|insufficient_quota|quota_exceeded|rate[-_ ]limit|usage[-_ ]limit",
    )
    .ok()
});

static EXPLICIT_BILLING_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)payment[-_ ]required|insufficient[-_ ]balance|balance[-_ ]exhausted|insufficient[-_ ]credits|credit\s+balance\s+is\s+too\s+low|余额不足|账户欠费|欠费停机",
    )
    .ok()
});

static CONTEXTUAL_HTTP_402_PREFIX_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:^|[\s\[\({"'])(?:http(?:/[\d.]+)?\s+|status(?:\s*_?\s*code)?["']?(?:\s*[:=]\s*|\s+))["']?402\b|(?:^|[\s\[\({"'])402\s+(?:payment[-_ ]required|\[code=|error\b|bad\b|failed\b|insufficient\b)|^\s*402(?:\s*:|\s*$)"#,
    )
    .ok()
});

static CONTEXTUAL_CODE_402_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:^|[\s\[\({"'])code["']?\s*[:=]\s*["']?402\b"#).ok()
});

static EXIT_CODE_PREFIX_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|\b)(?:exit|exited\s+with|failed\s+with)\s+$").ok()
});

static NETWORK_OR_CODE_EXCLUSION_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:econnreset|econnrefused|enotfound|etimedout|ehostunreach|socket hang up|network error|syntaxerror|typeerror|referenceerror)\b",
    )
    .ok()
});

fn re_is_match(re: &LazyLock<Option<Regex>>, text: &str) -> bool {
    re.as_ref().is_some_and(|compiled| compiled.is_match(text))
}

fn matches_contextual_http_402(text: &str) -> bool {
    if re_is_match(&CONTEXTUAL_HTTP_402_PREFIX_RE, text) {
        return true;
    }
    let Some(code_re) = CONTEXTUAL_CODE_402_RE.as_ref() else {
        return false;
    };
    for found in code_re.find_iter(text) {
        let matched = found.as_str();
        let code_offset = matched
            .to_ascii_lowercase()
            .find("code")
            .unwrap_or(0);
        let prefix = &text[..found.start() + code_offset];
        if !re_is_match(&EXIT_CODE_PREFIX_RE, prefix) {
            return true;
        }
    }
    false
}

fn matches_explicit_billing_or_402(failure: &ProviderFailure) -> bool {
    let code = failure.code.as_deref().map(str::trim).unwrap_or("");
    if code == "402" {
        return true;
    }
    if re_is_match(&EXPLICIT_BILLING_RE, code)
        || re_is_match(&EXPLICIT_BILLING_RE, &failure.message)
    {
        return true;
    }
    matches_contextual_http_402(code) || matches_contextual_http_402(&failure.message)
}

/// Classifies explicit quota, rate-limit, and billing/402 failures on failed runs.
/// Billing/402 checks execute before `transport_error` and network-error exclusions.
pub fn is_explicit_quota_or_billing_failure(
    failure: Option<&ProviderFailure>,
    run_status: SubagentRunStatus,
) -> bool {
    let Some(failure) = failure else {
        return false;
    };
    if run_status != SubagentRunStatus::Failed {
        return false;
    }
    if matches!(
        failure.class,
        ProviderFailureClass::ValidationError | ProviderFailureClass::PermissionError
    ) {
        return false;
    }
    if matches_explicit_billing_or_402(failure) {
        return true;
    }
    if failure.class == ProviderFailureClass::TransportError {
        return false;
    }
    let combined = format!("{} {}", failure.code.as_deref().unwrap_or(""), failure.message);
    if re_is_match(&NETWORK_OR_CODE_EXCLUSION_RE, &combined) {
        return false;
    }
    if failure.class == ProviderFailureClass::UsageLimit {
        return true;
    }
    re_is_match(&EXPLICIT_QUOTA_RE, &combined)
}

static EXPLICIT_VISION_TAG_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?:vision|[-_]vl|vl-|omni|multimodal|internvl)").ok());

static TEXT_ONLY_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"o1-mini|o3-mini|qwen(?:2\.5|3)?-coder|codestral|starcoder|glm-4-(?:flash|air|plus)|glm-4\.5-air|minimax-m",
    )
    .ok()
});

static GLM_4_67_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"glm-4\.[67]").ok());

static TEXT_ONLY_UNLESS_VISION_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"deepseek|kimi-k2|mimo-").ok());

static EXPLICIT_MULTIMODAL_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"claude-(?:3|4|5|opus|sonnet|haiku)|gpt-(?:4o|4\.1|4-turbo|5|6)|gemini|grok-(?:2-vision|3|4|build)|o4-mini|composer-|pixtral|llava|minicpm-v|qwen(?:2|2\.5)?-vl|glm-4(?:\.5)?v|(?:^|[^a-z0-9])o3(?:$|[^a-z0-9])",
    )
    .ok()
});

fn matches_glm_4_67_text_only(normalized: &str) -> bool {
    let Some(re) = GLM_4_67_RE.as_ref() else {
        return false;
    };
    re.find_iter(normalized)
        .any(|found| !normalized[found.end()..].starts_with('v'))
}

/// Port of `@coop-code/shared/visionOffload.ts` `modelSupportsVisionInput`.
pub fn model_supports_vision_input(model: &str, supports_vision_override: Option<bool>) -> bool {
    if let Some(explicit) = supports_vision_override {
        return explicit;
    }
    let normalized = model.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return true;
    }
    if normalized.contains("text-only") {
        return false;
    }
    let has_explicit_vision = re_is_match(&EXPLICIT_VISION_TAG_RE, &normalized);
    if !has_explicit_vision {
        if re_is_match(&TEXT_ONLY_UNLESS_VISION_RE, &normalized) {
            return false;
        }
        if re_is_match(&TEXT_ONLY_RE, &normalized) || matches_glm_4_67_text_only(&normalized) {
            return false;
        }
    }
    if has_explicit_vision || re_is_match(&EXPLICIT_MULTIMODAL_RE, &normalized) {
        return true;
    }
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackCandidate {
    pub instance_id: ProviderInstanceId,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackExhaustionReason {
    SameInstanceCoolingDown,
    AllCoolingDown,
    NoAvailableCandidate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FallbackResolution {
    Selected {
        selection: FallbackCandidate,
    },
    Exhausted {
        reason: FallbackExhaustionReason,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackRequest<'a> {
    pub failed_instance_id: &'a ProviderInstanceId,
    pub preset_fallback_chain: Option<&'a [FallbackCandidate]>,
    pub global_fallback_chain: &'a [FallbackCandidate],
    pub has_attachments: bool,
    pub cooldown_minutes: Option<u64>,
    pub now_ms: i64,
}

/// Selects the first non-cooling-down, available candidate, preferring vision-capable models
/// when `require_vision` is true.
pub fn select_compatible_fallback_candidate<C, A>(
    candidates: &[FallbackCandidate],
    is_cooling_down: C,
    is_available: A,
    require_vision: bool,
) -> Option<FallbackCandidate>
where
    C: Fn(&ProviderInstanceId) -> bool,
    A: Fn(&FallbackCandidate) -> bool,
{
    let eligible: Vec<&FallbackCandidate> = candidates
        .iter()
        .filter(|candidate| !is_cooling_down(&candidate.instance_id) && is_available(candidate))
        .collect();
    if eligible.is_empty() {
        return None;
    }
    if require_vision
        && let Some(vision) = eligible
            .iter()
            .copied()
            .find(|c| model_supports_vision_input(&c.model, c.supports_vision))
    {
        return Some(vision.clone());
    }
    eligible.first().map(|&c| c.clone())
}

/// Pure fallback selection returning either the next candidate or a structured exhaustion reason.
pub fn resolve_quota_fallback_selection<C, A>(
    failed_instance_id: &ProviderInstanceId,
    candidates: &[FallbackCandidate],
    is_cooling_down: C,
    is_available: A,
    require_vision: bool,
) -> FallbackResolution
where
    C: Fn(&ProviderInstanceId) -> bool,
    A: Fn(&FallbackCandidate) -> bool,
{
    if let Some(selection) = select_compatible_fallback_candidate(
        candidates,
        &is_cooling_down,
        is_available,
        require_vision,
    ) {
        return FallbackResolution::Selected { selection };
    }
    if candidates.is_empty() {
        return FallbackResolution::Exhausted {
            reason: FallbackExhaustionReason::NoAvailableCandidate,
            message: format!(
                "Provider instance \"{failed_instance_id}\" quota/balance is unavailable and no fallback candidate is configured."
            ),
        };
    }
    let all_same_instance = candidates
        .iter()
        .all(|candidate| &candidate.instance_id == failed_instance_id);
    if all_same_instance && is_cooling_down(failed_instance_id) {
        return FallbackResolution::Exhausted {
            reason: FallbackExhaustionReason::SameInstanceCoolingDown,
            message: format!(
                "Provider instance \"{failed_instance_id}\" quota/balance is unavailable and no other cross-provider fallback candidate is available."
            ),
        };
    }
    if candidates
        .iter()
        .all(|candidate| is_cooling_down(&candidate.instance_id))
    {
        return FallbackResolution::Exhausted {
            reason: FallbackExhaustionReason::AllCoolingDown,
            message: format!(
                "Provider instance \"{failed_instance_id}\" quota/balance is unavailable because all fallback provider instances are currently cooling down."
            ),
        };
    }
    FallbackResolution::Exhausted {
        reason: FallbackExhaustionReason::NoAvailableCandidate,
        message: format!(
            "Provider instance \"{failed_instance_id}\" quota/balance is unavailable and no eligible fallback candidate is available."
        ),
    }
}

/// Thread-safe cooldown tracker and fallback selector (`>= 1 min` cooldown, preset -> global chain).
#[derive(Debug)]
pub struct QuotaFallbackScheduler {
    default_cooldown_minutes: u64,
    cooldown_until_ms: Mutex<HashMap<ProviderInstanceId, i64>>,
}

impl Default for QuotaFallbackScheduler {
    fn default() -> Self {
        Self::new(DEFAULT_QUOTA_COOLDOWN_MINUTES)
    }
}

impl QuotaFallbackScheduler {
    pub fn new(default_cooldown_minutes: u64) -> Self {
        Self {
            default_cooldown_minutes: default_cooldown_minutes.max(MIN_QUOTA_COOLDOWN_MINUTES),
            cooldown_until_ms: Mutex::new(HashMap::new()),
        }
    }

    pub fn record_cooldown(
        &self,
        instance_id: ProviderInstanceId,
        now_ms: i64,
        cooldown_minutes: Option<u64>,
    ) -> i64 {
        let minutes = cooldown_minutes
            .unwrap_or(self.default_cooldown_minutes)
            .max(MIN_QUOTA_COOLDOWN_MINUTES);
        let delta_ms = i64::try_from(minutes)
            .unwrap_or(i64::MAX / MILLIS_PER_MINUTE)
            .saturating_mul(MILLIS_PER_MINUTE);
        let until_ms = now_ms.saturating_add(delta_ms);
        let mut map = self.cooldown_until_ms.lock();
        map.retain(|_, &mut expiry| expiry > now_ms);
        map.insert(instance_id, until_ms);
        until_ms
    }

    pub fn is_cooling_down(&self, instance_id: &ProviderInstanceId, now_ms: i64) -> bool {
        let mut map = self.cooldown_until_ms.lock();
        map.retain(|_, &mut expiry| expiry > now_ms);
        map.get(instance_id).is_some_and(|&until| until > now_ms)
    }

    pub fn clear_cooldown(&self, instance_id: &ProviderInstanceId) {
        self.cooldown_until_ms.lock().remove(instance_id);
    }

    /// Resolves `preset.fallback_chain` -> `global.fallback_chain`.
    pub fn active_chain<'a>(
        preset_fallback_chain: Option<&'a [FallbackCandidate]>,
        global_fallback_chain: &'a [FallbackCandidate],
    ) -> &'a [FallbackCandidate] {
        preset_fallback_chain
            .filter(|chain| !chain.is_empty())
            .unwrap_or(global_fallback_chain)
    }

    /// Places `failed_instance_id` on cooldown (`>= 1 min`) and resolves the next eligible candidate.
    pub fn schedule_fallback<A>(
        &self,
        request: &FallbackRequest<'_>,
        is_available: A,
    ) -> FallbackResolution
    where
        A: Fn(&FallbackCandidate) -> bool,
    {
        self.record_cooldown(
            request.failed_instance_id.clone(),
            request.now_ms,
            request.cooldown_minutes,
        );
        let chain = Self::active_chain(request.preset_fallback_chain, request.global_fallback_chain);
        let map = self.cooldown_until_ms.lock();
        resolve_quota_fallback_selection(
            request.failed_instance_id,
            chain,
            |id| map.get(id).is_some_and(|&until| until > request.now_ms),
            is_available,
            request.has_attachments,
        )
    }
}
