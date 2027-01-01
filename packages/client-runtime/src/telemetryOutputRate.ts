import type { OrchestrationV2ThreadTelemetry } from "@coop-code/contracts";

// Keep in sync with the server's per-turn filter in thread_pricing.rs.
export function telemetryOutputRate(
  tokens: number | null | undefined,
  durationMs: number | null | undefined,
): number | null {
  if (
    tokens == null ||
    durationMs == null ||
    !Number.isSafeInteger(tokens) ||
    !Number.isSafeInteger(durationMs) ||
    tokens < 3 ||
    durationMs < 250 ||
    // Exactly 500 tok/s is excluded. Compare before scaling to avoid rounding at the boundary.
    tokens * 2 >= durationMs
  ) {
    return null;
  }
  return (tokens / durationMs) * 1_000;
}

// Validate older snapshots before adding already-filtered deltas. Otherwise a good
// new turn can hide a bad historical rate by bringing the average under the cap.
export function updateOutputTiming(
  base:
    | Pick<
        OrchestrationV2ThreadTelemetry,
        "timedOutputTokens" | "totalOutputTokens" | "totalOutputDurationMs"
      >
    | undefined,
  tokenDelta: number,
  durationDelta: number,
) {
  const tokens = base?.timedOutputTokens ?? base?.totalOutputTokens ?? 0;
  const duration = base?.totalOutputDurationMs ?? 0;
  const valid = telemetryOutputRate(tokens, duration) !== null;
  const timedOutputTokens = (valid ? tokens : 0) + tokenDelta;
  const totalOutputDurationMs = (valid ? duration : 0) + durationDelta;
  return telemetryOutputRate(timedOutputTokens, totalOutputDurationMs) !== null
    ? { timedOutputTokens, totalOutputDurationMs }
    : { timedOutputTokens: 0, totalOutputDurationMs: 0 };
}
