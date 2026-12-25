import { describe, expect, it } from "vite-plus/test";
import {
  CONTEXT_USAGE_COLOR_CRITICAL,
  CONTEXT_USAGE_COLOR_NORMAL,
  CONTEXT_USAGE_COLOR_WARNING,
  computeContextUsagePill,
} from "./ContextUsageMiniPill";
import {
  INSPECTOR_SECTIONS_STORAGE_KEY,
  type InspectorSectionStorage,
  getInspectorSectionOpen,
  readInspectorSectionMap,
  writeInspectorSectionOpen,
} from "./inspectorSectionState";

function createMemoryStorage(initial: Record<string, string> = {}): InspectorSectionStorage {
  const data = new Map<string, string>(Object.entries(initial));
  return {
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => {
      data.set(key, value);
    },
  };
}

describe("computeContextUsagePill", () => {
  it("handles 0%, 1% min-dot floor, and normal blue 21% usage", () => {
    const zero = computeContextUsagePill(0, 1_000_000);
    expect(zero).toMatchObject({
      hasRatio: true,
      ratio: 0,
      percent: 0,
      label: "0%",
      fillColor: CONTEXT_USAGE_COLOR_NORMAL,
      fillWidthCss: "0%",
      fillMinWidthPx: 0,
    });

    const tiny = computeContextUsagePill(10_000, 1_000_000);
    expect(tiny).toMatchObject({
      hasRatio: true,
      percent: 1,
      label: "1%",
      fillColor: CONTEXT_USAGE_COLOR_NORMAL,
      fillMinWidthPx: 8,
    });

    const normal = computeContextUsagePill(210_000, 1_000_000);
    expect(normal).toMatchObject({
      hasRatio: true,
      percent: 21,
      label: "21%",
      fillColor: CONTEXT_USAGE_COLOR_NORMAL,
      fillWidthCss: "21.0%",
      fillMinWidthPx: 8,
    });

    const formatted = computeContextUsagePill(103_200, 1_000_000);
    expect(formatted.defaultTooltip).toBe("103.2k / 1.0M (10.3%)");
  });

  it("switches to amber above 75% and red above 90%, clamping overflow", () => {
    const warning = computeContextUsagePill(800_000, 1_000_000);
    expect(warning.percent).toBe(80);
    expect(warning.fillColor).toBe(CONTEXT_USAGE_COLOR_WARNING);

    const critical95 = computeContextUsagePill(950_000, 1_000_000);
    expect(critical95.percent).toBe(95);
    expect(critical95.fillColor).toBe(CONTEXT_USAGE_COLOR_CRITICAL);

    const full = computeContextUsagePill(1_000_000, 1_000_000);
    expect(full.percent).toBe(100);
    expect(full.fillColor).toBe(CONTEXT_USAGE_COLOR_CRITICAL);

    const overflow = computeContextUsagePill(1_250_000, 1_000_000);
    expect(overflow.ratio).toBe(1);
    expect(overflow.percent).toBe(100);
    expect(overflow.fillColor).toBe(CONTEXT_USAGE_COLOR_CRITICAL);
  });

  it("falls back safely when maxTokens or usedTokens is invalid or missing", () => {
    expect(computeContextUsagePill(103_200, 0)).toMatchObject({
      hasRatio: false,
      label: "103.2k",
      fillMinWidthPx: 0,
    });
    expect(computeContextUsagePill(103_200, Number.NaN)).toMatchObject({
      hasRatio: false,
      label: "103.2k",
    });
    expect(computeContextUsagePill(103_200, Number.POSITIVE_INFINITY)).toMatchObject({
      hasRatio: false,
      label: "103.2k",
    });
    expect(computeContextUsagePill(103_200, undefined)).toMatchObject({
      hasRatio: false,
      label: "103.2k",
    });
    expect(computeContextUsagePill(null, 1_000_000)).toMatchObject({
      hasRatio: false,
      label: "–",
      defaultTooltip: "–",
    });
    expect(computeContextUsagePill(undefined, undefined)).toMatchObject({
      hasRatio: false,
      label: "–",
    });
  });
});

describe("inspectorSectionState", () => {
  it("persists open state per section and honors defaultOpen", () => {
    const storage = createMemoryStorage();
    expect(getInspectorSectionOpen("context", true, storage)).toBe(true);
    expect(getInspectorSectionOpen("outputs", false, storage)).toBe(false);

    writeInspectorSectionOpen("context", false, storage);
    writeInspectorSectionOpen("vcs", true, storage);

    expect(getInspectorSectionOpen("context", true, storage)).toBe(false);
    expect(getInspectorSectionOpen("vcs", false, storage)).toBe(true);
    expect(readInspectorSectionMap(storage)).toEqual({ context: false, vcs: true });
    expect(JSON.parse(storage.getItem(INSPECTOR_SECTIONS_STORAGE_KEY) ?? "{}")).toEqual({
      context: false,
      vcs: true,
    });
  });

  it("recovers safely from corrupted JSON, unknown keys, and throwing storage", () => {
    const brokenJson = createMemoryStorage({ [INSPECTOR_SECTIONS_STORAGE_KEY]: "{bad-json" });
    expect(readInspectorSectionMap(brokenJson)).toEqual({});
    expect(getInspectorSectionOpen("environment", true, brokenJson)).toBe(true);

    const mixed = createMemoryStorage({
      [INSPECTOR_SECTIONS_STORAGE_KEY]: JSON.stringify({
        context: false,
        outputs: "yes",
        unknown: true,
      }),
    });
    expect(readInspectorSectionMap(mixed)).toEqual({ context: false });

    const throwing: InspectorSectionStorage = {
      getItem: () => {
        throw new Error("denied");
      },
      setItem: () => {
        throw new Error("quota");
      },
    };
    expect(readInspectorSectionMap(throwing)).toEqual({});
    expect(() => writeInspectorSectionOpen("changes", false, throwing)).not.toThrow();
    expect(getInspectorSectionOpen("changes", true, null)).toBe(true);
  });
});
