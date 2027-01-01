export type TelemetryCategoryToken = "cached" | "uncached" | "output" | "blue";
export type TelemetryStatusTone = "healthy" | "warning" | "error" | "muted";
export type TelemetryModelFamily = "claude" | "gpt" | "gemini" | "glm" | "minimax" | "other";
export type TelemetryColorToken = TelemetryCategoryToken | TelemetryStatusTone;

export const TELEMETRY_TOKEN_CATEGORY = {
  cached_input: "cached",
  cache_creation: "blue",
  uncached_input: "uncached",
  output: "output",
} as const satisfies Record<string, TelemetryCategoryToken>;

export const TELEMETRY_TIMING_CATEGORY = {
  model: "blue",
  tool: "uncached",
  approval: "output",
  other: "cached",
} as const satisfies Record<string, TelemetryCategoryToken>;

export const TELEMETRY_OWNERSHIP_CATEGORY = {
  main_thread: "blue",
  subagents: "output",
} as const satisfies Record<string, TelemetryCategoryToken>;

export const TELEMETRY_TOOL_BUCKET_CATEGORY = {
  file_read_search: "blue",
  terminal_commands: "cached",
  code_edits_writes: "uncached",
  subagents_mcp: "output",
} as const satisfies Record<string, TelemetryCategoryToken>;

export const TELEMETRY_BG_CLASS: Readonly<Record<TelemetryColorToken, string>> = {
  cached: "bg-telemetry-cat-cached",
  uncached: "bg-telemetry-cat-uncached",
  output: "bg-telemetry-cat-output",
  blue: "bg-telemetry-cat-blue",
  healthy: "bg-telemetry-status-healthy",
  warning: "bg-telemetry-status-warning",
  error: "bg-telemetry-status-error",
  muted: "bg-telemetry-status-muted",
};

export const TELEMETRY_TEXT_CLASS: Readonly<Record<TelemetryColorToken, string>> = {
  cached: "text-telemetry-cat-cached",
  uncached: "text-telemetry-cat-uncached",
  output: "text-telemetry-cat-output",
  blue: "text-telemetry-cat-blue",
  healthy: "text-telemetry-status-healthy",
  warning: "text-telemetry-status-warning",
  error: "text-telemetry-status-error",
  muted: "text-telemetry-status-muted",
};

export const TELEMETRY_SURFACE_CLASS: Readonly<Record<TelemetryColorToken, string>> = {
  cached: "bg-telemetry-cat-cached-surface",
  uncached: "bg-telemetry-cat-uncached-surface",
  output: "bg-telemetry-cat-output-surface",
  blue: "bg-telemetry-cat-blue-surface",
  healthy: "bg-telemetry-status-healthy-surface",
  warning: "bg-telemetry-status-warning-surface",
  error: "bg-telemetry-status-error-surface",
  muted: "bg-telemetry-status-muted-surface",
};

export const TELEMETRY_BORDER_CLASS: Readonly<Record<TelemetryColorToken, string>> = {
  cached: "border-telemetry-cat-cached-border",
  uncached: "border-telemetry-cat-uncached-border",
  output: "border-telemetry-cat-output-border",
  blue: "border-telemetry-cat-blue-border",
  healthy: "border-telemetry-status-healthy-border",
  warning: "border-telemetry-status-warning-border",
  error: "border-telemetry-status-error-border",
  muted: "border-telemetry-status-muted-border",
};

export const TELEMETRY_MODEL_PILL_CLASS: Readonly<Record<TelemetryModelFamily, string>> = {
  claude:
    "bg-telemetry-model-claude-surface text-telemetry-model-claude border-telemetry-model-claude-border",
  gpt: "bg-telemetry-model-gpt-surface text-telemetry-model-gpt border-telemetry-model-gpt-border",
  gemini:
    "bg-telemetry-model-gemini-surface text-telemetry-model-gemini border-telemetry-model-gemini-border",
  glm: "bg-telemetry-model-glm-surface text-telemetry-model-glm border-telemetry-model-glm-border",
  minimax:
    "bg-telemetry-model-minimax-surface text-telemetry-model-minimax border-telemetry-model-minimax-border",
  other:
    "bg-telemetry-model-other-surface text-telemetry-model-other border-telemetry-model-other-border",
};

export const TELEMETRY_CSS_VAR: Readonly<Record<TelemetryColorToken, string>> = {
  cached: "var(--telemetry-cat-cached)",
  uncached: "var(--telemetry-cat-uncached)",
  output: "var(--telemetry-cat-output)",
  blue: "var(--telemetry-cat-blue)",
  healthy: "var(--telemetry-status-healthy)",
  warning: "var(--telemetry-status-warning)",
  error: "var(--telemetry-status-error)",
  muted: "var(--telemetry-status-muted)",
};

export function getContextThresholdTone(percent: number | null): TelemetryStatusTone {
  if (percent === null || !Number.isFinite(percent)) return "muted";
  if (percent < 60) return "healthy";
  if (percent <= 85) return "warning";
  return "error";
}

export function getCacheHitThresholdTone(percent: number | null): TelemetryStatusTone {
  if (percent === null || !Number.isFinite(percent)) return "muted";
  if (percent >= 85) return "healthy";
  if (percent >= 60) return "warning";
  return "error";
}

const CLAUDE_FAMILY_RE = /claude|sonnet|opus|haiku/;
const GPT_FAMILY_RE = /gpt|codex|(?:^|[^a-z0-9])(?:o[134]|astra|sol|luna)(?:$|[^a-z0-9])/;
const GEMINI_FAMILY_RE = /gemini/;
const GLM_FAMILY_RE = /(?:^|[^a-z])glm/;
const MINIMAX_FAMILY_RE = /minimax/;

export function classifyModelFamily(modelLabel: string | null): TelemetryModelFamily {
  if (modelLabel === null) return "other";
  const normalized = modelLabel.trim().toLowerCase();
  if (normalized.length === 0) return "other";
  if (CLAUDE_FAMILY_RE.test(normalized)) return "claude";
  if (GPT_FAMILY_RE.test(normalized)) return "gpt";
  if (GEMINI_FAMILY_RE.test(normalized)) return "gemini";
  if (GLM_FAMILY_RE.test(normalized)) return "glm";
  if (MINIMAX_FAMILY_RE.test(normalized)) return "minimax";
  return "other";
}
