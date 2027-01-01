import { describe, expect, it } from "vite-plus/test";

import {
  classifyModelFamily,
  getCacheHitThresholdTone,
  getContextThresholdTone,
  TELEMETRY_BG_CLASS,
  TELEMETRY_BORDER_CLASS,
  TELEMETRY_CSS_VAR,
  TELEMETRY_MODEL_PILL_CLASS,
  TELEMETRY_OWNERSHIP_CATEGORY,
  TELEMETRY_SURFACE_CLASS,
  TELEMETRY_TEXT_CLASS,
  TELEMETRY_TIMING_CATEGORY,
  TELEMETRY_TOKEN_CATEGORY,
  TELEMETRY_TOOL_BUCKET_CATEGORY,
  type TelemetryColorToken,
  type TelemetryModelFamily,
} from "./telemetryTokens";

describe("getContextThresholdTone", () => {
  it.each([
    [null, "muted"],
    [Number.NaN, "muted"],
    [0, "healthy"],
    [59.9, "healthy"],
    [60, "warning"],
    [85, "warning"],
    [85.1, "error"],
    [100, "error"],
  ] as const)("maps %s to %s", (percent, expected) => {
    expect(getContextThresholdTone(percent)).toBe(expected);
  });
});

describe("getCacheHitThresholdTone", () => {
  it.each([
    [null, "muted"],
    [Number.NaN, "muted"],
    [0, "error"],
    [59.9, "error"],
    [60, "warning"],
    [84.9, "warning"],
    [85, "healthy"],
    [100, "healthy"],
  ] as const)("maps %s to %s", (percent, expected) => {
    expect(getCacheHitThresholdTone(percent)).toBe(expected);
  });
});

describe("classifyModelFamily", () => {
  it.each([
    ["claude-3-7-sonnet", "claude"],
    ["anthropic/claude-opus-4", "claude"],
    ["Sonnet-4", "claude"],
    ["Opus 4.1", "claude"],
    ["Haiku-3.5", "claude"],
    ["gpt-5.4", "gpt"],
    ["openai/gpt-4o-mini", "gpt"],
    ["codex-mini", "gpt"],
    ["o1", "gpt"],
    ["o3-pro", "gpt"],
    ["openai/o4-mini", "gpt"],
    ["astra", "gpt"],
    ["sol-1", "gpt"],
    ["luna", "gpt"],
    ["gemini-2.5-pro", "gemini"],
    ["google/Gemini-3-Flash", "gemini"],
    ["glm-4.5", "glm"],
    ["zhipu/glm4", "glm"],
    ["MiniMax-M1", "minimax"],
    ["minimax-text-01", "minimax"],
    ["console-v1", "other"],
    ["solution-pro1", "other"],
    ["deepseek-r1", "other"],
    ["", "other"],
    ["   ", "other"],
    [null, "other"],
  ] as const)("classifies %s as %s", (label, expected) => {
    expect(classifyModelFamily(label)).toBe(expected);
  });
});

describe("telemetry semantic mappings", () => {
  it("keeps category semantics consistent across token, timing, ownership, and tool domains", () => {
    expect(TELEMETRY_TOKEN_CATEGORY).toEqual({
      cached_input: "cached",
      cache_creation: "blue",
      uncached_input: "uncached",
      output: "output",
    });
    expect(TELEMETRY_TIMING_CATEGORY).toEqual({
      model: "blue",
      tool: "uncached",
      approval: "output",
      other: "cached",
    });
    expect(TELEMETRY_OWNERSHIP_CATEGORY).toEqual({
      main_thread: "blue",
      subagents: "output",
    });
    expect(TELEMETRY_TOOL_BUCKET_CATEGORY).toEqual({
      file_read_search: "blue",
      terminal_commands: "cached",
      code_edits_writes: "uncached",
      subagents_mcp: "output",
    });
  });

  it("provides static classes and CSS variables for every color token and model family", () => {
    const colorTokens: readonly TelemetryColorToken[] = [
      "cached",
      "uncached",
      "output",
      "blue",
      "healthy",
      "warning",
      "error",
      "muted",
    ];
    for (const token of colorTokens) {
      expect(TELEMETRY_BG_CLASS[token]).toMatch(/^bg-telemetry-/);
      expect(TELEMETRY_TEXT_CLASS[token]).toMatch(/^text-telemetry-/);
      expect(TELEMETRY_SURFACE_CLASS[token]).toMatch(/^bg-telemetry-.*-surface$/);
      expect(TELEMETRY_BORDER_CLASS[token]).toMatch(/^border-telemetry-.*-border$/);
      expect(TELEMETRY_CSS_VAR[token]).toMatch(/^var\(--telemetry-.*\)$/);
    }

    const families: readonly TelemetryModelFamily[] = [
      "claude",
      "gpt",
      "gemini",
      "glm",
      "minimax",
      "other",
    ];
    for (const family of families) {
      expect(TELEMETRY_MODEL_PILL_CLASS[family]).toContain(`telemetry-model-${family}`);
    }
  });
});
