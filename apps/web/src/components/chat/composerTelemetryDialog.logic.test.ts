import {
  CheckpointId,
  CheckpointScopeId,
  ComposerContextId,
  MessageId,
  NodeId,
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderTurnId,
  RunId,
  RuntimeRequestId,
  ThreadId,
  TurnItemId,
  type OrchestrationV2Subagent,
  type OrchestrationV2TurnItem,
  type ServerProvider,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "vite-plus/test";

import {
  CONTEXT_USAGE_COLOR_CRITICAL,
  CONTEXT_USAGE_COLOR_NORMAL,
  CONTEXT_USAGE_COLOR_WARNING,
} from "./ContextUsageMiniPill";
import { deriveComposerTelemetry } from "./composerTelemetry.logic";
import { deriveComposerTelemetryDialogModel } from "./composerTelemetryDialog.logic";
import { workEntryDisplayLabel } from "./MessagesTimeline.logic";

const NOW = Date.parse("2026-06-01T12:00:00.000Z");
const DT = DateTime.makeUnsafe("2026-06-01T11:55:00.000Z");
const at = (offset: number) => DateTime.makeUnsafe(NOW - 10_000 + offset);
const base = { model: deriveComposerTelemetry({}), now: NOW };
const retry = { attempt: 1, maxAttempts: 3, retryDelayMs: 100 };

const baseItemFields = (id: string, ordinal: number) => ({
  id: TurnItemId.make(id),
  threadId: ThreadId.make("thread-1"),
  runId: null,
  nodeId: null,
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
});

function makeProvider(
  instanceId: string,
  driver: string,
  displayName: string,
  usageLimits?: ServerProvider["usageLimits"],
): ServerProvider {
  return {
    instanceId: ProviderInstanceId.make(instanceId),
    driver: ProviderDriverKind.make(driver),
    displayName,
    enabled: true,
    installed: true,
    version: "1.0.0",
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "2026-06-01T11:59:00.000Z",
    models: [],
    slashCommands: [],
    skills: [],
    ...(usageLimits ? { usageLimits } : {}),
  };
}

describe("deriveComposerTelemetryDialogModel", () => {
  it("clamps the ratio at auto-compact while retaining actual usage in the summary", () => {
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      presetMaxContextTokens: 700_000,
      contextWindow: {
        usedTokens: 530_000,
        maxTokens: 1_000_000,
        autoCompactThreshold: 521_500,
        autoCompactThresholdSource: "observed",
      },
    });
    expect(dialog.context).toMatchObject({
      ratio: 1,
      percent: 100,
      precisePercentLabel: "100.0%",
      availableTokens: 0,
      availablePercent: 0,
      modelMaxTokens: 1_000_000,
      presetCap: 700_000,
      usesPresetCap: true,
      hasReachedCompactBudget: true,
      hasReachedAutoCompact: true,
      description: {
        overshootNotice: "Reached estimated auto-compact threshold",
        summaryTooltip: expect.stringContaining("530K / 521.5K (100%)"),
      },
    });
    expect(dialog.metricStrip.contextPercent).toBe(100);

    const halfPercent = deriveComposerTelemetryDialogModel({
      ...base,
      contextWindow: { usedTokens: 29_000, maxTokens: 200_000 },
    });
    expect(halfPercent.context.percent).toBe(15);
    expect(halfPercent.context.availablePercent).toBe(85);
    expect(halfPercent.context.percent + halfPercent.context.availablePercent).toBe(100);
    expect(halfPercent.metricStrip.contextPercent).toBe(15);
    expect(halfPercent.context.description.summaryTooltip).toBe("29K / 200K (15%)");
  });

  it("computes 0.0% cache rate when input tokens exist, context budget, and main/subagent split", () => {
    const model = deriveComposerTelemetry({
      telemetry: {
        turnCount: 3,
        stepCount: 12,
        totalInputTokens: 60_000,
        totalCachedInputTokens: 0,
        totalOutputTokens: 10_000,
        totalOutputDurationMs: 10_000,
        timedOutputTokens: 10_000,
        subagentInputTokens: 25_000,
        subagentCachedInputTokens: 0,
        subagentOutputTokens: 5_000,
        subagentCount: 2,
      },
      contextWindow: { usedTokens: 142_200, maxTokens: 200_000 },
    });

    const dialog = deriveComposerTelemetryDialogModel({
      model,
      contextWindow: {
        usedTokens: 142_200,
        maxTokens: 200_000,
        autoCompactThreshold: 170_000,
      },
      now: NOW,
    });

    expect(dialog.cacheHitRateLabel).toBe("0.0%");
    expect(dialog.context.tone).toBe("warning");
    expect(dialog.context.fillColor).toBe(CONTEXT_USAGE_COLOR_WARNING);
    expect(dialog.context.precisePercentLabel).toBe("83.6%");
    expect(dialog.context.availableTokens).toBe(27_800);
    expect(dialog.context.availablePercent).toBe(16);
    expect(dialog.metricStrip.contextPercent).toBe(84);

    expect(dialog.tokenBreakdown.showSubagentSplit).toBe(true);
    expect(dialog.tokenBreakdown.ownershipRows.map((row) => [row.id, row.tokens])).toEqual([
      ["main_thread", 70_000],
      ["subagents", 30_000],
    ]);

    const subagentDialog = deriveComposerTelemetryDialogModel({
      model: deriveComposerTelemetry({
        telemetry: {
          turnCount: 1,
          stepCount: 1,
          totalInputTokens: 0,
          totalCachedInputTokens: 0,
          totalOutputTokens: 0,
          totalOutputDurationMs: 0,
          subagentInputTokens: 10_000,
          subagentOutputTokens: 500,
        },
        isSubagentThread: true,
      }),
      isSubagentThread: true,
      now: NOW,
    });
    expect(subagentDialog.cacheHitRateLabel).toBeNull();
    expect(subagentDialog.tokenBreakdown.showSubagentSplit).toBe(false);
  });

  it("extracts usage limit windows with remaining-percent color tiers and reset countdowns", () => {
    const codex = makeProvider("codex-1", "codex", "Codex", {
      checkedAt: "2026-06-01T11:59:00.000Z",
      windows: [
        {
          id: "primary",
          kind: "session",
          label: "5h window",
          usedPercent: 40,
          resetsAt: "2026-06-01T14:30:00.000Z",
        },
        {
          id: "secondary",
          kind: "weekly",
          label: "Weekly",
          usedPercent: 80,
          resetsAt: "2026-06-03T12:00:00.000Z",
        },
      ],
    });
    const claude = makeProvider("claude-1", "claudeAgent", "Claude", {
      checkedAt: "2026-06-01T11:59:00.000Z",
      windows: [
        {
          id: "five_hour",
          kind: "session",
          label: "5h limit",
          usedPercent: 90,
          resetsAt: "2026-06-01T12:45:00.000Z",
        },
      ],
    });

    const dialog = deriveComposerTelemetryDialogModel({
      model: deriveComposerTelemetry({}),
      activeProviderInstanceId: codex.instanceId,
      providers: [codex, claude],
      usageLimitSources: [],
      now: NOW,
    });

    expect(dialog.usageLimits.cards).toHaveLength(3);
    expect(dialog.costAndQuotaHasData).toBe(true);
    expect(dialog.usageLimits.cards[0]).toMatchObject({
      windowLabel: "5h window",
      remainingPercent: 60,
      tone: "normal",
      fillColor: CONTEXT_USAGE_COLOR_NORMAL,
      resetsLabel: "resets in 2h 30m",
      showProviderLabel: true,
    });
    expect(dialog.usageLimits.cards[1]).toMatchObject({
      windowLabel: "Weekly",
      remainingPercent: 20,
      tone: "warning",
      fillColor: CONTEXT_USAGE_COLOR_WARNING,
      resetsLabel: "resets in 2d 0h",
    });
    expect(dialog.usageLimits.cards[2]).toMatchObject({
      windowLabel: "5h limit",
      remainingPercent: 10,
      tone: "critical",
      fillColor: CONTEXT_USAGE_COLOR_CRITICAL,
      resetsLabel: "resets in 45m",
    });
  });

  it("classifies tool distribution across 4 buckets and summarizes skills and compaction", () => {
    const turnItems: OrchestrationV2TurnItem[] = [
      {
        ...baseItemFields("item-1", 1),
        type: "user_message",
        creationSource: "web",
        createdBy: "user",
        messageId: MessageId.make("msg-1"),
        inputIntent: "turn_start",
        text: "Please use $brainstorming to plan this change",
        attachments: [],
      },
      { ...baseItemFields("item-2", 2), type: "file_search", pattern: "telemetry", results: [] },
      { ...baseItemFields("item-3", 3), type: "command_execution", input: "vp test", output: "ok" },
      {
        ...baseItemFields("item-4", 4),
        type: "file_change",
        fileName: "src/app.ts",
        additions: 18,
        deletions: 4,
      },
      {
        ...baseItemFields("item-5", 5),
        type: "dynamic_tool",
        toolName: "mcp_github_get_pr",
        input: { number: 42 },
        output: { title: "PR" },
      },
      {
        ...baseItemFields("item-6", 6),
        type: "subagent",
        subagentId: NodeId.make("sub-1"),
        origin: "app_owned",
        driver: ProviderDriverKind.make("codex"),
        providerInstanceId: ProviderInstanceId.make("codex-1"),
        childThreadId: null,
        prompt: "inspect",
        result: "done",
      },
      {
        ...baseItemFields("item-7", 7),
        type: "compaction",
        driver: ProviderDriverKind.make("codex"),
        beforeTokenCount: 150_000,
        afterTokenCount: 45_000,
      },
    ];
    const subagents: OrchestrationV2Subagent[] = [
      {
        id: NodeId.make("sub-1"),
        threadId: ThreadId.make("thread-1"),
        runId: null,
        parentNodeId: NodeId.make("root"),
        origin: "app_owned",
        createdBy: "agent",
        driver: ProviderDriverKind.make("codex"),
        providerInstanceId: ProviderInstanceId.make("codex-1"),
        providerThreadId: null,
        childThreadId: null,
        nativeTaskRef: null,
        prompt: "inspect",
        title: "Scout",
        model: null,
        status: "completed",
        result: "done",
        startedAt: null,
        completedAt: null,
        updatedAt: DT,
      },
    ];

    const dialog = deriveComposerTelemetryDialogModel({
      model: deriveComposerTelemetry({ turnItems }),
      turnItems,
      subagents,
      skills: [
        {
          name: "brainstorming",
          displayName: "Brainstorming",
          path: "/skills/brainstorming/SKILL.md",
          enabled: true,
        },
        { name: "disabled-skill", path: "/skills/disabled/SKILL.md", enabled: false },
      ],
      now: NOW,
    });

    expect(dialog.toolDistribution.map((bucket) => [bucket.id, bucket.count])).toEqual([
      ["file_read_search", 1],
      ["terminal_commands", 1],
      ["code_edits_writes", 1],
      ["subagents_mcp", 2],
    ]);
    expect(dialog.toolDistribution[2]).toMatchObject({ additions: 18, deletions: 4 });
    expect(dialog.skillsAndCompaction.enabledSkillNames).toEqual(["Brainstorming"]);
    expect(dialog.skillsAndCompaction.triggeredSkillNames).toEqual(["Brainstorming"]);
    expect(dialog.skillsAndCompaction.latestCompaction).toEqual({
      beforeTokenCount: 150_000,
      afterTokenCount: 45_000,
      savedTokens: 105_000,
      savedPercentLabel: "70%",
    });
    const child = {
      ...subagents[0]!,
      startedAt: at(100),
      completedAt: at(500),
      status: "failed" as const,
      connectionRetry: retry,
      resultOmitted: true as const,
    };
    const failed = deriveComposerTelemetryDialogModel({
      ...base,
      turnItems,
      subagents: [child, child],
    });
    expect(failed.subagentRows).toMatchObject([
      { subagent: child, durationMs: 400, statusGroup: "failed" },
    ]);
    const childThreadId = ThreadId.make("local");
    const grouped = deriveComposerTelemetryDialogModel({
      ...base,
      runs: [{ id: "old", status: "rolled_back" }],
      loadedSubagentTokensByThreadId: new Map([[childThreadId, 123]]),
      subagents: [
        { ...subagents[0]!, title: "Wave 1 - Inspect" },
        { ...child, id: NodeId.make("failed"), title: "Wave 1 - Implement" },
        {
          ...child,
          id: NodeId.make("active"),
          status: "waiting",
          title: "Wave 1 - Index",
          completedAt: null,
          childThreadId,
        },
        { ...child, id: NodeId.make("old"), runId: RunId.make("old") },
      ],
    });
    expect(grouped.subagentRows.map((r) => [r.displayTitle, r.totalTokens])).toEqual([
      ["Index", 123],
      ["Implement", null],
      ["Inspect", null],
    ]);
    expect(grouped.subagentsSummary).toMatchObject({
      maxRowTokens: 123,
      hideTokenColumn: true,
      totalCount: 3,
      runningCount: 1,
      failedCount: 1,
      completedCount: 1,
    });
    expect(grouped.header).toMatchObject({
      status: "running",
      activeActionKind: "subagent",
      activeStepElapsedMs: 9900,
    });
    expect(failed.toolDistribution[3]).toMatchObject({
      count: 2,
      failedCount: 1,
      omittedCount: 1,
      tools: expect.arrayContaining([expect.objectContaining({ name: "subagent", count: 1 })]),
      topObjects: expect.arrayContaining([
        expect.objectContaining({ label: "Scout", status: "failed" }),
      ]),
    });
    expect(failed.anomalies.counts).toMatchObject({ failed: 1, retry: 1, tool_failure: 0 });
    const unnamed = deriveComposerTelemetryDialogModel({
      ...base,
      subagents: [{ ...child, title: null, prompt: "", result: null }],
    });
    expect(unnamed.anomalies.items).toContainEqual(
      expect.objectContaining({ kind: "failed", title: "", message: "" }),
    );
    expect(
      deriveComposerTelemetryDialogModel({ ...base, isSubagentThread: true, subagents: [child] })
        .subagentRows,
    ).toEqual([]);
  });

  it("keeps unmeasured compactions, links turns and warns only at cache thresholds", () => {
    const turn = (ordinal: number, cachedInputTokens: number, inputTokens = 10000) => ({
      id: ProviderTurnId.make(String(ordinal)),
      ordinal,
      status: "completed" as const,
      tokenUsage: {
        usedTokens: 30000,
        maxTokens: 60000,
        updatedAt: "2026-06-01T11:55:00Z",
        inputTokens,
        cachedInputTokens,
      },
    });
    const compact = {
      ...baseItemFields("c", 22),
      type: "compaction" as const,
      driver: null,
      providerTurnId: turn(4, 0).id,
    };
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      providerTurns: [
        turn(6, 3999),
        turn(3, 9000),
        {
          ...turn(4, 9000),
          turnTokenUsage: {
            usageScope: "main_agent",
            usageStatus: "complete",
            inputTokens: 10000,
            cachedInputTokens: 6500,
            outputTokens: 8,
            hasSubagents: false,
          },
        },
        turn(5, 4000, 9999),
        turn(7, 4000),
        {
          ...turn(9, 2000),
          turnTokenUsage: {
            usageScope: "main_agent",
            usageStatus: "complete",
            inputTokens: 50000,
            outputTokens: 8,
            hasSubagents: false,
          },
        },
        { id: ProviderTurnId.make("empty"), ordinal: 8, status: "pending" },
      ],
      turnItems: [
        { ...compact, id: TurnItemId.make("last"), ordinal: 23, trigger: "auto" },
        { ...compact, id: TurnItemId.make("running"), ordinal: 24, status: "running" },
        {
          ...compact,
          trigger: "manual",
          beforeTokenCount: 200,
          afterTokenCount: 50,
          summary: "first",
          completedAt: at(100),
        },
      ],
    });
    expect(dialog.compactionHistory).toMatchObject([
      {
        trigger: "manual",
        turnOrdinal: 4,
        completedAtMs: NOW - 9900,
        summary: "first",
        savedTokens: 150,
        savedPercentLabel: "75%",
      },
      { trigger: "auto", savedTokens: null },
    ]);
    expect(dialog.skillsAndCompaction.latestCompaction).toMatchObject({
      beforeTokenCount: null,
      savedTokens: null,
    });
    expect(dialog.turnTrends.map((t) => [t.turnOrdinal, t.warning])).toEqual([
      [3, false],
      [4, false],
      [5, false],
      [6, false],
      [7, false],
      [9, false],
    ]);
    expect(dialog.turnTrends.at(-1)?.cacheHitPercent).toBeNull();
    expect(dialog.turnTrends[1]).toMatchObject({
      cachedInputTokens: 6500,
      uncachedInputTokens: 3500,
      hasAnomaly: false,
      anomalyCount: 0,
    });
    expect(dialog.turnTrends.at(-1)?.uncachedInputTokens).toBeNull();
    expect(dialog.anomalies).toMatchObject({ hasAnySignal: false, capsules: { cacheDrops: 0 } });
    const thresholds = deriveComposerTelemetryDialogModel({
      ...base,
      providerTurns: [
        turn(1, 3600, 4000),
        turn(2, 2800, 4000),
        turn(3, 0, 3999),
        turn(4, 1999, 4000),
      ],
    });
    expect(thresholds.turnTrends.map((row) => row.warning)).toEqual([false, false, false, true]);
    expect(thresholds.turnTrends.at(-1)?.cacheDropPoints).toBeCloseTo(20.025);
    expect(thresholds.turnTrends[0]?.jumpTarget.unloaded).toBe(true);
    expect(dialog.turnTrends[1]).toMatchObject({
      usedTokens: 30000,
      outputTokens: 8,
      totalTurnTokens: 10008,
      cacheDropPoints: 25,
      jumpTarget: { turnItemId: "c", unloaded: false },
      cacheHitPercent: 65,
      compacted: true,
    });
  });

  it("keeps earlier compaction evidence when rolled back activity is still loaded", () => {
    const runId = RunId.make("old");
    const telemetry = {
      turnCount: 7,
      stepCount: 10,
      totalInputTokens: 0,
      totalCachedInputTokens: 0,
      totalOutputTokens: 0,
      totalOutputDurationMs: 0,
      compactionCount: 3,
      latestCompaction: {
        itemId: TurnItemId.make("previous"),
        runId: null,
        completedAt: DT,
        beforeTokenCount: 1000,
        afterTokenCount: 0,
      },
    };
    const input = {
      ...base,
      telemetry,
      model: deriveComposerTelemetry({ telemetry }),
      runs: [{ id: runId, status: "rolled_back" }],
      isForkThread: true,
    };
    const dialog = deriveComposerTelemetryDialogModel({
      ...input,
      providerTurns: [{ id: ProviderTurnId.make("old"), runId, ordinal: 8, status: "failed" }],
      turnItems: [
        { ...baseItemFields("c", 1), runId, type: "compaction", driver: null },
        { ...baseItemFields("f", 2), runId, type: "file_change", fileName: "a", status: "failed" },
      ],
    });
    expect(dialog.header).toMatchObject({
      status: "idle",
      scopeKind: "fork_loaded_window",
      loadedTurnCount: 0,
    });
    expect(dialog.anomalies.totalCount).toBe(0);
    expect(dialog.toolDistribution[2]?.count).toBe(0);
    const loaded = deriveComposerTelemetryDialogModel({
      ...input,
      turnItems: [
        { ...baseItemFields("new", 4), type: "compaction", driver: null, beforeTokenCount: 50 },
      ],
    });
    expect(loaded.compaction).toMatchObject({
      loadedCount: 1,
      unloadedEarlierCount: 2,
      latest: { beforeTokenCount: 50 },
    });
    expect(loaded.skillsAndCompaction.latestCompaction?.beforeTokenCount).toBe(50);
    expect(dialog.compaction).toMatchObject({
      totalCount: 3,
      loadedCount: 0,
      unloadedEarlierCount: 3,
      latest: { savedTokens: 1000 },
    });
    const pending = deriveComposerTelemetryDialogModel({
      ...base,
      postCompactionPending: {
        status: "compacted_pending",
        beforeTokenCount: 90,
        compactedAt: "2026-06-01T12:00:00Z",
        maxTokens: 100,
        autoCompactThreshold: 80,
        autoCompactThresholdSource: "protocol",
        compactsAutomatically: true,
      },
    });
    expect(pending.context.description).toMatchObject({
      pendingLimitCaption: "Counted against provider auto-compact 80 · Model window 100",
      summaryTooltip: null,
      overshootNotice: null,
    });
    expect(pending.metricStrip.contextPercent).toBeNull();
    expect(pending.compaction).toMatchObject({ totalCount: 1, latest: { beforeTokenCount: 90 } });
    expect(pending.skillsAndCompaction.latestCompaction?.beforeTokenCount).toBe(90);
  });

  it("attributes the same skill reads shown by the timeline across mirrors and scopes", () => {
    const skills = [
      {
        name: "plan",
        enabled: true,
        scope: "project",
        path: "F:/project/.agents/skills/plan/SKILL.md",
      },
      { name: "plan", enabled: true, scope: "user", path: "C:/user/.agents/skills/plan/SKILL.md" },
      {
        name: "audit",
        enabled: false,
        scope: "plugin",
        path: "/plugins/example/skills/audit/SKILL.md.coop-disabled",
      },
      { name: "review", enabled: true, scope: "user", path: "/user/skills/review/SKILL.md" },
    ];
    const inputs = [
      { AbsolutePath: "/providers/antigravity/hash/config/skills/review/SKILL.md" },
      { TargetFile: "/F:/project/.agents/skills/plan/SKILL.md" },
      { rawInput: { locations: [{ Path: ".agents/skills/plan/SKILL.md" }] } },
      { file_path: "$HOME/.agents/skills/plan/SKILL.md" },
      { skillPath: "/plugins/example/skills/audit/SKILL.md" },
      { path: skills[2]!.path },
      { path: "src/skills/index.ts" },
      { path: "docs/SKILL.md" },
    ];
    const turnItems = inputs.map((input, index) => ({
      ...baseItemFields("read-" + index, index),
      type: "dynamic_tool" as const,
      toolName: "view_file",
      input,
    }));
    const labels = turnItems.map((item) =>
      workEntryDisplayLabel(
        {
          id: item.id,
          createdAt: DateTime.formatIso(DT),
          tone: "tool",
          label: "Read file",
          requestKind: "file-read",
          structuredPayload: item,
        },
        undefined,
      ),
    );
    const dialog = deriveComposerTelemetryDialogModel({ ...base, skills, turnItems });
    expect(labels.filter((label) => label.startsWith("Skill: "))).toEqual([
      "Skill: review",
      "Skill: plan",
      "Skill: plan",
      "Skill: plan",
      "Skill: audit",
      "Skill: audit",
    ]);
    expect(
      skills.map((skill) => dialog.skillRows.find((row) => row.skill === skill)?.count),
    ).toEqual([2, 1, 2, 1]);
    for (const name of ["plan", "audit", "review"]) {
      const rows = dialog.skillRows.filter((row) => row.skill.name === name);
      expect(rows.reduce((total, row) => total + row.count, 0)).toBe(
        labels.filter((label) => label === "Skill: " + name).length,
      );
    }
    expect(dialog.skillRows.find((row) => !row.enabled)).toMatchObject({
      key: "/plugins/example/skills/audit/skill.md.coop-disabled",
      firstTriggerTarget: { turnItemId: "read-4" },
    });
    expect(dialog.skillsSummary).toEqual({
      totalCount: 4,
      enabledCount: 3,
      disabledCount: 1,
      triggeredCount: 4,
      mainTriggeredCount: 4,
      subagentTriggeredCount: 0,
    });
  });

  it.each([
    ["/cache/plugins/coop-user-agents-skills/skills/plan/SKILL.md", "user"],
    ["/providers/antigravity/hash/config/skills/plan/SKILL.md", "user"],
    ["/home/antigravity-cli/skills/plan/SKILL.md", "user"],
    ["/cache/builtin/skills/plan/SKILL.md", "builtin"],
    [".agents/skills/plan/SKILL.md", "repo"],
    ["plan", "repo"],
  ])("resolves %s to the correct scope among namesakes", (path, expected) => {
    const skills = ["system", "plugin", "user", "builtin", "repo"].map((scope) => ({
      name: "plan",
      enabled: true,
      scope,
      path: "/" + scope + "/.agents/skills/plan/SKILL.md",
    }));
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      skills,
      turnItems: [
        {
          ...baseItemFields("read", 1),
          type: "dynamic_tool",
          toolName: path === "plan" ? "Skill" : "read_file",
          input: path === "plan" ? { skill: path } : { path },
        },
      ],
    });
    expect(dialog.skillRows.filter((row) => row.count).map((row) => row.skill.scope)).toEqual([
      expected,
    ]);
  });

  it.each([
    ["README.md", 0],
    [".agents/skills/audit/SKILL.md", 0],
    [".agents\\skills\\plan\\SKILL.md#L1", 1],
  ] as const)("deduplicates a batched skill read with %s", (second, expected) => {
    const skills = ["plan", "audit"].map((name) => ({
      name,
      enabled: true,
      path: ".agents/skills/" + name + "/SKILL.md",
    }));
    const paths = [skills[0]!.path, second];
    for (const input of [{ paths }, { locations: paths.map((path) => ({ path })) }]) {
      const dialog = deriveComposerTelemetryDialogModel({
        ...base,
        skills,
        turnItems: [
          {
            ...baseItemFields("batch", 1),
            type: "dynamic_tool",
            toolName: "read_multiple_files",
            input,
          },
        ],
      });
      expect(dialog.skillRows.reduce((sum, row) => sum + row.count, 0)).toBe(expected);
    }
  });

  it.each([
    ["plugins/coop-user-agents-skills", ".agents"],
    ["providers/antigravity/hash/config", ".gemini/config"],
    ["antigravity-cli", ".gemini/antigravity-cli"],
  ])("resolves %s among multiple user directories", (mirror, root) => {
    const skills = [".gemini/config", ".agents", ".gemini/antigravity-cli"].map((dir) => ({
      name: "plan",
      enabled: true,
      scope: "user",
      path: "~/" + dir + "/skills/plan/SKILL.md",
    }));
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      skills,
      turnItems: [
        {
          ...baseItemFields("read", 1),
          type: "dynamic_tool",
          toolName: "view_file",
          input: { path: "/" + mirror + "/skills/plan/SKILL.md" },
        },
      ],
    });
    expect(dialog.skillRows.find((row) => row.count)?.skill.path).toBe(
      "~/" + root + "/skills/plan/SKILL.md",
    );
  });

  it("uses the same read tools in telemetry and timeline labels", () => {
    const path = ".agents/skills/plan/SKILL.md";
    const readers = [
      "Read",
      "read_file",
      "readfile",
      "read_text_file",
      "view",
      "view_file",
      "client_view_file",
      "open",
      "open_file",
      "cat",
      "get_file",
      "load_file",
      "fetch_file",
      "inspect_file",
      "show_file",
      "fs_get",
      "fs_read_text_file",
    ];
    const others = [
      "write_to_file",
      "replace_file_content",
      "multi_replace_file_content",
      "create_file",
      "edit",
      "Grep",
      "grep_search",
      "find_by_name",
      "Glob",
      "preview_changes",
      "thread_update",
    ];
    for (const toolName of [...readers, ...others]) {
      const item = {
        ...baseItemFields(toolName, 1),
        type: "dynamic_tool" as const,
        toolName,
        input: { path },
      };
      const dialog = deriveComposerTelemetryDialogModel({
        ...base,
        skills: [{ name: "plan", enabled: true, path }],
        turnItems: [item],
      });
      const label = workEntryDisplayLabel(
        {
          id: item.id,
          createdAt: DateTime.formatIso(DT),
          tone: "tool",
          label: toolName,
          structuredPayload: item,
        },
        undefined,
      );
      expect(dialog.skillRows[0]?.count, toolName).toBe(Number(readers.includes(toolName)));
      expect(label === "Skill: plan", toolName).toBe(readers.includes(toolName));
    }
  });

  it("prefers explicit paths over names and counts only loaded child triggers", () => {
    const skills = [
      { name: "plan", enabled: true, scope: "project", path: "/repo/skills/plan/SKILL.md" },
      { name: "plan", enabled: true, scope: "user", path: "/home/skills/plan/SKILL.md" },
      { name: "plan", enabled: false, scope: "project", path: "/old/skills/plan/SKILL.md" },
    ];
    const childId = NodeId.make("child");
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      skills,
      turnItems: [
        {
          ...baseItemFields("spawn", 1),
          type: "subagent",
          subagentId: childId,
          origin: "app_owned",
          driver: ProviderDriverKind.make("codex"),
          providerInstanceId: ProviderInstanceId.make("codex"),
          childThreadId: null,
          prompt: "$plan",
          result: null,
        },
        {
          ...baseItemFields("main", 2),
          type: "dynamic_tool",
          toolName: "Skill",
          input: { SKILL: "Plan" },
        },
        {
          ...baseItemFields("native", 3),
          type: "dynamic_tool",
          toolName: "Skill",
          nodeId: childId,
          input: { skill: "plan", ABSOLUTEPATH: skills[1]!.path },
        },
        {
          ...baseItemFields("nested", 4),
          type: "dynamic_tool",
          toolName: "Read",
          parentItemId: TurnItemId.make("spawn"),
          input: { path: skills[0]!.path },
        },
      ],
    });
    expect(dialog.skillRows.map((row) => [row.count, row.mainCount, row.subagentCount])).toEqual([
      [2, 1, 1],
      [1, 0, 1],
      [0, 0, 0],
    ]);
    expect(dialog.skillsSummary).toMatchObject({
      triggeredCount: 2,
      mainTriggeredCount: 1,
      subagentTriggeredCount: 2,
    });
  });

  it("uses the injected path to disambiguate an inline name and ignores unrelated shell output", () => {
    const skills = [
      { name: "cat", path: "/repo/skills/cat/SKILL.md", scope: "project", enabled: true },
      { name: "cat", path: "/home/skills/cat/SKILL.md", scope: "user", enabled: true },
    ];
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      skills,
      turnItems: [
        {
          ...baseItemFields("inline", 1),
          type: "user_message",
          creationSource: "web",
          createdBy: "user",
          messageId: MessageId.make("m"),
          inputIntent: "turn_start",
          text: "$cat [The user invoked this skill. Follow the instructions at: /home/skills/cat/SKILL.md]",
          attachments: [],
        },
        {
          ...baseItemFields("echo", 2),
          type: "command_execution",
          input: "echo /repo/skills/cat/SKILL.md",
        },
      ],
    });
    expect(dialog.skillRows.map(({ skill, count }) => [skill.scope, count])).toEqual([
      ["user", 1],
      ["project", 0],
    ]);
  });

  it("matches shell reads and CJK inline or injected skill mentions once per item", () => {
    const path = "/home/My Skills/skills/plan/SKILL.md";
    const commands = [
      'Get-Content -Path="' + path + '"',
      "nl <~/.agents/skills/plan/SKILL.md",
      "rg pattern %USERPROFILE%/skills/plan/SKILL.md",
      "grep x $env:USERPROFILE/skills/plan/SKILL.md",
      "python -c \"open('/home/My Skills/skills/plan/SKILL.md').read()\"",
      "node -e \"require('fs').readFileSync('/home/My Skills/skills/plan/SKILL.md')\"",
    ];
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      isSubagentThread: true,
      skills: [{ name: "plan", path, enabled: true }],
      turnItems: [
        ...commands.map((input, index) => ({
          ...baseItemFields("cmd-" + index, index),
          type: "command_execution" as const,
          input,
        })),
        ...[
          "请用$plan完成",
          "/plan 分析",
          "运行“/plan”，再用'/plan'。",
          "Discussion only\n/plan",
          "[The user invoked this skill. Follow the instructions at: " + path + "]",
        ].map((text, index) => ({
          ...baseItemFields("msg-" + index, commands.length + index),
          type: "user_message" as const,
          creationSource: "web" as const,
          createdBy: "user" as const,
          messageId: MessageId.make("m-" + index),
          inputIntent: "turn_start" as const,
          text,
          attachments: [],
        })),
      ],
    });
    expect(dialog.skillRows[0]).toMatchObject({ count: 9, subagentCount: 9, mainCount: 0 });
  });

  it("counts exact skill invocations once per item across path formats", () => {
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      skills: ["plan", "planner", "idle"].map((name) => ({
        name,
        enabled: true,
        path: "/F:/Skills/" + name + "/SKILL.md",
      })),
      turnItems: [
        {
          ...baseItemFields("u", 1),
          type: "user_message",
          creationSource: "web",
          createdBy: "user",
          messageId: MessageId.make("m"),
          inputIntent: "turn_start",
          text: "$planner /planner, $plan-b /plan/other https://example.org/idle",
          attachments: [],
        },
        {
          ...baseItemFields("d", 2),
          type: "dynamic_tool",
          toolName: "Skill",
          input: { skill: "planner", args: "idle" },
        },
        {
          ...baseItemFields("r", 3),
          type: "dynamic_tool",
          toolName: "Read",
          input: { file_path: "f:\\skills\\plan\\skill.md" },
        },
        {
          ...baseItemFields("c", 4),
          type: "command_execution",
          input: "Get-Content 'F:\\Skills\\planner\\SKILL.md'",
        },
        {
          ...baseItemFields("c2", 5),
          type: "command_execution",
          input: "cat /tmp/F:/skills/idle/SKILL.md.bak",
        },
        {
          ...baseItemFields("w", 6),
          type: "dynamic_tool",
          toolName: "Write",
          input: { file_path: "F:/skills/idle/SKILL.md" },
        },
        {
          ...baseItemFields("c3", 7),
          type: "command_execution",
          input: "echo F:/skills/idle/SKILL.md",
        },
      ],
    });
    expect(dialog.skillRows.map((r) => [r.skill.name, r.count])).toEqual([
      ["planner", 3],
      ["plan", 1],
      ["idle", 0],
    ]);
  });

  it("groups edits, MCP services and searches and prioritizes failed commands in the top five", () => {
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      turnItems: [
        ...Array.from({ length: 7 }, (_, i) => ({
          ...baseItemFields("cmd" + i, i),
          type: "command_execution" as const,
          input: "cmd " + i,
          output: "x".repeat(i === 5 ? 1000 : 1),
          outputOmitted: i === 6,
          exitCode: i === 6 ? 2 : 0,
          startedAt: at(0),
          completedAt: at(i === 4 ? 900 : i === 5 ? 1 : 50),
        })),
        { ...baseItemFields("e", 7), type: "file_change", fileName: "a", additions: 5 },
        { ...baseItemFields("f", 8), type: "file_change", fileName: "a", deletions: 2 },
        { ...baseItemFields("g", 9), type: "file_change", fileName: "b" },
        { ...baseItemFields("g", 9), type: "file_change", fileName: "b" },
        {
          ...baseItemFields("m", 10),
          type: "dynamic_tool",
          toolName: "read",
          toolSource: { name: "Docs", key: "docs", kind: "integration" },
          input: {},
          outputOmitted: true,
        },
        {
          ...baseItemFields("r", 11),
          type: "dynamic_tool",
          toolName: "Read",
          input: { path: "src/a" },
        },
      ],
    });
    const [read, commands, edits, mcp] = dialog.toolDistribution;
    expect(dialog.topSlowSteps).toHaveLength(5);
    expect(dialog.topSlowSteps[0]).toMatchObject({
      sharePercent: 100,
      bucketId: "terminal_commands",
    });
    expect(dialog.topTokenSteps[0]?.sharePercent).toBe(100);
    expect(dialog.toolDistribution[1]?.maxRatioPercent).toBe(100);
    expect(dialog.topSlowSteps[0]).toMatchObject({
      itemId: "cmd4",
      stepOrdinal: 5,
      durationMs: 900,
    });
    expect(dialog.topTokenSteps[0]).toMatchObject({ itemId: "cmd5", detailLabel: "cmd 5" });
    expect(dialog.changedFiles).toMatchObject({
      totalFiles: 2,
      totalAdditions: 5,
      totalDeletions: 2,
      files: [
        { path: "b", editCount: 1 },
        { path: "a", editCount: 2, latestTurnItemId: "f" },
      ],
    });
    expect(read?.topObjects[0]).toMatchObject({ label: "src/a", fileCount: 1 });
    expect(commands).toMatchObject({ count: 7, failedCount: 1, omittedCount: 1 });
    expect(commands?.topObjects).toHaveLength(5);
    expect(commands?.topObjects).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ exitCode: 2, status: "failed" }),
        expect.objectContaining({ durationMs: 900 }),
        expect.objectContaining({ label: "cmd 5" }),
      ]),
    );
    expect(edits).toMatchObject({ count: 3, fileCount: 2, additions: 5, deletions: 2 });
    expect(edits?.topObjects[0]).toMatchObject({
      label: "a",
      count: 2,
      additions: 5,
      deletions: 2,
    });
    expect(mcp).toMatchObject({ omittedCount: 1, tools: [{ name: "Docs" }] });
    expect(dialog.toolDistribution.reduce((sum, b) => sum + b.percent, 0)).toBeCloseTo(100);
    expect(dialog.anomalies.counts.tool_failure).toBe(1);
  });

  it("marks consecutive equal arguments across tools, links failures and unions live turns", () => {
    const providerTurnId = ProviderTurnId.make("turn");
    const commands = ["git  status", " git status ", "git status", "git diff", "git status"];
    const input = {
      ...base,
      providerTurns: [
        {
          id: ProviderTurnId.make("first"),
          ordinal: 1,
          status: "completed" as const,
          startedAt: at(0),
          completedAt: at(4000),
        },
        { id: providerTurnId, ordinal: 2, status: "running" as const, startedAt: at(3000) },
      ],
      contextWindow: { usedTokens: 40, maxTokens: 100, autoCompactThreshold: 50 },
      turnItems: [
        ...commands.map((input, i) => ({
          ...baseItemFields("cmd" + i, i),
          type: "command_execution" as const,
          input,
          providerTurnId,
          exitCode: i < 3 ? 1 : 0,
        })),
        ...["F:\\src\\a", "/F:/src/a", "f:/src/a"].map((path, i) => ({
          ...baseItemFields("read" + i, i + 5),
          type: "dynamic_tool" as const,
          input: { path },
          toolName: "Read",
          providerTurnId,
        })),
        {
          ...baseItemFields("live", 8),
          type: "command_execution" as const,
          input: "git status",
          providerTurnId,
          startedAt: at(8000),
          status: "running" as const,
        },
      ],
    };
    const dialog = deriveComposerTelemetryDialogModel(input);
    expect(dialog.header).toMatchObject({
      status: "running",
      activeActionKind: "tool",
      activeActionDetail: "git status",
      activeStepElapsedMs: 2000,
    });
    expect(dialog.metricStrip).toMatchObject({ totalDurationMs: 10000, contextPercent: 80 });
    expect(dialog.toolDistribution[1]?.calls.map((c) => c.loopStreak)).toEqual([
      3,
      3,
      3,
      null,
      null,
      null,
    ]);
    expect(dialog.toolDistribution[0]?.suspectedLoopCount).toBeGreaterThan(0);
    expect(dialog.anomalies).toMatchObject({
      totalCount: 5,
      capsules: { toolFailures: 3, suspectedLoops: 2, cacheDrops: 0, otherErrors: 0 },
      dominantKind: "tool_failure",
      dominantCount: 3,
      latestTurnOrdinal: 2,
    });
    expect(dialog.anomalies.items).toContainEqual(
      expect.objectContaining({
        stepOrdinal: 2,
        jumpTarget: expect.objectContaining({ turnItemId: "cmd1", unloaded: false }),
      }),
    );
    expect(
      deriveComposerTelemetryDialogModel({ ...input, awaitingApproval: true }).header,
    ).toMatchObject({ status: "awaiting_approval", activeActionKind: "approval" });
  });

  it("distinguishes searches at the same path, stable MCP arguments and multi-file edits", () => {
    const runId = RunId.make("current");
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      turnItems: [
        ...["foo", "bar", "baz"].map((query, i) => ({
          ...baseItemFields("search" + i, i),
          type: "dynamic_tool" as const,
          input: { path: "src", query },
          toolName: "Search",
        })),
        ...[
          { a: 1, b: 2 },
          { b: 2, a: 1 },
          { a: 1, b: 2 },
        ].map((input, i) => ({
          ...baseItemFields("generic" + i, i + 3),
          type: "dynamic_tool" as const,
          input,
          toolName: "mcp__svc__lookup",
        })),
        {
          ...baseItemFields("multi", 6),
          type: "file_change",
          fileName: "patch",
          additions: 10,
          deletions: 3,
          changes: [
            { path: "F:\\src\\a", operation: "create" },
            { path: "b", operation: "update" },
          ],
        },
        {
          ...baseItemFields("edit", 7),
          type: "dynamic_tool",
          runId,
          toolName: "Edit",
          input: { file_path: "/F:/src/a" },
        },
        {
          ...baseItemFields("patch", 8),
          type: "dynamic_tool",
          toolName: "apply_patch",
          input: { pattern: "replace this text" },
        },
      ],
    });
    expect(dialog.toolDistribution[0]?.suspectedLoopCount).toBe(0);
    expect(dialog.toolDistribution[3]?.calls.map((call) => call.loopStreak)).toEqual([3, 3, 3]);
    expect(dialog.changedFiles).toMatchObject({
      totalFiles: 2,
      totalAdditions: 10,
      totalDeletions: 3,
      files: [{ editCount: 2, latestRunId: runId, latestTurnItemId: "edit" }, { path: "b" }],
    });
  });

  it("bounds the speed history and preserves unmeasured turns", () => {
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      model: { ...base.model, totalInputTokens: 40, totalCachedInputTokens: 10 },
      providerTurns: Array.from({ length: 22 }, (_, ordinal) => ({
        id: ProviderTurnId.make(String(ordinal)),
        ordinal,
        status: ordinal === 21 ? "running" : "completed",
        startedAt: at(ordinal * 300),
        completedAt: at(ordinal * 300 + 300),
        turnTokenUsage: {
          usageScope: "main_agent",
          usageStatus: "complete",
          hasSubagents: false,
          inputTokens: 10,
          outputTokens: ordinal === 18 ? 2 : ordinal === 20 ? 125 : 3,
          outputDurationMs: ordinal === 19 ? 249 : 250,
        },
      })),
    });
    expect(dialog.metricStrip.cacheHitRatePercent).toBe(25);
    expect(dialog.metricStrip.recentSpeedSeries).toEqual([...Array(17).fill(12), null, null, null]);
    expect(dialog.turnTrends.slice(18, 21).map((turn) => turn.outputDurationMs)).toEqual([
      null,
      null,
      null,
    ]);
    expect(dialog.metricStrip.timingSegments.map((s) => s.id)).toEqual([
      "model",
      "tool",
      "approval",
      "other",
    ]);
    expect(dialog.costAndQuotaHasData).toBe(false);
    expect(dialog.anomalies.hasAnySignal).toBe(false);
  });

  it("filters old timing outliers without dropping tokens, TTFT or cost from trends", () => {
    const providerTurns = [
      { outputTokens: 124, outputDurationMs: 250 },
      { outputTokens: 125, outputDurationMs: 250 },
      { outputTokens: 50, outputDurationMs: 100 },
      { outputTokens: 3.5, outputDurationMs: 300 },
      { outputTokens: 10, outputDurationMs: 250.5 },
    ].map((sample, index) => ({
      id: ProviderTurnId.make(String(index)),
      ordinal: index + 1,
      status: "completed" as const,
      startedAt: at(index * 1000),
      completedAt: at((index + 1) * 1000),
      tokenUsage: {
        ...sample,
        usedTokens: 400,
        updatedAt: "2026-06-01T12:00:00Z",
        ttftMs: 500,
        totalCostUsd: 0.25,
      },
    }));
    const model = deriveComposerTelemetry({ providerTurns });
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      model,
      historyIncomplete: true,
      providerTurns,
    });
    expect(dialog.metricStrip.recentSpeedSeries).toEqual([496, null, null, null, null]);
    expect(dialog.turnTrends.map((row) => row.outputDurationMs)).toEqual([
      250,
      null,
      null,
      null,
      null,
    ]);
    expect(dialog.turnTrends[1]).toMatchObject({ outputTokens: 125, ttftMs: 500, costUsd: 0.25 });
    expect(dialog.cost.reported).toEqual({ amount: 1.25, currency: "USD" });
    expect(dialog.timing).toMatchObject({ outputMs: 250, unattributedMs: 4750 });
    expect(dialog.metricStrip.totalDurationMs).toBe(5000);
    expect(dialog.metricStrip.timingSegments).toContainEqual({
      id: "other",
      durationMs: 4750,
      percent: 95,
    });
  });

  it("ignores checkpoint waits and stale actions with settled owners", () => {
    const runId = RunId.make("wait");
    const providerTurnId = ProviderTurnId.make("done");
    const run = { id: runId, status: "waiting", startedAt: at(0) };
    const turn = { id: providerTurnId, runId, ordinal: 1, status: "completed" as const };
    const stale = {
      ...baseItemFields("stale", 1),
      runId,
      providerTurnId,
      type: "command_execution" as const,
      input: "test",
      startedAt: at(1),
      status: "running" as const,
    };
    for (const input of [
      { runs: [run] },
      { runs: [run], providerTurns: [turn], turnItems: [stale] },
      { runs: [{ ...run, completedAt: at(9) }], turnItems: [stale] },
      {
        providerTurns: [{ ...turn, status: "running" as const, completedAt: at(9) }],
        turnItems: [stale],
      },
    ]) {
      expect(deriveComposerTelemetryDialogModel({ ...base, ...input }).header).toMatchObject({
        status: "idle",
        activeActionKind: null,
        activeStepElapsedMs: null,
      });
    }
    expect(
      deriveComposerTelemetryDialogModel({
        ...base,
        runs: [{ ...run, status: "failed" }],
        turnItems: [stale],
      }).header.status,
    ).toBe("error");
  });

  it("uses one ready checkpoint per run, preserving missing stats and the latest diff target", () => {
    const runId = RunId.make("a");
    const next = RunId.make("b");
    const id = CheckpointId.make("cp");
    const edit = {
      ...baseItemFields("edit", 1),
      type: "file_change" as const,
      runId,
      fileName: "./src\\app.ts",
    };
    const missing = deriveComposerTelemetryDialogModel({ ...base, turnItems: [edit] });
    expect(missing.changedFiles.files[0]).toMatchObject({ additions: null, deletions: null });
    expect(missing.changedFilesSummary).toMatchObject({
      hasLineStats: false,
      additions: null,
      deletions: null,
    });
    const files = [{ path: "src/app.ts", additions: 3, deletions: 2, kind: "modified" }];
    const checkpoint = {
      ...baseItemFields("check", 2),
      type: "checkpoint" as const,
      runId,
      checkpointId: id,
      scopeId: CheckpointScopeId.make("scope"),
      files,
    };
    const input = {
      ...base,
      runs: [
        { id: runId, status: "completed", checkpointId: id },
        { id: "old", status: "rolled_back" },
      ],
      turnItems: [
        { ...edit, additions: 90, deletions: 50 },
        checkpoint,
        { ...edit, ...baseItemFields("next", 3), runId: next, additions: 1, deletions: 0 },
        { ...edit, ...baseItemFields("unknown", 4), runId: next, fileName: "other" },
      ],
    };
    expect(deriveComposerTelemetryDialogModel(input).changedFilesSummary).toEqual({
      totalFiles: 2,
      additions: 4,
      deletions: 2,
      hasLineStats: true,
      isPartial: true,
    });
    const cp = { id, runId, status: "ready" as const, files: [{ ...files[0]!, additions: 10 }] };
    const dialog = deriveComposerTelemetryDialogModel({
      ...input,
      checkpoints: [
        cp,
        cp,
        { ...cp, id: CheckpointId.make("older") },
        { ...cp, id: CheckpointId.make("old"), runId: RunId.make("old") },
      ],
    });
    expect(dialog.changedFilesSummary).toMatchObject({ additions: 11, deletions: 2 });
    expect(dialog.changedFiles.files[1]).toMatchObject({
      path: edit.fileName,
      latestRunId: next,
      additions: 11,
      deletions: 2,
      editCount: 2,
    });
    const repeated = deriveComposerTelemetryDialogModel({
      ...input,
      turnItems: [edit, { ...edit, id: TurnItemId.make("again") }],
      checkpoints: [{ ...cp, filesTotal: { count: 7, additions: 22, deletions: 12 } }],
    });
    expect(repeated.changedFiles.files).toMatchObject([
      { editCount: 2, additions: 10, deletions: 2 },
    ]);
    expect(repeated.changedFilesSummary).toMatchObject({
      additions: 22,
      deletions: 12,
      isPartial: true,
    });
    const unavailable = deriveComposerTelemetryDialogModel({
      ...input,
      turnItems: [edit, checkpoint],
      checkpoints: [{ ...cp, status: "stale" }],
    });
    expect(unavailable.changedFilesSummary.hasLineStats).toBe(false);
    const scoped = deriveComposerTelemetryDialogModel({
      ...base,
      historyIncomplete: true,
      providerTurns: [
        { id: ProviderTurnId.make("recent"), runId, ordinal: 3, status: "completed" },
      ],
      checkpoints: [cp, { ...cp, id: CheckpointId.make("unloaded"), runId: next }],
    });
    expect(scoped.changedFilesSummary).toEqual({
      totalFiles: 1,
      additions: 10,
      deletions: 2,
      hasLineStats: true,
      isPartial: false,
    });
  });

  it("tracks the current action and the latest terminal state when steps are not loaded", () => {
    const runs = [{ id: "live", status: "running", startedAt: at(0) }];
    expect(deriveComposerTelemetryDialogModel({ ...base, runs }).header).toMatchObject({
      status: "idle",
      activeActionKind: null,
      activeStepElapsedMs: null,
    });
    const turn = { id: ProviderTurnId.make("live"), ordinal: 1, status: "running" as const };
    expect(
      deriveComposerTelemetryDialogModel({
        ...base,
        runs,
        providerTurns: [{ ...turn, startedAt: at(1000) }],
      }).header,
    ).toMatchObject({
      status: "running",
      activeActionKind: "thinking",
      activeStepElapsedMs: 9000,
    });
    expect(
      deriveComposerTelemetryDialogModel({
        ...base,
        runs,
        providerTurns: [turn],
      }).header.activeStepElapsedMs,
    ).toBeNull();
    const compact = {
      ...baseItemFields("active", 5),
      type: "compaction" as const,
      driver: null,
      status: "running" as const,
      startedAt: at(11_000),
    };
    expect(
      deriveComposerTelemetryDialogModel({ ...base, runs, turnItems: [compact] }).header,
    ).toMatchObject({ activeActionKind: "compacting", activeStepElapsedMs: 0 });
    expect(
      deriveComposerTelemetryDialogModel({
        ...base,
        runs,
        turnItems: [
          compact,
          {
            ...baseItemFields("approval", 6),
            type: "approval_request",
            requestKind: "command",
            requestId: RuntimeRequestId.make("approval"),
            status: "waiting",
            startedAt: at(7000),
          },
        ],
      }).header,
    ).toMatchObject({ status: "awaiting_approval", activeStepElapsedMs: 4000 });
    const failed = { id: ProviderTurnId.make("failed"), ordinal: 4, status: "failed" as const };
    const dialog = deriveComposerTelemetryDialogModel({ ...base, providerTurns: [failed] });
    expect(dialog.header.status).toBe("error");
    expect(dialog.anomalies.items[0]).toMatchObject({
      stepOrdinal: null,
      jumpTarget: {
        providerTurnId: "failed",
        turnOrdinal: 4,
        unloaded: true,
      },
    });
    expect(
      deriveComposerTelemetryDialogModel({
        ...base,
        providerTurns: [
          failed,
          {
            id: ProviderTurnId.make("recovered"),
            ordinal: 5,
            status: "completed",
          },
        ],
      }).header.status,
    ).toBe("idle");
  });

  it("keeps the latest tool status and orders compactions by completion across pages", () => {
    const compact = { type: "compaction" as const, driver: null };
    const tool = { type: "command_execution" as const, input: "check" };
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      turnItems: [
        { ...baseItemFields("active", 5), ...tool, status: "running", startedAt: at(9000) },
        { ...baseItemFields("latest", 3), ...compact, completedAt: at(8000) },
        {
          ...baseItemFields("earlier", 4),
          ...compact,
          completedAt: at(6000),
          beforeTokenCount: 80,
        },
        { ...baseItemFields("old", 1), ...tool, completedAt: at(1000), exitCode: 2 },
      ],
    });
    expect(dialog.compactionHistory.map((row) => row.id)).toEqual(["earlier", "latest"]);
    expect(dialog.skillsAndCompaction.latestCompaction?.beforeTokenCount).toBeNull();
    expect(dialog.toolDistribution[1]?.topObjects[0]).toMatchObject({
      status: "running",
      exitCode: null,
      failedCount: 1,
    });
  });

  it("uses measured output and waits from the same loaded history window", () => {
    const turn = {
      id: ProviderTurnId.make("recent"),
      ordinal: 9,
      status: "completed" as const,
      startedAt: at(5000),
      completedAt: at(10000),
      tokenUsage: { usedTokens: 30, outputDurationMs: 900, updatedAt: "2026-06-01T12:00:00Z" },
      turnTokenUsage: {
        usageScope: "main_agent" as const,
        usageStatus: "complete" as const,
        inputTokens: 20,
        outputTokens: 10,
        outputDurationMs: 1000,
        hasSubagents: false,
      },
    };
    const telemetry = {
      turnCount: 1,
      stepCount: 1,
      totalInputTokens: 20,
      totalCachedInputTokens: 0,
      totalOutputTokens: 10,
      totalOutputDurationMs: 50000,
    };
    const input = {
      ...base,
      providerTurns: [turn, turn],
      turnItems: [
        {
          ...baseItemFields("older", 1),
          type: "command_execution" as const,
          input: "old",
          startedAt: at(0),
          completedAt: at(4000),
        },
        {
          ...baseItemFields("recent", 2),
          type: "command_execution" as const,
          input: "new",
          startedAt: at(5000),
          completedAt: at(7000),
        },
        {
          ...baseItemFields("unloaded", 3),
          type: "command_execution" as const,
          input: "foreign",
          providerTurnId: ProviderTurnId.make("unloaded"),
          startedAt: at(7000),
          completedAt: at(8000),
        },
      ],
    };
    const expected = { outputMs: 1000, toolMs: 2000, otherMs: null, unattributedMs: 2000 };
    expect(
      deriveComposerTelemetryDialogModel({
        ...input,
        model: { ...input.model, totalOutputDurationMs: 1200 },
        telemetry: { ...telemetry, totalOutputDurationMs: 0 },
      }).timing.outputMs,
    ).toBe(1200);
    expect(
      deriveComposerTelemetryDialogModel({ ...input, telemetry, historyIncomplete: true }).timing,
    ).toEqual(expected);
    expect(
      deriveComposerTelemetryDialogModel({ ...input, telemetry: { ...telemetry, turnCount: 2 } })
        .timing,
    ).toEqual(expected);
    expect(
      deriveComposerTelemetryDialogModel({
        ...input,
        telemetry,
        historyIncomplete: true,
        providerTurns: [
          {
            id: turn.id,
            ordinal: 9,
            status: "completed",
            startedAt: at(5000),
            completedAt: at(10000),
          },
        ],
      }).timing,
    ).toEqual({ ...expected, outputMs: null, unattributedMs: 3000 });
  });

  it("clips waits across idle gaps and never adds TTFT to model time", () => {
    const providerTurns = [0, 6000].map((start, index) => ({
      id: ProviderTurnId.make(String(index)),
      ordinal: index + 1,
      status: "completed" as const,
      startedAt: at(start),
      completedAt: at(start + 4000),
      tokenUsage: {
        usedTokens: 500,
        updatedAt: "2026-06-01T12:00:00Z",
        outputTokens: index === 0 ? 100 : 500,
        outputDurationMs: 1000,
        ttftMs: 1800,
      },
    }));
    const telemetry = {
      turnCount: 2,
      stepCount: 2,
      totalInputTokens: 0,
      totalCachedInputTokens: 0,
      totalOutputTokens: 600,
      timedOutputTokens: 600,
      totalOutputDurationMs: 2000,
    };
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      model: deriveComposerTelemetry({ telemetry, providerTurns }),
      telemetry,
      providerTurns,
      turnItems: [
        {
          ...baseItemFields("tool", 1),
          type: "command_execution",
          input: "check",
          startedAt: at(3000),
          completedAt: at(7000),
        },
        {
          ...baseItemFields("approval", 2),
          type: "approval_request",
          requestKind: "command",
          requestId: RuntimeRequestId.make("approval"),
          startedAt: at(6500),
          completedAt: at(8000),
        },
      ],
    });
    expect(dialog.metricStrip.averageTtftMs).toBe(1800);
    expect(dialog.metricStrip.totalDurationMs).toBe(8000);
    expect(dialog.metricStrip.timingSegments).toEqual([
      { id: "model", durationMs: 1000, percent: 12.5 },
      { id: "tool", durationMs: 2000, percent: 25 },
      { id: "approval", durationMs: 1000, percent: 12.5 },
      { id: "other", durationMs: 4000, percent: 50 },
    ]);
  });

  it("unions concurrent waits, caps timing and distinguishes retries from terminal events", () => {
    const id = ProviderTurnId.make("turn");
    const telemetry = {
      turnCount: 1,
      stepCount: 1,
      totalInputTokens: 0,
      totalCachedInputTokens: 0,
      totalOutputTokens: 10,
      totalOutputDurationMs: 2000,
      estimatedCostUsd: 0.2,
      cacheSavingsUsd: 0,
    };
    const failure = {
      class: "transport_error" as const,
      message: "offline",
      code: null,
      retryable: true,
    };
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      telemetry,
      model: deriveComposerTelemetry({ telemetry }),
      contextWindow: { cost: { amount: 1, currency: "EUR" } },
      providerTurns: [
        { id, ordinal: 2, status: "interrupted", startedAt: at(0), completedAt: at(10000) },
      ],
      turnItems: [
        {
          ...baseItemFields("a", 1),
          type: "command_execution",
          input: "cmd",
          startedAt: at(0),
          completedAt: at(4000),
        },
        {
          ...baseItemFields("b", 2),
          type: "dynamic_tool",
          toolName: "read",
          input: {},
          startedAt: at(3000),
          completedAt: at(5000),
        },
        {
          ...baseItemFields("c", 3),
          type: "approval_request",
          requestKind: "command",
          requestId: RuntimeRequestId.make("req"),
          startedAt: at(4000),
          completedAt: at(8000),
        },
        {
          ...baseItemFields("d", 4),
          type: "error",
          failure,
          retry,
          title: "Network",
          providerTurnId: id,
        },
        { ...baseItemFields("e", 5), type: "error", failure },
      ],
    });
    expect(dialog.timing).toEqual({
      outputMs: 2000,
      toolMs: 5000,
      otherMs: 3000,
      unattributedMs: 0,
    });
    expect(dialog.costAndQuotaHasData).toBe(true);
    expect(dialog.metricStrip.timingSegments).toEqual([
      { id: "model", durationMs: 2000, percent: 20 },
      { id: "tool", durationMs: 5000, percent: 50 },
      { id: "approval", durationMs: 3000, percent: 30 },
    ]);
    const capped = deriveComposerTelemetryDialogModel({
      ...base,
      telemetry,
      model: deriveComposerTelemetry({ telemetry }),
      providerTurns: [
        { id, ordinal: 2, status: "completed", startedAt: at(0), completedAt: at(3000) },
      ],
      turnItems: [
        {
          ...baseItemFields("cap", 1),
          type: "command_execution",
          input: "cmd",
          startedAt: at(0),
          completedAt: at(3000),
        },
        {
          ...baseItemFields("bad", 2),
          type: "command_execution",
          input: "cmd",
          startedAt: at(9000),
          completedAt: at(0),
        },
      ],
    });
    expect(capped.timing).toEqual({
      outputMs: 2000,
      toolMs: 1000,
      otherMs: null,
      unattributedMs: 0,
    });
    expect(dialog.anomalies.counts).toMatchObject({ retry: 1, error: 1, interrupted: 1 });
    expect(dialog.anomalies.items).toContainEqual(
      expect.objectContaining({ kind: "interrupted", title: "", message: "", turnOrdinal: 2 }),
    );
    expect(dialog.anomalies.items).toContainEqual(
      expect.objectContaining({
        title: "Network",
        turnOrdinal: 2,
        kind: "retry",
        message: "offline",
        atMs: DateTime.toEpochMillis(DT),
      }),
    );
    expect(dialog.cost).toEqual({
      reported: { amount: 1, currency: "EUR" },
      estimatedCostUsd: 0.2,
      cacheSavingsUsd: 0,
    });
    expect(deriveComposerTelemetryDialogModel(base).cost).toEqual({
      reported: null,
      estimatedCostUsd: null,
      cacheSavingsUsd: null,
    });
  });

  it("treats idle subagents as settled, excludes failed writes from changedFiles, and guards post-open active steps", () => {
    const okRunId = RunId.make("run-ok");
    const failRunId = RunId.make("run-fail");
    const idleChild: OrchestrationV2Subagent = {
      id: NodeId.make("sub-idle"),
      threadId: ThreadId.make("thread-1"),
      runId: okRunId,
      parentNodeId: NodeId.make("root"),
      origin: "app_owned",
      createdBy: "agent",
      driver: ProviderDriverKind.make("cursor"),
      providerInstanceId: ProviderInstanceId.make("cursor-1"),
      providerThreadId: null,
      childThreadId: null,
      nativeTaskRef: null,
      prompt: "check docs",
      title: "Idle worker",
      model: null,
      status: "idle",
      result: "done",
      startedAt: at(1000),
      completedAt: at(3000),
      updatedAt: at(3000),
    };
    const statuses = [
      "idle",
      "pending",
      "running",
      "waiting",
      "failed",
      "completed",
      "interrupted",
      "cancelled",
    ] as const;
    const all = deriveComposerTelemetryDialogModel({
      ...base,
      model: { ...base.model, subagentCount: 18 },
      subagents: statuses.map((status, i) => ({
        ...idleChild,
        id: NodeId.make(status),
        status,
        startedAt: i === 6 ? null : at(i === 7 ? 4000 : 1000),
        completedAt: i >= 1 && i <= 3 ? null : at(3000),
      })),
    });
    expect(all.subagentsSummary).toMatchObject({
      totalCount: 8,
      runningCount: 3,
      failedCount: 1,
      completedCount: 2,
      interruptedCount: 2,
      descendantThreadCount: 18,
      hideTokenColumn: true,
      maxRowTokens: 0,
      timeline: { minStartMs: NOW - 9000, maxEndMs: NOW, spanMs: 9000 },
    });
    expect(
      all.subagentRows.filter((r) => r.statusBucket === "interrupted").map((r) => r.timelineRange),
    ).toEqual([null, null]);
    expect(all.subagentRows[0]?.timelineRange).toMatchObject({ leftPercent: 0, widthPercent: 100 });
    expect(all.subagentRows.find((r) => r.subagent.status === "idle")?.timelineRange?.endMs).toBe(
      NOW - 7000,
    );
    const background = deriveComposerTelemetryDialogModel({
      ...base,
      runs: [{ id: okRunId, status: "completed" }],
      subagents: [
        {
          ...idleChild,
          status: "waiting",
          completedAt: null,
          childThreadId: ThreadId.make("child"),
        },
        { ...idleChild, id: NodeId.make("stale"), status: "running", startedAt: at(2000) },
      ],
      loadedSubagentTokensByThreadId: new Map([["child", 20]]),
    });
    expect(background.header).toMatchObject({
      activeActionKind: "subagent",
      activeStepElapsedMs: 9000,
    });
    expect(background.subagentsSummary.hideTokenColumn).toBe(false);
    const settled = deriveComposerTelemetryDialogModel({
      ...base,
      subagents: [idleChild],
      turnItems: [
        {
          ...baseItemFields("edit-ok", 1),
          runId: okRunId,
          type: "file_change",
          fileName: "src/app.ts",
          additions: 10,
          deletions: 2,
          status: "completed",
        },
        {
          ...baseItemFields("edit-fail-same", 2),
          runId: failRunId,
          type: "file_change",
          fileName: "src/app.ts",
          additions: 99,
          deletions: 44,
          status: "failed",
        },
        {
          ...baseItemFields("edit-fail-new", 3),
          runId: failRunId,
          type: "dynamic_tool",
          toolName: "Edit",
          input: { file_path: "src/never-written.ts" },
          status: "failed",
        },
      ],
    });
    expect(
      deriveComposerTelemetryDialogModel({ ...base, subagents: [idleChild] }).header,
    ).toMatchObject({ status: "idle", activeActionKind: null });
    expect(settled.header).toMatchObject({ activeActionKind: null });
    expect(settled.subagentRows).toMatchObject([{ statusGroup: "completed", durationMs: 2000 }]);
    expect(settled.subagentsSummary).toMatchObject({
      totalCount: 1,
      runningCount: 0,
      failedCount: 0,
      completedCount: 1,
    });
    expect(settled.changedFiles).toMatchObject({
      totalFiles: 1,
      totalAdditions: 10,
      totalDeletions: 2,
      files: [
        { path: "src/app.ts", editCount: 1, latestRunId: okRunId, latestTurnItemId: "edit-ok" },
      ],
    });
    expect(settled.toolDistribution[2]).toMatchObject({
      count: 3,
      failedCount: 2,
      fileCount: 1,
      additions: 10,
      deletions: 2,
    });

    const postOpen = deriveComposerTelemetryDialogModel({
      ...base,
      providerTurns: [
        {
          id: ProviderTurnId.make("live-turn"),
          ordinal: 1,
          status: "running",
          startedAt: at(12_000),
        },
      ],
      turnItems: [
        {
          ...baseItemFields("post-open-cmd", 1),
          type: "command_execution",
          input: "vp test",
          status: "running",
          startedAt: at(12_000),
          updatedAt: at(15_000),
        },
      ],
    });
    expect(postOpen.header).toMatchObject({
      status: "running",
      activeActionKind: "tool",
      activeStepElapsedMs: 3000,
    });
    expect(postOpen.metricStrip.totalDurationMs).toBe(3000);
    expect(postOpen.toolDistribution[1]?.calls[0]?.durationMs).toBe(3000);

    const waitingRunId = RunId.make("run-waiting-stale");
    const waitingWithStaleTurn = deriveComposerTelemetryDialogModel({
      ...base,
      now: Date.parse("2026-06-01T14:28:00.000Z"),
      runs: [{ id: waitingRunId, status: "waiting", startedAt: at(0) }],
      providerTurns: [
        {
          id: ProviderTurnId.make("stale-running-turn"),
          runId: waitingRunId,
          ordinal: 1,
          status: "running",
          startedAt: at(0),
        },
      ],
    });
    expect(waitingWithStaleTurn.header).toMatchObject({
      status: "idle",
      activeActionKind: null,
      activeStepElapsedMs: null,
    });

    const absMergeRunId = RunId.make("run-abs-merge");
    const absCheckpointId = CheckpointId.make("cp-abs");
    const absMerged = deriveComposerTelemetryDialogModel({
      ...base,
      workspaceRoot: "f:/sample-workspace",
      runs: [{ id: absMergeRunId, status: "completed", checkpointId: absCheckpointId }],
      checkpoints: [
        {
          id: absCheckpointId,
          runId: absMergeRunId,
          status: "ready",
          files: [{ path: "apps/web/src/app.ts", kind: "modified", additions: 12, deletions: 5 }],
        },
      ],
      turnItems: [
        {
          ...baseItemFields("abs-edit", 1),
          runId: absMergeRunId,
          type: "file_change",
          fileName: "F:\\sample-workspace\\apps\\web\\src\\app.ts",
          status: "completed",
        },
      ],
    });
    expect(absMerged.changedFilesSummary).toMatchObject({
      totalFiles: 1,
      additions: 12,
      deletions: 5,
      hasLineStats: true,
      isPartial: false,
    });
    expect(absMerged.changedFiles.files).toMatchObject([
      { path: "apps/web/src/app.ts", editCount: 1, additions: 12, deletions: 5 },
    ]);
  });

  it("gates ineligible/unavailable provider quotas and respects allowUsageLimits=false", () => {
    const valid = makeProvider("codex-ok", "codex", "Codex", {
      checkedAt: "2026-06-01T11:59:00.000Z",
      windows: [{ id: "primary", kind: "session", label: "5h", usedPercent: 25 }],
    });
    const unavailable = {
      ...makeProvider("claude-down", "claudeAgent", "Claude", {
        checkedAt: "2026-06-01T11:59:00.000Z",
        windows: [{ id: "five_hour", kind: "session", label: "5h", usedPercent: 50 }],
      }),
      availability: "unavailable" as const,
    };
    const loggedOut = {
      ...makeProvider("cursor-out", "cursor", "Cursor", {
        checkedAt: "2026-06-01T11:59:00.000Z",
        windows: [{ id: "apiPercentUsed", kind: "session", label: "API", usedPercent: 10 }],
      }),
      auth: { status: "unauthenticated" as const },
    };
    const staleUnavailable = makeProvider("gemini-stale", "gemini", "Gemini", {
      checkedAt: "2026-06-01T11:59:00.000Z",
      windows: [{ id: "daily", kind: "session", label: "Daily", usedPercent: 80 }],
      unavailable: { reason: "probeFailed", message: "Quota probe failed" },
    });

    const filtered = deriveComposerTelemetryDialogModel({
      ...base,
      activeProviderInstanceId: valid.instanceId,
      providers: [valid, unavailable, loggedOut, staleUnavailable],
      usageLimitSources: [],
    });
    expect(filtered.usageLimits.cards.map((c) => c.key)).toEqual(["codex-ok:primary"]);

    const denied = deriveComposerTelemetryDialogModel({
      ...base,
      allowUsageLimits: false,
      activeProviderInstanceId: valid.instanceId,
      providers: [valid],
      usageLimitSources: [],
    });
    expect(denied.usageLimits).toEqual({ cards: [], unavailableMessage: null });
    expect(denied.costAndQuotaHasData).toBe(false);
  });

  it("merges reported cost, skillUsages, compactionUsage, ttftMs/outputDurationMs, and filters rolled_back turns", () => {
    const rbTurnId = ProviderTurnId.make("turn-rb");
    const t1Id = ProviderTurnId.make("turn-1");
    const t2Id = ProviderTurnId.make("turn-2");
    const telemetry = {
      turnCount: 2,
      stepCount: 2,
      totalInputTokens: 15_000,
      totalCachedInputTokens: 9_000,
      totalOutputTokens: 600,
      totalOutputDurationMs: 2_000,
      timedOutputTokens: 200,
      cacheSavingsUsd: 0.04,
      compactionCount: 1,
      compactionUsage: { inputTokens: 1_200, outputTokens: 150, cachedInputTokens: 400 },
      skillUsages: [
        { name: "repo:review", usageCount: 3, lastUsedAt: "2026-06-01T11:58:00.000Z" },
        { name: "deploy", usageCount: 2, lastUsedAt: "2026-06-01T11:59:00.000Z" },
      ],
    };
    const providerTurns = [
      {
        id: rbTurnId,
        ordinal: 1,
        status: "rolled_back" as const,
        turnTokenUsage: {
          usageScope: "main_agent" as const,
          usageStatus: "complete" as const,
          inputTokens: 9_000,
          outputTokens: 500,
          totalCostUsd: 9.99,
          ttftMs: 999,
          outputDurationMs: 1_000,
          compactionUsage: { inputTokens: 8_000, outputTokens: 800 },
          hasSubagents: false,
        },
      },
      {
        id: t1Id,
        ordinal: 2,
        status: "completed" as const,
        startedAt: at(0),
        completedAt: at(4_000),
        turnTokenUsage: {
          usageScope: "main_agent" as const,
          usageStatus: "complete" as const,
          inputTokens: 10_000,
          cachedInputTokens: 6_000,
          outputTokens: 200,
          ttftMs: 320,
          outputDurationMs: 2_000,
          totalCostUsd: 0.12,
          hasSubagents: false,
        },
      },
      {
        id: t2Id,
        ordinal: 3,
        status: "completed" as const,
        startedAt: at(4_000),
        completedAt: at(9_000),
        turnTokenUsage: {
          usageScope: "main_agent" as const,
          usageStatus: "complete" as const,
          inputTokens: 5_000,
          outputTokens: 400,
          ttftMs: 480,
          durationMs: 5_000,
          totalCostUsd: 0.08,
          hasSubagents: false,
        },
      },
    ];
    const turnItems: OrchestrationV2TurnItem[] = [
      {
        ...baseItemFields("rb-cmd", 1),
        providerTurnId: rbTurnId,
        type: "command_execution",
        input: "echo rolled back",
      },
      {
        ...baseItemFields("ok-cmd", 2),
        providerTurnId: t1Id,
        type: "command_execution",
        input: "git status",
      },
    ];
    const model = deriveComposerTelemetry({ telemetry, providerTurns, turnItems });
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      model,
      telemetry,
      providerTurns,
      turnItems,
      skills: [
        {
          name: "deploy",
          displayName: "Deploy",
          path: "/ws/.skills/deploy/SKILL.md",
          scope: "project",
          enabled: true,
        },
      ],
    });
    expect(dialog.cost.reported).toEqual({ amount: 0.2, currency: "USD" });
    expect(dialog.costAndQuotaHasData).toBe(true);
    expect(dialog.compaction.usage).toEqual({
      inputTokens: 1_200,
      outputTokens: 150,
      cachedInputTokens: 400,
      cacheCreationTokens: 0,
      totalTokens: 1_350,
    });
    expect(dialog.skillsSummary).toMatchObject({ totalCount: 2, triggeredCount: 2 });
    expect(dialog.skillRows.map((row) => [row.skill.name, row.count])).toEqual([
      ["repo:review", 3],
      ["deploy", 2],
    ]);
    expect(dialog.skillRows[0]?.lastUsedAtMs).toBe(Date.parse("2026-06-01T11:58:00.000Z"));
    expect(dialog.turnTrends).toMatchObject([
      { turnOrdinal: 2, ttftMs: 320, outputDurationMs: 2_000, costUsd: 0.12 },
      { turnOrdinal: 3, ttftMs: 480, outputDurationMs: null, costUsd: 0.08 },
    ]);
    expect(dialog.metricStrip.recentSpeedSeries).toEqual([100, null]);
    expect(dialog.metricStrip.averageTtftMs).toBe(400);
    expect(dialog.metricStrip.latestTtftMs).toBe(480);
    expect(dialog.toolDistribution[1]?.calls.map((c) => [c.itemId, c.stepOrdinal])).toEqual([
      ["ok-cmd", 1],
    ]);
  });

  it("keeps known costs visible as a lower bound alongside unpriced turns", () => {
    const telemetry = {
      turnCount: 2,
      stepCount: 2,
      totalInputTokens: 20,
      totalCachedInputTokens: 0,
      totalOutputTokens: 10,
      totalOutputDurationMs: 0,
      partialCost: { estimatedCostUsd: 0.15, cacheSavingsUsd: 0.07 },
    };
    const usage = { usedTokens: 15, inputTokens: 10, outputTokens: 5, updatedAt: "2026-06-01" };
    const known = {
      id: ProviderTurnId.make("priced"),
      ordinal: 1,
      status: "completed" as const,
      usageEstimate: { estimatedCostUsd: 0.15, cacheSavingsUsd: 0 },
      tokenUsage: usage,
    };
    const unknown = {
      id: ProviderTurnId.make("unpriced"),
      ordinal: 2,
      status: "completed" as const,
      tokenUsage: usage,
    };
    const input = { ...base, telemetry, providerTurns: [known, unknown] };
    const estimate = deriveComposerTelemetryDialogModel(input);
    expect(estimate.cost).toMatchObject({ isPartial: true, estimatedCostUsd: 0.15 });
    expect(estimate.cost.cacheSavingsUsd).toBe(0.07);
    expect(estimate.costAndQuotaHasData).toBe(true);
    const complete = deriveComposerTelemetryDialogModel({
      ...input,
      telemetry: { ...telemetry, estimatedCostUsd: 0.4, cacheSavingsUsd: 0.2 },
    });
    expect(complete.cost).toEqual({ reported: null, estimatedCostUsd: 0.4, cacheSavingsUsd: 0.2 });
    const reported = deriveComposerTelemetryDialogModel({
      ...input,
      providerTurns: [{ ...known, tokenUsage: { ...usage, totalCostUsd: 0.11 } }, unknown],
    });
    expect(reported.cost).toMatchObject({
      isPartial: true,
      reported: { amount: 0.11, currency: "USD" },
    });
    expect(reported.metricStrip.recentSpeedSeries).toEqual([null, null]);
  });
});

it("carries edits through checkpoint and tool renames without counting both names", () => {
  const runId = RunId.make("rename");
  const before = RunId.make("before");
  const after = RunId.make("after");
  const dialog = deriveComposerTelemetryDialogModel({
    ...base,
    workspaceRoot: "/repo/app",
    repositoryRoot: "/repo",
    runs: [before, runId, after].map((id) => ({ id, status: "completed" })),
    checkpoints: [
      {
        id: CheckpointId.make("rename"),
        runId,
        status: "ready",
        files: [
          { oldPath: "app/a.ts", path: "app/b.ts", kind: "renamed", additions: 3, deletions: 2 },
        ],
      },
    ],
    turnItems: [
      {
        ...baseItemFields("first", 1),
        runId: before,
        type: "file_change",
        fileName: "a.ts",
        additions: 5,
        deletions: 1,
      },
      { ...baseItemFields("second", 2), runId, type: "file_change", fileName: "/repo/app/a.ts" },
      {
        ...baseItemFields("last", 3),
        runId: after,
        type: "file_change",
        fileName: "b.ts",
        changes: [{ oldPath: "b.ts", path: "c.ts", operation: "update" }],
        additions: 1,
        deletions: 0,
      },
    ],
  });
  expect(dialog.changedFiles.files).toMatchObject([
    { path: "c.ts", additions: 9, deletions: 3, editCount: 3, latestTurnItemId: "last" },
  ]);
  expect(dialog.changedFilesSummary.isPartial).toBe(false);
  expect(dialog.toolDistribution[2]?.fileCount).toBe(1);
});

it("keeps unrelated absolute paths and case-sensitive POSIX files distinct", () => {
  const runId = RunId.make("separate");
  const dialog = deriveComposerTelemetryDialogModel({
    ...base,
    workspaceRoot: "/repo",
    checkpoints: [
      {
        id: CheckpointId.make("separate"),
        runId,
        status: "ready",
        files: [{ path: "src/app.ts", kind: "modified", additions: 3, deletions: 2 }],
      },
    ],
    turnItems: ["/else/src/app.ts", "/repo/src/App.ts", "/repo/src/./app.ts"].map(
      (fileName, i) => ({
        ...baseItemFields("edit-" + i, i),
        runId,
        type: "file_change" as const,
        fileName,
      }),
    ),
  });
  expect(dialog.changedFiles.files.map((file) => file.path).sort()).toEqual([
    "/else/src/app.ts",
    "/repo/src/App.ts",
    "src/app.ts",
  ]);
});

it("counts exact file tools and their targets, retaining cancelled calls without edits", () => {
  const dialog = deriveComposerTelemetryDialogModel({
    ...base,
    turnItems: [
      ...["TodoWrite", "dispatch", "mcp__filesystem__write_file", "fs_write"].map(
        (toolName, i) => ({
          ...baseItemFields("tool-" + i, i),
          type: "dynamic_tool" as const,
          toolName,
          input: { locations: [{ path: "a.ts" }, { path: "b.ts" }], path: "a.ts" },
        }),
      ),
      {
        ...baseItemFields("cancel", 4),
        type: "file_change",
        status: "cancelled",
        fileName: "ignored",
        additions: 7,
      },
      {
        ...baseItemFields("stop", 5),
        type: "dynamic_tool",
        status: "interrupted",
        toolName: "Edit",
        input: { file_path: "ignored" },
      },
    ],
  });
  expect(dialog.toolDistribution[2]).toMatchObject({ count: 4, additions: 0 });
  expect(dialog.changedFiles.files.map((file) => [file.path, file.editCount])).toEqual([
    ["b.ts", 2],
    ["a.ts", 2],
  ]);
});

describe("telemetry loop detection, cache_drop exclusions, terminal dedupe, and token/skill accuracy", () => {
  it("respects user/turn boundaries, read pagination, edit digests, decorative stripping, and ABABAB/ABC cycles with real atMs", () => {
    const t1 = ProviderTurnId.make("turn-1");
    const t2 = ProviderTurnId.make("turn-2");
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      providerTurns: [
        { id: t1, ordinal: 1, status: "completed", startedAt: at(0), completedAt: at(4000) },
        { id: t2, ordinal: 2, status: "completed", startedAt: at(4500), completedAt: at(9500) },
      ],
      turnItems: [
        // Same Read across user_message boundary -> NOT a loop
        {
          ...baseItemFields("r1", 1),
          type: "dynamic_tool",
          toolName: "Read",
          providerTurnId: t1,
          input: { path: "src/a.ts", startLine: 1, endLine: 100 },
        },
        {
          ...baseItemFields("r2", 2),
          type: "dynamic_tool",
          toolName: "Read",
          providerTurnId: t1,
          input: { path: "src/a.ts", startLine: 1, endLine: 100 },
        },
        {
          ...baseItemFields("u1", 3),
          type: "user_message",
          creationSource: "web",
          createdBy: "user",
          messageId: MessageId.make("u1"),
          inputIntent: "turn_start",
          providerTurnId: t1,
          text: "continue",
          attachments: [],
        },
        {
          ...baseItemFields("r3", 4),
          type: "dynamic_tool",
          toolName: "Read",
          providerTurnId: t1,
          input: { path: "src/a.ts", startLine: 1, endLine: 100 },
        },
        // Paginated reads on same file -> NOT a loop
        {
          ...baseItemFields("p1", 5),
          type: "dynamic_tool",
          toolName: "Read",
          providerTurnId: t1,
          input: { path: "src/b.ts", startLine: 1, endLine: 200 },
        },
        {
          ...baseItemFields("p2", 6),
          type: "dynamic_tool",
          toolName: "Read",
          providerTurnId: t1,
          input: { path: "src/b.ts", startLine: 201, endLine: 400 },
        },
        {
          ...baseItemFields("p3", 7),
          type: "dynamic_tool",
          toolName: "Read",
          providerTurnId: t1,
          input: { path: "src/b.ts", startLine: 401, endLine: 600 },
        },
        // Distinct edits on same file -> NOT a loop
        {
          ...baseItemFields("e1", 8),
          type: "dynamic_tool",
          toolName: "Edit",
          providerTurnId: t1,
          input: { file_path: "src/c.ts", startLine: 1, old_string: "a", new_string: "b" },
        },
        {
          ...baseItemFields("e2", 9),
          type: "dynamic_tool",
          toolName: "Edit",
          providerTurnId: t1,
          input: { file_path: "src/c.ts", startLine: 10, old_string: "c", new_string: "d" },
        },
        {
          ...baseItemFields("e3", 10),
          type: "dynamic_tool",
          toolName: "Edit",
          providerTurnId: t1,
          input: { file_path: "src/c.ts", startLine: 20, old_string: "e", new_string: "f" },
        },
        // Decorative params stripped on MCP -> AAA loop detected with real atMs
        {
          ...baseItemFields("m1", 11),
          type: "dynamic_tool",
          toolName: "mcp__svc__query",
          providerTurnId: t1,
          input: { q: "x", toolSummary: "try 1", timeoutMs: 1000 },
          completedAt: at(1000),
        },
        {
          ...baseItemFields("m2", 12),
          type: "dynamic_tool",
          toolName: "mcp__svc__query",
          providerTurnId: t1,
          input: { q: "x", toolSummary: "try 2", timeoutMs: 2000 },
          completedAt: at(2000),
        },
        {
          ...baseItemFields("m3", 13),
          type: "dynamic_tool",
          toolName: "mcp__svc__query",
          providerTurnId: t1,
          input: { q: "x", toolSummary: "try 3", timeoutMs: 3000 },
          completedAt: at(3000),
        },
        // Period-2 ABABAB WITH failure on t2 -> detected with real atMs
        ...[0, 1, 2].flatMap((cycle) => [
          {
            ...baseItemFields(`ab-a-${cycle}`, 20 + cycle * 2),
            type: "dynamic_tool" as const,
            toolName: "Edit",
            providerTurnId: t2,
            input: {
              file_path: "src/fix.ts",
              old_string: "x",
              new_string: "y",
              description: `attempt ${cycle}`,
            },
            completedAt: at(5000 + cycle * 1000),
          },
          {
            ...baseItemFields(`ab-b-${cycle}`, 21 + cycle * 2),
            type: "command_execution" as const,
            providerTurnId: t2,
            input: "vp test",
            exitCode: 1,
            completedAt: at(5500 + cycle * 1000),
          },
        ]),
        // Period-3 ABCABCABC WITH failure after user_message -> detected
        {
          ...baseItemFields("u2", 30),
          type: "user_message",
          creationSource: "web",
          createdBy: "user",
          messageId: MessageId.make("u2"),
          inputIntent: "turn_start",
          providerTurnId: t2,
          text: "retry",
          attachments: [],
        },
        ...[0, 1, 2].flatMap((cycle) => [
          {
            ...baseItemFields(`abc-a-${cycle}`, 31 + cycle * 3),
            type: "dynamic_tool" as const,
            toolName: "Read",
            providerTurnId: t2,
            input: { path: "src/loop.ts" },
            completedAt: at(8000 + cycle * 300),
          },
          {
            ...baseItemFields(`abc-b-${cycle}`, 32 + cycle * 3),
            type: "dynamic_tool" as const,
            toolName: "Edit",
            providerTurnId: t2,
            input: { file_path: "src/loop.ts", old_string: "1", new_string: "2" },
            completedAt: at(8100 + cycle * 300),
          },
          {
            ...baseItemFields(`abc-c-${cycle}`, 33 + cycle * 3),
            type: "command_execution" as const,
            providerTurnId: t2,
            input: "cargo check",
            exitCode: 1,
            completedAt: at(8200 + cycle * 300),
          },
        ]),
      ],
    });
    const loops = dialog.anomalies.items.filter((a) => a.kind === "suspected_loop");
    expect(loops).toHaveLength(3);
    expect(loops.every((l) => l.atMs !== null)).toBe(true);
    expect(loops.map((l) => l.atMs)).toContain(DateTime.toEpochMillis(at(3000)));
    expect(loops.map((l) => l.atMs)).toContain(DateTime.toEpochMillis(at(7500)));
    expect(loops.map((l) => l.atMs)).toContain(DateTime.toEpochMillis(at(8800)));

    // ABABAB without failures should NOT trigger suspected_loop
    const healthyAb = deriveComposerTelemetryDialogModel({
      ...base,
      turnItems: [0, 1, 2].flatMap((cycle) => [
        {
          ...baseItemFields(`ok-a-${cycle}`, cycle * 2),
          type: "dynamic_tool" as const,
          toolName: "Read",
          input: { path: "src/a.ts" },
        },
        {
          ...baseItemFields(`ok-b-${cycle}`, cycle * 2 + 1),
          type: "command_execution" as const,
          input: "git status",
          exitCode: 0,
        },
      ]),
    });
    expect(healthyAb.anomalies.counts.suspected_loop).toBe(0);
  });

  it("excludes compaction+next turn, model switch, and >5min gaps from cache_drop, sets real atMs, and deduplicates terminal same-source errors", () => {
    const mkTurn = (
      ordinal: number,
      cached: number,
      startOffset: number,
      endOffset: number,
      extra?: { readonly model?: string; readonly status?: "completed" | "failed" | "interrupted" },
    ) => ({
      id: ProviderTurnId.make(`cd-${ordinal}`),
      ordinal,
      status: extra?.status ?? ("completed" as const),
      model: extra?.model ?? "claude-sonnet-4",
      startedAt: DateTime.makeUnsafe(NOW - 1_000_000 + startOffset),
      completedAt: DateTime.makeUnsafe(NOW - 1_000_000 + endOffset),
      tokenUsage: {
        usedTokens: 20_000,
        inputTokens: 10_000,
        cachedInputTokens: cached,
        updatedAt: "2026-06-01T12:00:00Z",
      },
    });
    const t1 = mkTurn(1, 9_000, 0, 10_000);
    // Turn 2: model switch -> drop 90% -> 20% excluded
    const t2 = mkTurn(2, 2_000, 20_000, 30_000, { model: "claude-opus-4" });
    // Turn 3: back to 90%
    const t3 = mkTurn(3, 9_000, 40_000, 50_000, { model: "claude-opus-4" });
    // Turn 4: >5min gap (301s after t3 end) -> drop 90% -> 10% excluded
    const t4 = mkTurn(4, 1_000, 351_000, 360_000, { model: "claude-opus-4" });
    // Turn 5: back to 90%
    const t5 = mkTurn(5, 9_000, 370_000, 380_000, { model: "claude-opus-4" });
    // Turn 6: <=5min gap (300s exact), same model, no compaction -> genuine cache_drop warns with real atMs
    const t6 = mkTurn(6, 5_000, 680_000, 690_000, { model: "claude-opus-4", status: "failed" });
    // Turn 7: interrupted with interrupted tool item
    const t7 = mkTurn(7, 5_000, 700_000, 710_000, {
      model: "claude-opus-4",
      status: "interrupted",
    });

    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      providerTurns: [t1, t2, t3, t4, t5, t6, t7],
      turnItems: [
        // Two identical non-retry errors on failed turn t6 -> deduped to 1 error, and t6's blank failed is suppressed
        {
          ...baseItemFields("err-1", 1),
          type: "error",
          providerTurnId: t6.id,
          failure: {
            class: "provider_error",
            code: "rate_limit",
            message: "too many requests",
            retryable: false,
          },
        },
        {
          ...baseItemFields("err-2", 2),
          type: "error",
          providerTurnId: t6.id,
          failure: {
            class: "provider_error",
            code: "rate_limit",
            message: "too many requests",
            retryable: false,
          },
        },
        // Interrupted tool on interrupted turn t7 -> t7's blank interrupted is suppressed
        {
          ...baseItemFields("stop-cmd", 3),
          type: "command_execution",
          providerTurnId: t7.id,
          status: "interrupted",
          input: "vp test",
        },
      ],
    });
    expect(dialog.turnTrends.map((t) => [t.turnOrdinal, t.warning])).toEqual([
      [1, false],
      [2, false],
      [3, false],
      [4, false],
      [5, false],
      [6, true],
      [7, false],
    ]);
    const cacheDrop = dialog.anomalies.items.find((a) => a.kind === "cache_drop");
    expect(cacheDrop?.atMs).toBe(DateTime.toEpochMillis(t6.completedAt));
    expect(dialog.anomalies.counts).toMatchObject({
      cache_drop: 1,
      error: 1,
      failed: 0,
      interrupted: 1,
    });
  });

  it("uses ASCII/4 + non-ASCII/1.5 estimates, passes Top5 exitCode/omitted, splits cache_creation, and matches user/context/tool skills", () => {
    const telemetry = {
      turnCount: 1,
      stepCount: 2,
      totalInputTokens: 10_000,
      totalCachedInputTokens: 3_000,
      totalCacheCreationTokens: 1_500,
      totalOutputTokens: 2_000,
      totalOutputDurationMs: 10_000,
      subagentInputTokens: 2_000,
      subagentCachedInputTokens: 500,
      subagentCacheCreationTokens: 500,
      subagentOutputTokens: 500,
      subagentCount: 1,
    };
    const model = deriveComposerTelemetry({ telemetry });
    const skills = [
      { name: "code-skeleton", enabled: true, path: "/repo/.agents/skills/code-skeleton/SKILL.md" },
      { name: "vendor:review", enabled: true, path: "/repo/.agents/skills/vendor-review/SKILL.md" },
      { name: "ctx", enabled: true, path: "/repo/.agents/skills/ctx/SKILL.md" },
      { name: "demo", enabled: true, path: "/repo/.agents/skills/demo/SKILL.md" },
      { name: "line2", enabled: true, path: "/repo/.agents/skills/line2/SKILL.md" },
      { name: "bad", enabled: true, path: "/repo/.agents/skills/bad/SKILL.md" },
    ];
    const dialog = deriveComposerTelemetryDialogModel({
      ...base,
      telemetry,
      model,
      skills,
      turnItems: [
        {
          ...baseItemFields("cmd-omitted", 1),
          type: "command_execution",
          input: "a".repeat(400),
          output: "中".repeat(150),
          outputOmitted: true,
          exitCode: 7,
          startedAt: at(0),
          completedAt: at(2_000),
        },
        {
          ...baseItemFields("u-msg", 2),
          type: "user_message",
          creationSource: "web",
          createdBy: "user",
          messageId: MessageId.make("u-msg"),
          inputIntent: "turn_start",
          text: "请用$code-skeleton分析，再用/skill:Vendor:review。$HOME x$not\n/line2 should not match",
          attachments: [],
          context: {
            version: 1,
            records: [
              {
                version: 1,
                contextId: ComposerContextId.make("ctx-1"),
                kind: "skill",
                label: "ctx",
                name: "ctx",
              },
              {
                version: 1,
                contextId: ComposerContextId.make("ctx-2"),
                kind: "mention",
                label: "bad",
                path: "/repo/.agents/skills/bad/SKILL.md",
              },
            ],
          },
        },
        {
          ...baseItemFields("mcp-read", 3),
          type: "dynamic_tool",
          toolName: "mcp__fs__fs_read_text_file",
          input: {
            Arguments: { FILE_PATH: "/repo/.agents/skills/demo/SKILL.md" },
            output: { path: "/repo/.agents/skills/bad/SKILL.md" },
          },
        },
      ],
    });
    expect(dialog.tokenBreakdown.rows.map((r) => [r.id, r.tokens])).toEqual([
      ["cached_input", 3_500],
      ["cache_creation", 2_000],
      ["uncached_input", 6_500],
      ["output", 2_500],
    ]);
    expect(dialog.topTokenSteps[0]).toMatchObject({
      itemId: "cmd-omitted",
      estimatedTokens: 200,
      exitCode: 7,
      omitted: true,
    });
    expect(dialog.topSlowSteps[0]).toMatchObject({
      itemId: "cmd-omitted",
      exitCode: 7,
      omitted: true,
    });
    const triggered = Object.fromEntries(dialog.skillRows.map((r) => [r.skill.name, r.count]));
    expect(triggered).toEqual({
      "code-skeleton": 1,
      "vendor:review": 1,
      ctx: 1,
      demo: 1,
      line2: 0,
      bad: 0,
    });
  });
});
