import { ProviderTurnId } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  CONTEXT_USAGE_COLOR_CRITICAL,
  CONTEXT_USAGE_COLOR_NORMAL,
  CONTEXT_USAGE_COLOR_WARNING,
} from "./ContextUsageMiniPill";
import { deriveComposerTelemetry, formatCompactTokenCount } from "./composerTelemetry.logic";

const turnId = (value: string) => ProviderTurnId.make(value);

describe("formatCompactTokenCount", () => {
  it("formats raw integers, K, and M with trailing .0 stripped", () => {
    expect(formatCompactTokenCount(0)).toBe("0");
    expect(formatCompactTokenCount(42)).toBe("42");
    expect(formatCompactTokenCount(999)).toBe("999");
    expect(formatCompactTokenCount(1_000)).toBe("1K");
    expect(formatCompactTokenCount(12_400)).toBe("12.4K");
    expect(formatCompactTokenCount(743_000)).toBe("743K");
    expect(formatCompactTokenCount(999_950)).toBe("1M");
    expect(formatCompactTokenCount(1_200_000)).toBe("1.2M");
    expect(formatCompactTokenCount(-50)).toBe("0");
    expect(formatCompactTokenCount(Number.NaN)).toBe("0");
  });
});

describe("deriveComposerTelemetry", () => {
  it("isolates manual compaction, agent trees and local commands from main output", () => {
    const snapshot = {
      usedTokens: 1_000,
      inputTokens: 900,
      cachedInputTokens: 500,
      outputTokens: 100,
      outputDurationMs: 1_000,
      ttftMs: 80,
      updatedAt: "2026-01-01T00:00:00Z",
    };
    const unavailable = {
      usageScope: "main_agent" as const,
      usageStatus: "unavailable" as const,
      hasSubagents: false,
    };
    const turn = { id: turnId("manual"), ordinal: 1, status: "running" as const };
    const extra = { inputTokens: 900, outputTokens: 100 };
    for (const turnTokenUsage of [
      { ...unavailable, compactionUsage: extra },
      { ...unavailable, otherUsage: extra },
      { ...unavailable, hasSubagents: true },
      { ...unavailable, ...extra, localCommand: true, ttftMs: 10, outputDurationMs: 500 },
    ]) {
      const model = deriveComposerTelemetry({
        providerTurns: [{ ...turn, turnTokenUsage }],
        liveTokenUsage: snapshot,
      });
      expect(model).toMatchObject({
        totalTokens: 0,
        totalCachedInputTokens: 0,
        timedOutputTokens: 0,
        totalOutputDurationMs: 0,
        latestTtftMs: null,
        tokensPerSecondLabel: null,
      });
    }
    expect(
      deriveComposerTelemetry({
        providerTurns: [{ ...turn, turnTokenUsage: unavailable, tokenUsage: snapshot }],
      }),
    ).toMatchObject({ totalTokens: 1_000, latestTtftMs: 80, tokensPerSecondLabel: "100.0" });
  });

  it("keeps a zero TTFT but ignores fractional and unsafe latency readings", () => {
    const live = (ttftMs: number) =>
      deriveComposerTelemetry({
        liveTokenUsage: { usedTokens: 5, updatedAt: "2026-12-27T00:00:00Z", ttftMs },
      });
    expect(live(0)).toMatchObject({ latestTtftMs: 0, averageTtftMs: 0 });
    for (const invalid of [-1, 0.5, Number.MAX_SAFE_INTEGER + 1]) {
      expect(live(invalid)).toMatchObject({ latestTtftMs: null, averageTtftMs: null });
    }
  });

  it("attributes partial counters once when a parallel turn owns the latest timestamp", () => {
    const live = {
      usedTokens: 95,
      inputTokens: 90,
      cachedInputTokens: 61,
      updatedAt: "2026-12-27T00:00:00Z",
    };
    const partial = {
      usageScope: "main_agent" as const,
      usageStatus: "partial" as const,
      hasSubagents: false,
    };
    const model = deriveComposerTelemetry({
      providerTurns: [
        {
          id: turnId("first"),
          status: "running",
          ordinal: 1,
          tokenUsage: live,
          turnTokenUsage: { ...partial, outputTokens: 5 },
        },
        {
          id: turnId("second"),
          status: "running",
          ordinal: 2,
          turnTokenUsage: { ...partial, inputTokens: 20, cachedInputTokens: 7 },
        },
      ],
      liveTokenUsage: { ...live },
    });
    expect(model.turnCount).toBe(2);
    expect(model.totalInputTokens).toBe(110);
    expect(model.totalCachedInputTokens).toBe(68);
    expect(model.totalOutputTokens).toBe(5);
  });

  it("returns visible false for an empty draft thread", () => {
    const model = deriveComposerTelemetry({});

    expect(model.visible).toBe(false);
    expect(model.turnCount).toBe(0);
    expect(model.stepCount).toBe(0);
    expect(model.showTurnSteps).toBe(false);
    expect(model.tokensPerSecondLabel).toBeNull();
    expect(model.totalTokensLabel).toBeNull();
    expect(model.cacheHitRateLabel).toBeNull();
    expect(model.contextUsage).toBeNull();
  });

  it("overlays active turn counts and live usage onto completed telemetry without double-counting", () => {
    const completedUsage = {
      usedTokens: 10_000,
      inputTokens: 10_000,
      cachedInputTokens: 6_000,
      outputTokens: 1_000,
      outputDurationMs: 5_000,
      updatedAt: "2026-01-01T00:00:05Z",
    };
    const activeUsage = {
      usedTokens: 15_000,
      inputTokens: 5_000,
      cachedInputTokens: 4_000,
      outputTokens: 500,
      outputDurationMs: 2_500,
      updatedAt: "2026-01-01T00:00:10Z",
    };

    const model = deriveComposerTelemetry({
      telemetry: {
        turnCount: 2,
        stepCount: 10,
        totalInputTokens: 20_000,
        totalCachedInputTokens: 12_000,
        totalOutputTokens: 2_000,
        totalOutputDurationMs: 10_000,
      },
      providerTurns: [
        { id: turnId("turn-1"), status: "completed", ordinal: 1, tokenUsage: completedUsage },
        { id: turnId("turn-2"), status: "running", ordinal: 2, tokenUsage: activeUsage },
      ],
      turnItems: [
        { type: "user_message", providerTurnId: turnId("turn-2"), status: "completed" },
        { type: "reasoning", providerTurnId: turnId("turn-2"), status: "completed" },
        { type: "assistant_message", providerTurnId: turnId("turn-2"), status: "running" },
        { type: "command_execution", providerTurnId: null, status: "pending" },
        { type: "command_execution", providerTurnId: null, status: "completed" },
        { type: "assistant_message", providerTurnId: turnId("turn-1"), status: "completed" },
      ],
      liveTokenUsage: activeUsage,
    });

    expect(model.visible).toBe(true);
    expect(model.turnCount).toBe(3);
    expect(model.stepCount).toBe(13);
    expect(model.totalInputTokens).toBe(25_000);
    expect(model.totalCachedInputTokens).toBe(16_000);
    expect(model.totalOutputTokens).toBe(2_500);
    expect(model.totalTokens).toBe(27_500);
    expect(model.totalTokensLabel).toBe("27.5K");
    expect(model.cacheHitRateLabel).toBe("64.0%");
    expect(model.tokensPerSecondLabel).toBe("200.0");
  });

  it("does not jump or double-count when an active turn completes and rolls into telemetry", () => {
    const t1Usage = {
      usedTokens: 12_000,
      inputTokens: 12_000,
      cachedInputTokens: 9_000,
      outputTokens: 600,
      outputDurationMs: 3_000,
      updatedAt: "2026-01-01T00:00:05Z",
    };

    const duringActive = deriveComposerTelemetry({
      telemetry: {
        turnCount: 0,
        stepCount: 0,
        totalInputTokens: 0,
        totalCachedInputTokens: 0,
        totalOutputTokens: 0,
        totalOutputDurationMs: 0,
      },
      providerTurns: [{ id: turnId("turn-1"), status: "running", ordinal: 1, tokenUsage: t1Usage }],
      turnItems: [
        { type: "assistant_message", providerTurnId: turnId("turn-1"), status: "running" },
      ],
      liveTokenUsage: t1Usage,
    });

    const afterCompleted = deriveComposerTelemetry({
      telemetry: {
        turnCount: 1,
        stepCount: 1,
        totalInputTokens: 12_000,
        totalCachedInputTokens: 9_000,
        totalOutputTokens: 600,
        totalOutputDurationMs: 3_000,
      },
      providerTurns: [
        { id: turnId("turn-1"), status: "completed", ordinal: 1, tokenUsage: t1Usage },
      ],
      turnItems: [
        { type: "assistant_message", providerTurnId: turnId("turn-1"), status: "completed" },
      ],
      liveTokenUsage: t1Usage,
    });

    expect(afterCompleted).toEqual(duringActive);
  });

  it("ignores stale liveTokenUsage from a prior completed turn when a new turn starts", () => {
    const completedUsage = {
      usedTokens: 10_000,
      inputTokens: 10_000,
      cachedInputTokens: 5_000,
      outputTokens: 400,
      outputDurationMs: 2_000,
      updatedAt: "2026-01-01T00:00:05Z",
    };

    const model = deriveComposerTelemetry({
      telemetry: {
        turnCount: 1,
        stepCount: 2,
        totalInputTokens: 10_000,
        totalCachedInputTokens: 5_000,
        totalOutputTokens: 400,
        totalOutputDurationMs: 2_000,
      },
      providerTurns: [
        { id: turnId("turn-1"), status: "completed", ordinal: 1, tokenUsage: completedUsage },
        { id: turnId("turn-2"), status: "pending", ordinal: 2 },
      ],
      liveTokenUsage: completedUsage,
    });

    expect(model.turnCount).toBe(2);
    expect(model.totalInputTokens).toBe(10_000);
    expect(model.totalOutputTokens).toBe(400);
  });

  it("falls back to active turn turnTokenUsage when liveTokenUsage is absent", () => {
    const model = deriveComposerTelemetry({
      providerTurns: [
        {
          id: turnId("turn-1"),
          status: "running",
          ordinal: 1,
          turnTokenUsage: {
            usageScope: "main_agent",
            usageStatus: "complete",
            inputTokens: 4_000,
            cachedInputTokens: 3_000,
            outputTokens: 343,
            outputDurationMs: 2_000,
            hasSubagents: false,
          },
        },
      ],
    });

    expect(model.turnCount).toBe(1);
    expect(model.totalTokens).toBe(4_343);
    expect(model.totalTokensLabel).toBe("4.3K");
    expect(model.cacheHitRateLabel).toBe("75.0%");
    expect(model.tokensPerSecondLabel).toBe("171.5");
  });

  it("requires at least 250ms and 3 tokens, excludes 500 tok/s, and never renders 0.0", () => {
    const base = {
      turnCount: 1,
      stepCount: 1,
      totalInputTokens: 1_000,
      totalCachedInputTokens: 0,
    };

    expect(
      deriveComposerTelemetry({
        telemetry: { ...base, totalOutputTokens: 50, totalOutputDurationMs: 249 },
      }).tokensPerSecondLabel,
    ).toBeNull();

    expect(
      deriveComposerTelemetry({
        telemetry: { ...base, totalOutputTokens: 2, totalOutputDurationMs: 1_000 },
      }).tokensPerSecondLabel,
    ).toBeNull();

    expect(
      deriveComposerTelemetry({
        telemetry: { ...base, totalOutputTokens: 3, totalOutputDurationMs: 250 },
      }).tokensPerSecondLabel,
    ).toBe("12.0");

    expect(
      deriveComposerTelemetry({
        telemetry: { ...base, totalOutputTokens: 499, totalOutputDurationMs: 1_000 },
      }).tokensPerSecondLabel,
    ).toBe("499.0");

    expect(
      deriveComposerTelemetry({
        telemetry: { ...base, totalOutputTokens: 125, totalOutputDurationMs: 250 },
      }).tokensPerSecondLabel,
    ).toBeNull();

    expect(
      deriveComposerTelemetry({
        telemetry: { ...base, totalOutputTokens: 10, totalOutputDurationMs: 1_000_000 },
      }).tokensPerSecondLabel,
    ).toBeNull();

    expect(
      deriveComposerTelemetry({
        telemetry: { ...base, totalOutputTokens: 3_432, totalOutputDurationMs: 20_000 },
      }).tokensPerSecondLabel,
    ).toBe("171.6");
  });

  it("filters historical and live samples independently before averaging", () => {
    const telemetry = {
      turnCount: 2,
      stepCount: 2,
      totalInputTokens: 300,
      totalCachedInputTokens: 0,
      totalOutputTokens: 2_600,
      timedOutputTokens: 2_600,
      totalOutputDurationMs: 11_000,
      subagentOutputTokens: 700,
    };
    const turn = (ordinal: number, outputTokens: number, outputDurationMs: number) => ({
      ordinal,
      id: turnId(String(ordinal)),
      status: "completed" as const,
      tokenUsage: {
        usedTokens: outputTokens,
        outputTokens,
        outputDurationMs,
        updatedAt: "2026-01-01T00:00:00Z",
      },
    });
    const normal = turn(1, 1_000, 10_000);
    const outlier = turn(2, 1_600, 1_000);
    const active = { ...turn(3, 100, 240), status: "running" as const };
    const expected = {
      totalOutputTokens: 3_400,
      timedOutputTokens: 1_000,
      totalOutputDurationMs: 10_000,
      tokensPerSecondLabel: "100.0",
    };
    expect(
      deriveComposerTelemetry({ telemetry, providerTurns: [normal, outlier, active] }),
    ).toMatchObject(expected);
    expect(
      deriveComposerTelemetry({
        telemetry: { ...telemetry, timedOutputTokens: 1_000, totalOutputDurationMs: 10_000 },
        providerTurns: [outlier, active],
      }),
    ).toMatchObject(expected);
    expect(
      deriveComposerTelemetry({
        telemetry: { ...telemetry, timedOutputTokens: 1_600, totalOutputDurationMs: 1_000 },
        providerTurns: [{ ...normal, status: "running" }],
      }),
    ).toMatchObject({ ...expected, totalOutputTokens: 4_300 });
    expect(deriveComposerTelemetry({ liveTokenUsage: outlier.tokenUsage })).toMatchObject({
      totalOutputTokens: 1_600,
      timedOutputTokens: 0,
      totalOutputDurationMs: 0,
      tokensPerSecondLabel: null,
    });
  });

  it("clamps cache hit rate to 100% and protects against division by zero", () => {
    expect(
      deriveComposerTelemetry({
        telemetry: {
          turnCount: 1,
          stepCount: 1,
          totalInputTokens: 0,
          totalCachedInputTokens: 500,
          totalOutputTokens: 100,
          totalOutputDurationMs: 1_000,
        },
      }).cacheHitRateLabel,
    ).toBeNull();

    expect(
      deriveComposerTelemetry({
        telemetry: {
          turnCount: 1,
          stepCount: 1,
          totalInputTokens: 1_000,
          totalCachedInputTokens: 0,
          totalOutputTokens: 100,
          totalOutputDurationMs: 1_000,
        },
      }).cacheHitRateLabel,
    ).toBeNull();

    expect(
      deriveComposerTelemetry({
        telemetry: {
          turnCount: 1,
          stepCount: 1,
          totalInputTokens: 1_000,
          totalCachedInputTokens: 1_500,
          totalOutputTokens: 100,
          totalOutputDurationMs: 1_000,
        },
      }).cacheHitRateLabel,
    ).toBe("100.0%");

    expect(
      deriveComposerTelemetry({
        telemetry: {
          turnCount: 1,
          stepCount: 1,
          totalInputTokens: 1_000,
          totalCachedInputTokens: 744,
          totalOutputTokens: 100,
          totalOutputDurationMs: 1_000,
        },
      }).cacheHitRateLabel,
    ).toBe("74.4%");
  });

  it("aligns context usage ring color tiers (65%/85%), tone, and precisePercentLabel", () => {
    const withWindow = (usedTokens: number | null, maxTokens: number | null) =>
      deriveComposerTelemetry({
        contextWindow: { usedTokens, maxTokens },
      });

    expect(withWindow(10_000, null).contextUsage).toBeNull();
    expect(withWindow(10_000, 0).contextUsage).toBeNull();
    expect(withWindow(null, 200_000).contextUsage).toBeNull();

    const normal = withWindow(129_000, 200_000);
    expect(normal.visible).toBe(true);
    expect(normal.contextUsage?.label).toBe("65%");
    expect(normal.contextUsage?.precisePercentLabel).toBe("64.5%");
    expect(normal.contextUsage?.tone).toBe("normal");
    expect(normal.contextUsage?.fillColor).toBe(CONTEXT_USAGE_COLOR_NORMAL);

    const warning = withWindow(142_200, 200_000);
    expect(warning.contextUsage?.label).toBe("71%");
    expect(warning.contextUsage?.precisePercentLabel).toBe("71.1%");
    expect(warning.contextUsage?.tone).toBe("warning");
    expect(warning.contextUsage?.fillColor).toBe(CONTEXT_USAGE_COLOR_WARNING);

    const critical = withWindow(170_000, 200_000);
    expect(critical.contextUsage?.label).toBe("85%");
    expect(critical.contextUsage?.precisePercentLabel).toBe("85.0%");
    expect(critical.contextUsage?.tone).toBe("critical");
    expect(critical.contextUsage?.fillColor).toBe(CONTEXT_USAGE_COLOR_CRITICAL);

    // Antigravity 1M physical window with 512K (524,288) observed auto-compact threshold at 473K used:
    // ring and alert tier use the 512K compaction ceiling (~90.2%, critical), while keeping 1M maxTokens.
    const calibrated = deriveComposerTelemetry({
      contextWindow: {
        usedTokens: 473_000,
        maxTokens: 1_048_576,
        autoCompactThreshold: 524_288,
        autoCompactThresholdSource: "observed",
      },
    });
    expect(calibrated.contextUsage?.label).toBe("90%");
    expect(calibrated.contextUsage?.precisePercentLabel).toBe("90.2%");
    expect(calibrated.contextUsage?.tone).toBe("critical");
    expect(calibrated.contextUsage?.budgetTokens).toBe(524_288);
    expect(calibrated.contextUsage?.effectiveCompactAt).toBe(524_288);
    expect(calibrated.contextUsage?.maxTokens).toBe(1_048_576);
    expect(calibrated.contextUsage?.autoCompactThresholdSource).toBe("observed");
    expect(calibrated.contextUsage?.budget).toMatchObject({
      usedPercent: 90,
      availablePercent: 10,
      space: { used: 473_000, available: 51_288 },
    });

    // Unknown maxTokens never renders a fake percentage; it exposes only used tokens.
    const unknownMax = withWindow(473_000, null);
    expect(unknownMax.visible).toBe(true);
    expect(unknownMax.contextUsage).toBeNull();
    expect(unknownMax.contextUsedOnlyTokens).toBe(473_000);
    expect(unknownMax.contextUsedOnlyLabel).toBe("473K");
  });

  it("rolls subagent token totals into the main thread while isolating subagent threads", () => {
    const telemetry = {
      turnCount: 4,
      stepCount: 20,
      totalInputTokens: 100_000,
      totalCachedInputTokens: 80_000,
      totalOutputTokens: 5_000,
      totalOutputDurationMs: 50_000,
      timedOutputTokens: 5_000,
      subagentInputTokens: 50_000,
      subagentCachedInputTokens: 45_000,
      subagentOutputTokens: 2_000,
      subagentCount: 2,
    };

    const mainModel = deriveComposerTelemetry({ telemetry, isSubagentThread: false });
    expect(mainModel.selfTokens).toBe(105_000);
    expect(mainModel.subagentTokens).toBe(52_000);
    expect(mainModel.subagentCount).toBe(2);
    expect(mainModel.totalInputTokens).toBe(150_000);
    expect(mainModel.totalCachedInputTokens).toBe(125_000);
    expect(mainModel.totalOutputTokens).toBe(7_000);
    expect(mainModel.totalTokens).toBe(157_000);
    expect(mainModel.cacheHitRateLabel).toBe("83.3%");

    const childModel = deriveComposerTelemetry({ telemetry, isSubagentThread: true });
    expect(childModel.selfTokens).toBe(105_000);
    expect(childModel.subagentTokens).toBe(0);
    expect(childModel.subagentCount).toBe(0);
    expect(childModel.totalInputTokens).toBe(100_000);
    expect(childModel.totalOutputTokens).toBe(5_000);
    expect(childModel.totalTokens).toBe(105_000);
    expect(childModel.cacheHitRateLabel).toBe("80.0%");
  });

  it("uses only measured outputDurationMs for tok/s and never fakes tok/s from wall duration or total durationMs", () => {
    const timed = deriveComposerTelemetry({
      telemetry: {
        turnCount: 2,
        stepCount: 4,
        totalInputTokens: 10_000,
        totalCachedInputTokens: 0,
        totalOutputTokens: 1_000,
        totalOutputDurationMs: 2_000,
        timedOutputTokens: 200,
      },
      providerTurns: [
        {
          id: turnId("turn-active"),
          status: "running",
          ordinal: 3,
          tokenUsage: {
            usedTokens: 5_000,
            outputTokens: 300,
            durationMs: 4_000,
            ttftMs: 420,
            updatedAt: "2026-01-01T00:01:00Z",
          },
        },
      ],
    });
    expect(timed.timedOutputTokens).toBe(200);
    expect(timed.tokensPerSecondLabel).toBe("100.0");
    expect(timed.latestTtftMs).toBe(420);
    expect(timed.averageTtftMs).toBe(420);

    const wallDurationOnlyTurn = deriveComposerTelemetry({
      telemetry: {
        turnCount: 1,
        stepCount: 1,
        totalInputTokens: 5_000,
        totalCachedInputTokens: 0,
        totalOutputTokens: 150,
        totalOutputDurationMs: 0,
      },
      providerTurns: [
        {
          id: turnId("turn-pure"),
          status: "completed",
          ordinal: 1,
          startedAt: "2026-01-01T00:00:00.000Z",
          completedAt: "2026-01-01T00:00:01.500Z",
          turnTokenUsage: {
            usageScope: "main_agent",
            usageStatus: "complete",
            inputTokens: 5_000,
            outputTokens: 150,
            durationMs: 1_500,
            ttftMs: 250,
            hasSubagents: false,
          },
          tokenUsage: {
            usedTokens: 5_150,
            outputTokens: 150,
            durationMs: 1_500,
            updatedAt: "2026-01-01T00:00:01.500Z",
          },
        },
      ],
      turnItems: [
        { type: "assistant_message", providerTurnId: turnId("turn-pure"), status: "completed" },
      ],
    });
    expect(wallDurationOnlyTurn.tokensPerSecondLabel).toBeNull();
    expect(wallDurationOnlyTurn.totalOutputDurationMs).toBe(0);
    expect(wallDurationOnlyTurn.latestTtftMs).toBe(250);

    const blockedByTool = deriveComposerTelemetry({
      telemetry: {
        turnCount: 1,
        stepCount: 2,
        totalInputTokens: 5_000,
        totalCachedInputTokens: 0,
        totalOutputTokens: 150,
        totalOutputDurationMs: 0,
      },
      providerTurns: [
        {
          id: turnId("turn-tool"),
          status: "completed",
          ordinal: 1,
          startedAt: "2026-01-01T00:00:00.000Z",
          completedAt: "2026-01-01T00:00:05.000Z",
          tokenUsage: {
            usedTokens: 5_150,
            outputTokens: 150,
            updatedAt: "2026-01-01T00:00:05.000Z",
          },
        },
      ],
      turnItems: [
        { type: "command_execution", providerTurnId: turnId("turn-tool"), status: "completed" },
      ],
    });
    expect(blockedByTool.tokensPerSecondLabel).toBeNull();

    // Server telemetry with timedOutputTokens already includes measured output duration; client must not add it again.
    const serverAlreadyCountedTiming = deriveComposerTelemetry({
      telemetry: {
        turnCount: 2,
        stepCount: 2,
        totalInputTokens: 10_000,
        totalCachedInputTokens: 0,
        totalOutputTokens: 1_000,
        totalOutputDurationMs: 35_000,
        timedOutputTokens: 1_000,
      },
      providerTurns: [
        {
          id: turnId("turn-fallback-settled"),
          status: "completed",
          ordinal: 1,
          startedAt: "2026-01-01T00:00:00.000Z",
          completedAt: "2026-01-01T00:00:30.000Z",
          tokenUsage: {
            usedTokens: 5_500,
            outputTokens: 500,
            updatedAt: "2026-01-01T00:00:30.000Z",
          },
        },
      ],
    });
    expect(serverAlreadyCountedTiming.totalOutputDurationMs).toBe(35_000);
    expect(serverAlreadyCountedTiming.timedOutputTokens).toBe(1_000);
    expect(serverAlreadyCountedTiming.tokensPerSecondLabel).toBe("28.6");

    const rolledBackTurnFiltered = deriveComposerTelemetry({
      providerTurns: [
        {
          id: turnId("turn-rb"),
          status: "rolled_back",
          ordinal: 1,
          turnTokenUsage: {
            usageScope: "main_agent",
            usageStatus: "complete",
            inputTokens: 1_000,
            outputTokens: 200,
            outputDurationMs: 1_000,
            ttftMs: 999,
            hasSubagents: false,
          },
        },
        {
          id: turnId("turn-live"),
          status: "running",
          ordinal: 2,
          turnTokenUsage: {
            usageScope: "main_agent",
            usageStatus: "partial",
            outputTokens: 200,
            outputDurationMs: 2_000,
            ttftMs: 180,
            hasSubagents: false,
          },
        },
      ],
      turnItems: [
        { type: "command_execution", providerTurnId: turnId("turn-rb"), status: "running" },
        { type: "assistant_message", providerTurnId: turnId("turn-live"), status: "running" },
      ],
    });
    expect(rolledBackTurnFiltered.turnCount).toBe(1);
    expect(rolledBackTurnFiltered.stepCount).toBe(1);
    expect(rolledBackTurnFiltered.tokensPerSecondLabel).toBe("100.0");
    expect(rolledBackTurnFiltered.latestTtftMs).toBe(180);
    expect(rolledBackTurnFiltered.averageTtftMs).toBe(180);
  });

  it("merges telemetry.compactionCount with completed compaction items", () => {
    const tokenUsage = { usedTokens: 500, inputTokens: 500, updatedAt: "2026-06-01T12:00:00Z" };
    expect(
      deriveComposerTelemetry({
        runs: [{ id: "old", status: "rolled_back" }],
        providerTurns: [
          { id: turnId("old"), runId: "old", ordinal: 1, status: "running", tokenUsage },
        ],
        liveTokenUsage: tokenUsage,
        turnItems: [
          { type: "compaction", runId: "old", providerTurnId: null, status: "completed" },
          { type: "compaction", runId: null, providerTurnId: null, status: "completed" },
          { type: "command_execution", runId: "old", providerTurnId: null, status: "running" },
        ],
      }),
    ).toMatchObject({ compactionCount: 1, turnCount: 0, stepCount: 0, totalTokens: 0 });
    expect(
      deriveComposerTelemetry({
        turnItems: [{ type: "compaction", providerTurnId: null, status: "running" }],
      }).compactionCount,
    ).toBe(0);

    expect(
      deriveComposerTelemetry({
        telemetry: {
          turnCount: 3,
          stepCount: 5,
          totalInputTokens: 1_000,
          totalCachedInputTokens: 0,
          totalOutputTokens: 100,
          totalOutputDurationMs: 1_000,
          compactionCount: 1,
        },
        turnItems: [
          { type: "compaction", providerTurnId: null, status: "completed" },
          { type: "compaction", providerTurnId: null, status: "completed" },
        ],
      }).compactionCount,
    ).toBe(2);
  });

  it("exposes postCompactionPending without faking 0% and clears it once new usage arrives", () => {
    const pendingInput = {
      status: "compacted_pending" as const,
      maxTokens: 1_048_576,
      beforeTokenCount: 473_000,
      compactedAt: "2026-06-01T12:00:00.000Z",
      autoCompactThreshold: 524_288,
      autoCompactThresholdSource: "observed" as const,
      compactsAutomatically: true,
    };

    const pendingModel = deriveComposerTelemetry({
      contextWindow: null,
      postCompactionPending: pendingInput,
    });
    expect(pendingModel.visible).toBe(true);
    expect(pendingModel.contextUsage).toBeNull();
    expect(pendingModel.contextUsedOnlyLabel).toBeNull();
    expect(pendingModel.postCompactionPending).toEqual({
      budget: expect.objectContaining({
        compactBudgetTokens: 524_288,
        autoCompactThresholdSource: "observed",
        modelMaxTokens: 1_048_576,
        hasReachedAutoCompact: false,
      }),
      maxTokens: 1_048_576,
      budgetTokens: 524_288,
      effectiveCompactAt: 524_288,
      autoCompactThresholdSource: "observed",
      beforeTokenCount: 473_000,
      compactedAt: "2026-06-01T12:00:00.000Z",
    });

    expect(pendingModel.compactionCount).toBeGreaterThanOrEqual(1);
    const manualOnlyPending = deriveComposerTelemetry({
      contextWindow: null,
      postCompactionPending: {
        ...pendingInput,
        compactsAutomatically: false,
      },
      presetMaxContextTokens: 256_000,
    });
    expect(manualOnlyPending.postCompactionPending).toEqual({
      budget: expect.objectContaining({
        modelMaxTokens: 1_048_576,
        presetCap: 256_000,
        compactBudgetTokens: 256_000,
        effectiveCompactAt: null,
      }),
      maxTokens: 256_000,
      budgetTokens: 256_000,
      effectiveCompactAt: null,
      autoCompactThresholdSource: null,
      beforeTokenCount: 473_000,
      compactedAt: "2026-06-01T12:00:00.000Z",
    });

    const recoveredModel = deriveComposerTelemetry({
      contextWindow: {
        usedTokens: 42_000,
        maxTokens: 1_048_576,
        autoCompactThreshold: 524_288,
        autoCompactThresholdSource: "observed",
      },
      postCompactionPending: pendingInput,
    });
    expect(recoveredModel.postCompactionPending).toBeNull();
    expect(recoveredModel.contextUsage?.label).toBe("8%");
    expect(recoveredModel.contextUsage?.budgetTokens).toBe(524_288);
  });

  it("aggregates full-thread ttftSumMs/ttftCount without double-counting active turns", () => {
    const partialWindow = deriveComposerTelemetry({
      telemetry: {
        turnCount: 10,
        stepCount: 30,
        totalInputTokens: 100_000,
        totalCachedInputTokens: 60_000,
        totalOutputTokens: 12_000,
        totalOutputDurationMs: 240_000,
        ttftSumMs: 12_000,
        ttftCount: 10,
      },
      providerTurns: [
        {
          id: turnId("turn-9"),
          ordinal: 9,
          status: "completed",
          tokenUsage: { usedTokens: 10_000, ttftMs: 500, updatedAt: "2026-06-01T12:00:00Z" },
        },
        {
          id: turnId("turn-11"),
          ordinal: 11,
          status: "running",
          tokenUsage: { usedTokens: 12_000, ttftMs: 2_300, updatedAt: "2026-06-01T12:01:00Z" },
        },
      ],
    });
    expect(partialWindow.ttftSumMs).toBe(14_300);
    expect(partialWindow.ttftCount).toBe(11);
    expect(partialWindow.averageTtftMs).toBe(1_300);
    expect(partialWindow.latestTtftMs).toBe(2_300);

    const unloadedOnly = deriveComposerTelemetry({
      telemetry: {
        turnCount: 4,
        stepCount: 8,
        totalInputTokens: 20_000,
        totalCachedInputTokens: 10_000,
        totalOutputTokens: 4_000,
        totalOutputDurationMs: 40_000,
        ttftSumMs: 0,
        ttftCount: 4,
      },
    });
    expect(unloadedOnly.ttftSumMs).toBe(0);
    expect(unloadedOnly.ttftCount).toBe(4);
    expect(unloadedOnly.averageTtftMs).toBe(0);
    expect(unloadedOnly.latestTtftMs).toBeNull();
  });

  it("tracks main-thread and subagent cacheCreationTokens separately without inflating totalTokens", () => {
    const main = deriveComposerTelemetry({
      telemetry: {
        turnCount: 2,
        stepCount: 6,
        totalInputTokens: 10_000,
        totalCachedInputTokens: 4_000,
        totalCacheCreationTokens: 2_000,
        totalOutputTokens: 1_500,
        totalOutputDurationMs: 15_000,
        subagentInputTokens: 5_000,
        subagentCachedInputTokens: 2_000,
        subagentCacheCreationTokens: 1_000,
        subagentOutputTokens: 500,
        subagentCount: 1,
      },
      providerTurns: [
        {
          id: turnId("turn-active"),
          ordinal: 3,
          status: "running",
          tokenUsage: {
            usedTokens: 4_000,
            inputTokens: 4_000,
            cachedInputTokens: 1_000,
            cacheCreationTokens: 600,
            outputTokens: 300,
            updatedAt: "2026-06-01T12:02:00Z",
          },
        },
      ],
    });
    expect(main.selfCacheCreationTokens).toBe(2_600);
    expect(main.subagentCacheCreationTokens).toBe(1_000);
    expect(main.totalCacheCreationTokens).toBe(3_600);
    expect(main.totalInputTokens).toBe(19_000);
    expect(main.totalTokens).toBe(21_300);

    const subagent = deriveComposerTelemetry({
      isSubagentThread: true,
      telemetry: {
        turnCount: 1,
        stepCount: 2,
        totalInputTokens: 5_000,
        totalCachedInputTokens: 2_000,
        totalCacheCreationTokens: 1_000,
        totalOutputTokens: 500,
        totalOutputDurationMs: 5_000,
        subagentCacheCreationTokens: 999,
      },
    });
    expect(subagent.selfCacheCreationTokens).toBe(1_000);
    expect(subagent.subagentCacheCreationTokens).toBe(0);
    expect(subagent.totalCacheCreationTokens).toBe(1_000);
  });
});
