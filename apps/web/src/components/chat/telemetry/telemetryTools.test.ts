import {
  MessageId,
  NodeId,
  ProviderInstanceId,
  ProviderTurnId,
  RunAttemptId,
  RunId,
  ThreadId,
  TurnItemId,
  type OrchestrationV2TurnItem,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "vite-plus/test";

import { deriveComposerTelemetry } from "../composerTelemetry.logic";
import { buildActivity } from "./telemetryActivity";
import { computeTurnsReportedCost } from "./telemetryQuota";
import { buildTelemetryStepDetail } from "./telemetryStepDetail.logic";
import { describeTool } from "./telemetryTools";

const NOW = Date.parse("2026-06-01T12:00:00.000Z");
const DT = DateTime.makeUnsafe("2026-06-01T11:55:00.000Z");
const at = (offset: number) => DateTime.makeUnsafe(NOW - 100_000 + offset);
const baseModel = deriveComposerTelemetry({});

function baseItemFields(id: string, ordinal: number, runId: RunId | null = null) {
  return {
    id: TurnItemId.make(id),
    threadId: ThreadId.make("thread-1"),
    runId,
    nodeId: NodeId.make("node-1"),
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal,
    status: "completed" as const,
    title: null,
    startedAt: null,
    completedAt: null,
    updatedAt: DT,
  };
}

describe("telemetryTools omitted parity", () => {
  it("marks dynamic_tool with summarized input as omitted consistently across describeTool, buildActivity, and step detail", () => {
    const runId = RunId.make("run-1");
    const turnId = ProviderTurnId.make("turn-1");
    const summarizedTool: Extract<OrchestrationV2TurnItem, { type: "dynamic_tool" }> = {
      ...baseItemFields("dyn-sum", 1, runId),
      providerTurnId: turnId,
      type: "dynamic_tool",
      toolName: "read_file",
      input: { truncated: true, summary: "48 KB args omitted" },
      output: { content: [{ type: "text", text: "ok" }] },
    };
    const normalTool: Extract<OrchestrationV2TurnItem, { type: "dynamic_tool" }> = {
      ...baseItemFields("dyn-ok", 2, runId),
      providerTurnId: turnId,
      type: "dynamic_tool",
      toolName: "read_file",
      input: { path: "src/app.ts" },
      output: { content: [{ type: "text", text: "ok" }] },
    };
    const omittedCmd: Extract<OrchestrationV2TurnItem, { type: "command_execution" }> = {
      ...baseItemFields("cmd-omit", 3, runId),
      providerTurnId: turnId,
      type: "command_execution",
      input: "git status",
      outputOmitted: true,
      exitCode: 0,
    };

    expect(describeTool(summarizedTool).omitted).toBe(true);
    expect(describeTool(normalTool).omitted).toBe(false);
    expect(describeTool(omittedCmd).omitted).toBe(true);

    const activity = buildActivity({
      model: baseModel,
      now: NOW,
      providerTurns: [{ id: turnId, ordinal: 1, status: "completed" }],
      turnItems: [summarizedTool, normalTool, omittedCmd],
    });
    const readBucket = activity.toolDistribution.find((b) => b.id === "file_read_search");
    expect(readBucket?.omittedCount).toBe(1);
    const callRow = readBucket?.calls.find((c) => c.itemId === "dyn-sum");
    expect(callRow?.omitted).toBe(true);
    const topStep = activity.topTokenSteps.find((s) => s.itemId === "dyn-sum");
    expect(topStep?.omitted).toBe(true);

    const detail = buildTelemetryStepDetail(summarizedTool, {
      itemId: summarizedTool.id,
      stepOrdinal: 1,
      turnOrdinal: 1,
      bucketId: "file_read_search",
      toolName: "read_file",
      label: "read_file",
      durationMs: null,
      estimatedTokens: callRow?.estimatedTokens ?? 0,
      failed: false,
      exitCode: null,
      omitted: callRow?.omitted,
      jumpTarget: callRow!.jumpTarget,
    });
    expect(detail.omitted).toBe(callRow?.omitted);
  });
});

describe("computeTurnsReportedCost localCommand exclusion", () => {
  it("excludes localCommand turns from reported cost and missingReport", () => {
    const turns = [
      {
        id: ProviderTurnId.make("t-model"),
        ordinal: 1,
        status: "completed" as const,
        turnTokenUsage: {
          usageScope: "main_agent" as const,
          usageStatus: "complete" as const,
          inputTokens: 1_000,
          outputTokens: 200,
          totalCostUsd: 0.12,
          hasSubagents: false,
        },
      },
      {
        id: ProviderTurnId.make("t-local-unpriced"),
        ordinal: 2,
        status: "completed" as const,
        turnTokenUsage: {
          usageScope: "main_agent" as const,
          usageStatus: "complete" as const,
          inputTokens: 500,
          outputTokens: 50,
          localCommand: true,
          hasSubagents: false,
        },
      },
      {
        id: ProviderTurnId.make("t-local-priced"),
        ordinal: 3,
        status: "completed" as const,
        tokenUsage: {
          usedTokens: 500,
          inputTokens: 400,
          outputTokens: 100,
          totalCostUsd: 0.99,
          updatedAt: "2026-06-01T12:00:00.000Z",
        },
        turnTokenUsage: {
          usageScope: "main_agent" as const,
          usageStatus: "complete" as const,
          inputTokens: 400,
          outputTokens: 100,
          totalCostUsd: 0.88,
          localCommand: true,
          hasSubagents: false,
        },
      },
    ];

    expect(computeTurnsReportedCost(turns, turns, undefined, false)).toEqual({
      turnsReportedCostUsd: 0.12,
      missingReport: false,
    });
  });
});

describe("buildActivity providerTurn runId resolution and anomaly deduplication", () => {
  it("resolves runId via turn items and activeAttemptId to suppress false cache_drop and duplicate terminal anomalies", () => {
    const run1 = RunId.make("run-1");
    const run2 = RunId.make("run-2");
    const run3 = RunId.make("run-3");
    const run4 = RunId.make("run-4");
    const att3 = RunAttemptId.make("att-3");
    const t1 = ProviderTurnId.make("t-1");
    const t2 = ProviderTurnId.make("t-2");
    const t3 = ProviderTurnId.make("t-3");
    const t4 = ProviderTurnId.make("t-4");
    const instanceId = ProviderInstanceId.make("claude-code");
    const usage = (cached: number) => ({
      usedTokens: 20_000,
      inputTokens: 10_000,
      cachedInputTokens: cached,
      updatedAt: "2026-06-01T12:00:00.000Z",
    });

    const activity = buildActivity({
      model: baseModel,
      now: NOW,
      runs: [{ id: run3, status: "failed", activeAttemptId: att3 }],
      providerTurns: [
        {
          id: t1,
          ordinal: 1,
          status: "completed",
          startedAt: at(0),
          completedAt: at(5_000),
          tokenUsage: usage(9_000),
        },
        {
          id: t2,
          ordinal: 2,
          status: "completed",
          startedAt: at(10_000),
          completedAt: at(15_000),
          tokenUsage: usage(1_000),
        },
        {
          id: t3,
          ordinal: 3,
          status: "failed",
          runAttemptId: att3,
          startedAt: at(20_000),
          completedAt: at(25_000),
        },
        {
          id: t4,
          ordinal: 4,
          status: "interrupted",
          startedAt: at(30_000),
          completedAt: at(35_000),
        },
      ],
      turnItems: [
        {
          ...baseItemFields("m1", 1, run1),
          type: "assistant_message",
          messageId: MessageId.make("m1"),
          providerTurnId: t1,
          hasAssistantText: true,
          streaming: false,
        },
        {
          ...baseItemFields("u2", 2, run2),
          type: "user_message",
          messageId: MessageId.make("u2"),
          inputIntent: "turn_start",
          createdBy: "user",
          creationSource: "web",
          text: "switch",
          attachments: [],
          modelSwitch: {
            from: { instanceId, model: "claude-sonnet-4" },
            to: { instanceId, model: "claude-opus-4" },
          },
        },
        {
          ...baseItemFields("m2", 3, run2),
          type: "assistant_message",
          messageId: MessageId.make("m2"),
          providerTurnId: t2,
          hasAssistantText: true,
          streaming: false,
        },
        {
          ...baseItemFields("err-run", 4, run3),
          type: "error",
          failure: {
            class: "provider_error",
            code: "rate_limit",
            message: "limit hit",
            retryable: false,
          },
        },
        {
          ...baseItemFields("err-turn", 5, run3),
          type: "error",
          providerTurnId: t3,
          failure: {
            class: "provider_error",
            code: "rate_limit",
            message: "limit hit",
            retryable: false,
          },
        },
        {
          ...baseItemFields("cmd-int", 6, run4),
          type: "command_execution",
          status: "interrupted",
          input: "vp test",
        },
        {
          ...baseItemFields("m4", 7, run4),
          type: "assistant_message",
          messageId: MessageId.make("m4"),
          providerTurnId: t4,
          streaming: false,
        },
      ],
    });

    expect(activity.turnTrends.map((t) => [t.turnOrdinal, t.warning])).toEqual([
      [1, false],
      [2, false],
    ]);
    expect(activity.anomalies.counts).toMatchObject({
      cache_drop: 0,
      error: 1,
      failed: 0,
      interrupted: 1,
    });
    expect(activity.anomalies.items.filter((a) => a.kind === "interrupted")).toHaveLength(1);
    expect(activity.anomalies.items.find((a) => a.kind === "interrupted")?.id).toBe(
      "interrupted:item:cmd-int",
    );
  });

  it("deduplicates turn-first then run-level errors and suppresses failed turn via activeAttemptId with no turn items", () => {
    const runDup = RunId.make("run-dup");
    const runOnly = RunId.make("run-only");
    const attOnly = RunAttemptId.make("att-only");
    const tDup = ProviderTurnId.make("t-dup");
    const tOnly = ProviderTurnId.make("t-only");
    const failure = {
      class: "provider_error" as const,
      code: "503",
      message: "overloaded",
      retryable: false,
    };

    const activity = buildActivity({
      model: baseModel,
      now: NOW,
      runs: [{ id: runOnly, status: "failed", activeAttemptId: attOnly }],
      providerTurns: [
        { id: tDup, ordinal: 1, status: "failed", startedAt: at(0), completedAt: at(5_000) },
        {
          id: tOnly,
          ordinal: 2,
          status: "failed",
          runAttemptId: attOnly,
          startedAt: at(6_000),
          completedAt: at(10_000),
        },
      ],
      turnItems: [
        {
          ...baseItemFields("err-turn-first", 1, runDup),
          type: "error",
          providerTurnId: tDup,
          failure,
        },
        { ...baseItemFields("err-run-second", 2, runDup), type: "error", failure },
        {
          ...baseItemFields("err-only-run", 3, runOnly),
          type: "error",
          failure: { ...failure, message: "gateway down" },
        },
      ],
    });

    expect(activity.anomalies.counts).toMatchObject({
      error: 2,
      failed: 0,
    });
  });
});
