import "~/index.css";
import {
  EnvironmentId,
  NodeId,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  ThreadId,
  TurnItemId,
  type AutoCompactThresholdSource,
  type OrchestrationV2Subagent,
  type ServerProviderSkill,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { AsyncResult, Atom } from "effect/reactivity";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { act, fakeTimers, render } from "../../../test/render";
import { computeContextUsagePill } from "./ContextUsageMiniPill";
import { deriveComposerTelemetry, formatCompactTokenCount } from "./composerTelemetry.logic";
import type {
  ComposerTelemetryDialogLogicInput,
  ComposerTelemetryDialogViewModel as MockDialogViewModel,
} from "./composerTelemetryDialog.logic";
import {
  describeThreadContextBudget,
  resolveThreadContextBudget,
} from "./threadDetailsContext.logic";

const mockState = vi.hoisted(() => ({
  derive: vi.fn<(input: ComposerTelemetryDialogLogicInput) => MockDialogViewModel>(),
  listProviderSkills: vi.fn(),
  readProviderSkillDetail: vi.fn(),
  readProviderSkillBundledFile: vi.fn(),
}));

vi.mock("./composerTelemetryDialog.logic", () => ({
  deriveComposerTelemetryDialogModel: (input: ComposerTelemetryDialogLogicInput) =>
    mockState.derive(input),
}));

vi.mock(import("../../state/use-atom-command"), () => ({
  useAtomCommand: ((command: { label?: string }) => {
    if (command.label === "environment-data:provider:skills-list") {
      return mockState.listProviderSkills;
    }
    if (command.label === "environment-data:provider:skills-detail") {
      return mockState.readProviderSkillDetail;
    }
    if (command.label === "environment-data:provider:skills-read-bundled-file") {
      return mockState.readProviderSkillBundledFile;
    }
    return vi.fn();
  }) as never,
}));

import { ComposerTelemetryBar } from "./ComposerTelemetryBar";
import { ComposerTelemetryDialog } from "./ComposerTelemetryDialog";

const NOW = Date.parse("2026-06-01T12:00:00.000Z");
const DT = DateTime.makeUnsafe("2026-06-01T11:55:00.000Z");

function makeBaseTelemetry() {
  return deriveComposerTelemetry({
    telemetry: {
      turnCount: 39,
      stepCount: 1748,
      totalInputTokens: 398_400,
      totalCachedInputTokens: 385_651,
      totalOutputTokens: 12_800,
      totalOutputDurationMs: 53_333,
      timedOutputTokens: 12_800,
      compactionCount: 2,
    },
    contextWindow: { usedTokens: 194_560, maxTokens: 512_000, autoCompactThreshold: 400_000 },
  });
}

function makeEmptyBucket(id: MockDialogViewModel["toolDistribution"][number]["id"]) {
  return {
    id,
    count: 0,
    failedCount: 0,
    percent: 0,
    estimatedTokens: 0,
    maxRatioPercent: 0,
    suspectedLoopCount: 0,
    calls: [],
    tools: [],
    topObjects: [],
    omittedCount: 0,
    fileCount: 0,
    additions: 0,
    deletions: 0,
  };
}

function makeMockContext(input: {
  readonly usedTokens: number | null;
  readonly modelMaxTokens: number;
  readonly presetMaxContextTokens?: number | null;
  readonly autoCompactThreshold?: number | null;
  readonly autoCompactThresholdSource?: AutoCompactThresholdSource | null;
  readonly isCompactedPending?: boolean;
  readonly beforeTokenCount?: number | null;
}): MockDialogViewModel["context"] {
  const isCompactedPending = input.isCompactedPending === true;
  const budget = resolveThreadContextBudget({
    usedTokens: input.usedTokens,
    modelMaxTokens: input.modelMaxTokens,
    presetMaxContextTokens: input.presetMaxContextTokens ?? null,
    autoCompactThreshold: input.autoCompactThreshold ?? null,
    autoCompactThresholdSource:
      input.autoCompactThreshold != null ? (input.autoCompactThresholdSource ?? null) : null,
  });
  const pill = computeContextUsagePill(input.usedTokens, budget.compactBudgetTokens);
  const description = describeThreadContextBudget(
    budget,
    input.usedTokens,
    formatCompactTokenCount,
  );
  return {
    hasWindow: pill.hasRatio,
    estimated: false,
    hasUsedOnly:
      !pill.hasRatio &&
      typeof input.usedTokens === "number" &&
      Number.isFinite(input.usedTokens) &&
      input.usedTokens > 0,
    isCompactedPending,
    beforeTokenCount: isCompactedPending ? (input.beforeTokenCount ?? null) : null,
    usedTokens: input.usedTokens,
    maxTokens: budget.effectiveMaxTokens,
    modelMaxTokens: budget.modelMaxTokens,
    presetCap: budget.presetCap,
    usesPresetCap: budget.usesPresetCap,
    compactBudgetTokens: budget.compactBudgetTokens,
    ratio: pill.ratio,
    percent: pill.percent,
    precisePercentLabel: `${(pill.ratio * 100).toFixed(1)}%`,
    tone: pill.tone,
    fillColor: pill.fillColor,
    availableTokens: budget.space.available,
    availablePercent: budget.availablePercent,
    hasReachedCompactBudget: budget.hasReachedCompactBudget,
    hasReachedAutoCompact: budget.hasReachedAutoCompact,
    effectiveCompactAt: budget.effectiveCompactAt,
    autoCompactThresholdSource: budget.autoCompactThresholdSource,
    autoCompactSourceLabel: description.sourceLabel,
    description,
  };
}

function makeBaseViewModel(overrides: Partial<MockDialogViewModel> = {}): MockDialogViewModel {
  return {
    header: {
      status: "idle",
      activeActionKind: null,
      activeActionDetail: null,
      activeStepElapsedMs: null,
      scopeKind: "full_thread",
      loadedTurnCount: 39,
      totalTurnCount: 39,
    },
    metricStrip: {
      cacheHitRatePercent: 96.8,
      recentSpeedSeries: [190, 220, 240],
      timingSegments: [
        { id: "model", percent: 40, durationMs: 1_488_000 },
        { id: "tool", percent: 50, durationMs: 1_860_000 },
        { id: "approval", percent: 10, durationMs: 372_000 },
      ],
      turnCount: 39,
      stepCount: 1748,
      contextPercent: 38,
      isCompactedPending: false,
      cacheHitRateLabel: "96.8%",
      tokensPerSecondLabel: "240",
      totalDurationMs: 3_720_000,
    },
    cacheHitRateLabel: "96.8%",
    context: makeMockContext({
      usedTokens: 194_560,
      modelMaxTokens: 512_000,
      autoCompactThreshold: 400_000,
      autoCompactThresholdSource: "observed",
    }),
    tokenBreakdown: {
      totalTokens: 411_200,
      rows: [
        {
          id: "cached_input",
          tokens: 385_651,
          percent: 93.8,
          percentLabel: "93.8%",
          color: "var(--info)",
        },
        {
          id: "uncached_input",
          tokens: 12_749,
          percent: 3.1,
          percentLabel: "3.1%",
          color: "var(--warning)",
        },
        {
          id: "output",
          tokens: 12_800,
          percent: 3.1,
          percentLabel: "3.1%",
          color: "var(--text-secondary)",
        },
      ],
      showSubagentSplit: false,
      ownershipRows: [],
    },
    costAndQuotaHasData: false,
    changedFilesSummary: {
      totalFiles: 0,
      additions: null,
      deletions: null,
      hasLineStats: false,
      isPartial: false,
    },
    usageLimits: { cards: [], unavailableMessage: null },
    topSlowSteps: [],
    topTokenSteps: [],
    changedFiles: { totalFiles: 0, totalAdditions: 0, totalDeletions: 0, files: [] },
    compaction: { totalCount: 0, loadedCount: 0, unloadedEarlierCount: 0, latest: null },
    toolDistribution: [
      makeEmptyBucket("file_read_search"),
      makeEmptyBucket("terminal_commands"),
      makeEmptyBucket("code_edits_writes"),
      makeEmptyBucket("subagents_mcp"),
    ],
    skillsAndCompaction: { enabledSkillNames: [], triggeredSkillNames: [], latestCompaction: null },
    skillsSummary: {
      totalCount: 0,
      enabledCount: 0,
      disabledCount: 0,
      triggeredCount: 0,
      mainTriggeredCount: 0,
      subagentTriggeredCount: 0,
    },
    compactionHistory: [],
    skillRows: [],
    subagentRows: [],
    subagentsSummary: {
      interruptedCount: 0,
      descendantThreadCount: 0,
      hideTokenColumn: false,
      maxRowTokens: 0,
      timeline: null,
      totalCount: 0,
      loadedCount: 0,
      runningCount: 0,
      failedCount: 0,
      completedCount: 0,
    },
    turnTrends: [],
    timing: { outputMs: null, toolMs: null, otherMs: null, unattributedMs: null },
    anomalies: {
      hasAnySignal: false,
      capsules: { toolFailures: 0, suspectedLoops: 0, cacheDrops: 0, otherErrors: 0 },
      totalCount: 0,
      dominantKind: null,
      dominantCount: 0,
      latestTurnOrdinal: null,
      counts: {
        error: 0,
        retry: 0,
        tool_failure: 0,
        interrupted: 0,
        failed: 0,
        suspected_loop: 0,
        cache_drop: 0,
      },
      items: [],
    },
    cost: { reported: null, estimatedCostUsd: null, cacheSavingsUsd: null },
    ...overrides,
  };
}

function setup(overrides: Partial<MockDialogViewModel> = {}) {
  const viewModel = makeBaseViewModel(overrides);
  mockState.derive.mockReset().mockReturnValue(viewModel);
  mockState.listProviderSkills.mockReset().mockResolvedValue(AsyncResult.success({ skills: [] }));
  mockState.readProviderSkillDetail.mockReset();
  mockState.readProviderSkillBundledFile.mockReset();
  return { viewModel, model: makeBaseTelemetry() };
}

function makeSkill(index: number): ServerProviderSkill {
  return {
    name: `skill-${index}`,
    displayName: `Skill ${index}`,
    description: `Description for skill ${index}`,
    shortDescription: `Summary ${index}`,
    path: `/workspace/.skills/skill-${index}/SKILL.md`,
    scope: index % 2 === 0 ? "workspace" : "user",
    enabled: true,
  };
}

function makeSubagent(
  index: number,
  overrides: Partial<OrchestrationV2Subagent> = {},
): OrchestrationV2Subagent {
  return {
    id: NodeId.make(`sub-${index}`),
    threadId: ThreadId.make("parent-thread"),
    runId: null,
    parentNodeId: NodeId.make("root"),
    origin: "app_owned",
    createdBy: "agent",
    driver: ProviderDriverKind.make("codex"),
    providerInstanceId: ProviderInstanceId.make("codex-1"),
    providerThreadId: null,
    childThreadId: ThreadId.make(`child-${index}`),
    nativeTaskRef: null,
    prompt: `Investigate module ${index}`,
    title: `Wave 2B - Audit module ${index}`,
    model: "gpt-5.4",
    status: "completed",
    result: null,
    startedAt: DT,
    completedAt: DT,
    updatedAt: DT,
    ...overrides,
  };
}

describe("ComposerTelemetryDialog", () => {
  it("supports 4-tab click and arrow-key navigation, remembers active tab, and handles anomaly banner jumps", async () => {
    const onOpenChange = vi.fn();
    const onJumpToTarget = vi.fn();
    const { model } = setup({
      header: {
        status: "running",
        activeActionKind: "tool",
        activeActionDetail: "Running tests",
        activeStepElapsedMs: 12_000,
        scopeKind: "loaded_window",
        loadedTurnCount: 15,
        totalTurnCount: 39,
      },
      anomalies: {
        hasAnySignal: true,
        capsules: { toolFailures: 2, suspectedLoops: 1, cacheDrops: 1, otherErrors: 0 },
        totalCount: 4,
        dominantKind: "tool_failure",
        dominantCount: 2,
        latestTurnOrdinal: 31,
        counts: {
          error: 0,
          retry: 0,
          tool_failure: 2,
          interrupted: 0,
          failed: 0,
          suspected_loop: 1,
          cache_drop: 1,
        },
        items: [
          {
            id: "a-1",
            kind: "tool_failure",
            title: "vp test",
            message: "exit 1",
            turnOrdinal: 31,
            stepOrdinal: 42,
            atMs: NOW - 15_000,
            jumpTarget: {
              turnItemId: "item-42",
              providerTurnId: "pt-31",
              runId: "run-31",
              turnOrdinal: 31,
              unloaded: false,
            },
          },
          {
            id: "a-2",
            kind: "tool_failure",
            title: "old lint",
            message: "earlier failure",
            turnOrdinal: 4,
            stepOrdinal: 5,
            atMs: NOW - 900_000,
            jumpTarget: {
              turnItemId: "item-5",
              providerTurnId: "pt-4",
              runId: "run-4",
              turnOrdinal: 4,
              unloaded: true,
            },
          },
        ],
      },
    });

    await using screen = await render(
      <ComposerTelemetryDialog
        open
        onOpenChange={onOpenChange}
        model={model}
        now={NOW}
        onJumpToTarget={onJumpToTarget}
      />,
    );

    const dialog = page.getByRole("dialog");
    await expect.element(dialog.getByText("Running")).toBeVisible();
    await expect.element(dialog.getByText("Running tests · 12s")).toBeVisible();
    await expect.element(dialog.getByText("38%")).toBeVisible();
    await expect.element(dialog.getByText("96.8%")).toBeVisible();
    await expect.element(dialog.getByText("1h02m")).toBeVisible();

    const anomalyBannerButton = dialog.getByRole("button", { name: /Tool failures/i });
    await expect.element(anomalyBannerButton).toBeVisible();
    expect(anomalyBannerButton.element().textContent).toMatch(/Tool failures\s*2/);
    expect(anomalyBannerButton.element().textContent).toMatch(/Suspected loops\s*1/);
    expect(anomalyBannerButton.element().textContent).toMatch(/Cache drops\s*1/);
    await expect.element(dialog.getByText(/Latest at turn 31/i)).not.toBeInTheDocument();

    const overviewTab = dialog.getByRole("tab", { name: "Overview" });
    const tokensTab = dialog.getByRole("tab", { name: "Tokens" });
    const toolsTab = dialog.getByRole("tab", { name: "Tools" });
    await expect.element(overviewTab).toHaveAttribute("aria-selected", "true");

    await userEvent.click(overviewTab);
    await userEvent.keyboard("{ArrowRight}");
    await expect.element(tokensTab).toHaveAttribute("aria-selected", "true");
    expect(dialog.element().querySelector('[data-slot="telemetry-cost-quota"]')).toBeNull();
    await expect.element(dialog.getByText("Cost & quota")).not.toBeInTheDocument();
    await expect.element(dialog.getByText("398.4K")).toBeVisible();
    await expect.element(dialog.getByText("385.7K")).toBeVisible();
    await expect.element(dialog.getByText("12.8K")).toBeVisible();

    await userEvent.keyboard("{ArrowRight}");
    await expect.element(toolsTab).toHaveAttribute("aria-selected", "true");

    // Unmounting and remounting preserves the last active tab ("tools").
    await screen.rerender(<div />);
    await screen.rerender(
      <ComposerTelemetryDialog
        open
        onOpenChange={onOpenChange}
        model={model}
        now={NOW}
        onJumpToTarget={onJumpToTarget}
      />,
    );
    await expect
      .element(dialog.getByRole("tab", { name: "Tools" }))
      .toHaveAttribute("aria-selected", "true");

    await userEvent.click(dialog.getByRole("button", { name: /Tool failures/i }));
    const jumpButtons = dialog.getByRole("button", { name: "Jump" });
    await expect.element(jumpButtons.nth(1)).toBeDisabled();
    await userEvent.click(jumpButtons.nth(0));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(onJumpToTarget).toHaveBeenCalledWith(
      expect.objectContaining({ turnItemId: "item-42", unloaded: false }),
    );

    // Reset remembered tab to Overview for subsequent tests.
    await userEvent.click(dialog.getByRole("tab", { name: "Overview" }));
  });

  it("renders overview trends with compaction/warning markers and switches top 5 steps", async () => {
    const onOpenChange = vi.fn();
    const onJumpToTarget = vi.fn();
    const { model } = setup({
      timing: { outputMs: 12_000, toolMs: 18_000, otherMs: 6_000, unattributedMs: 4000 },
      turnTrends: [
        {
          turnId: "pt-1",
          turnOrdinal: 1,
          cachedInputTokens: 41_400,
          uncachedInputTokens: 3_600,
          hasAnomaly: false,
          anomalyCount: 0,
          totalTurnTokens: 48_000,
          usedTokens: 48_000,
          maxTokens: 512_000,
          inputTokens: 45_000,
          outputTokens: 3_000,
          cacheHitPercent: 92,
          cacheDropPoints: null,
          durationMs: 4_000,
          compacted: false,
          warning: false,
          jumpTarget: {
            turnItemId: null,
            providerTurnId: "pt-1",
            runId: "run-1",
            turnOrdinal: 1,
            unloaded: false,
          },
        },
        {
          turnId: "pt-2",
          turnOrdinal: 2,
          cachedInputTokens: 40_500,
          uncachedInputTokens: 49_500,
          hasAnomaly: true,
          anomalyCount: 1,
          totalTurnTokens: 96_000,
          usedTokens: 96_000,
          maxTokens: 512_000,
          inputTokens: 90_000,
          outputTokens: 6_000,
          cacheHitPercent: 45,
          cacheDropPoints: 47,
          durationMs: 8_000,
          compacted: true,
          warning: true,
          jumpTarget: {
            turnItemId: null,
            providerTurnId: "pt-2",
            runId: "run-2",
            turnOrdinal: 2,
            unloaded: false,
          },
        },
      ],
      topSlowSteps: [
        {
          bucketId: "terminal_commands",
          sharePercent: 100,
          itemId: "slow-1",
          stepOrdinal: 19,
          turnOrdinal: 2,
          toolName: "bash",
          detailLabel: "vp test run",
          durationMs: 14_200,
          estimatedTokens: 3_200,
          failed: false,
          jumpTarget: {
            turnItemId: "slow-1",
            providerTurnId: "pt-2",
            runId: "run-2",
            turnOrdinal: 2,
            unloaded: false,
          },
        },
      ],
      topTokenSteps: [
        {
          bucketId: "file_read_search",
          sharePercent: 100,
          itemId: "tok-1",
          stepOrdinal: 8,
          turnOrdinal: 1,
          toolName: "read_file",
          detailLabel: "ChatView.tsx",
          durationMs: 900,
          estimatedTokens: 28_400,
          failed: false,
          jumpTarget: {
            turnItemId: "tok-1",
            providerTurnId: "pt-1",
            runId: "run-1",
            turnOrdinal: 1,
            unloaded: false,
          },
        },
      ],
    });

    await using _screen = await render(
      <ComposerTelemetryDialog
        open
        onOpenChange={onOpenChange}
        model={model}
        now={NOW}
        onJumpToTarget={onJumpToTarget}
      />,
    );

    const dialog = page.getByRole("dialog");
    await expect.element(dialog.getByText("Token composition")).toBeVisible();
    await expect.element(dialog.getByText("Time breakdown")).toBeVisible();
    await expect.element(dialog.getByText("Other", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText("40s", { exact: true })).toBeVisible();
    await expect
      .element(dialog.getByRole("img", { name: "Turn token usage and cache hit rate" }))
      .toBeVisible();
    await userEvent.hover(dialog.getByRole("button", { name: "Turn 2" }));
    await expect.element(dialog.getByText("Compact")).toBeVisible();
    await expect.element(dialog.getByText("Anomaly")).toBeVisible();
    await expect.element(dialog.getByText("vp test run")).toBeVisible();
    await expect.element(dialog.getByText("14s")).toBeVisible();

    await userEvent.click(dialog.getByRole("button", { name: "Most tokens" }));
    await expect.element(dialog.getByText("ChatView.tsx")).toBeVisible();
    await userEvent.click(dialog.getByRole("button", { name: /ChatView\.tsx/i }));
    expect(onOpenChange).not.toHaveBeenCalled();
    await expect.element(dialog.getByRole("button", { name: "Locate in chat" })).toBeVisible();
    await userEvent.click(dialog.getByRole("button", { name: "Locate in chat" }));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(onJumpToTarget).toHaveBeenCalledWith(expect.objectContaining({ turnItemId: "tok-1" }));
  });

  it("renders tool loops, changed file click callback, skills expand, and unloaded compaction state", async () => {
    const onOpenChange = vi.fn();
    const onOpenChangedFile = vi.fn();
    const onJumpToTarget = vi.fn();
    const { model } = setup({
      toolDistribution: [
        makeEmptyBucket("file_read_search"),
        {
          ...makeEmptyBucket("terminal_commands"),
          count: 4,
          failedCount: 2,
          percent: 100,
          maxRatioPercent: 100,
          estimatedTokens: 6_400,
          suspectedLoopCount: 2,
          omittedCount: 1,
          calls: [
            {
              itemId: "cmd-1",
              stepOrdinal: 12,
              turnOrdinal: 3,
              toolName: "bash",
              label: "pnpm test",
              durationMs: 3_100,
              estimatedTokens: 4_200,
              failed: true,
              exitCode: 1,
              omitted: true,
              loopStreak: 3,
              jumpTarget: {
                turnItemId: "cmd-1",
                providerTurnId: "pt-3",
                runId: "run-3",
                turnOrdinal: 3,
                unloaded: false,
              },
            },
          ],
        },
        makeEmptyBucket("code_edits_writes"),
        makeEmptyBucket("subagents_mcp"),
      ],
      changedFilesSummary: {
        totalFiles: 1,
        additions: 42,
        deletions: 12,
        hasLineStats: true,
        isPartial: false,
      },
      changedFiles: {
        totalFiles: 1,
        totalAdditions: 42,
        totalDeletions: 12,
        files: [
          {
            path: "apps/web/src/components/ChatView.tsx",
            editCount: 2,
            additions: 42,
            deletions: 12,
            latestRunId: "run-3",
            latestTurnItemId: "edit-1",
          },
        ],
      },
      skillRows: Array.from({ length: 8 }, (_, idx) => {
        const skill = makeSkill(idx + 1);
        return {
          key: skill.path,
          skill,
          enabled: true,
          count: idx === 0 ? 3 : 0,
          mainCount: idx === 0 ? 3 : 0,
          subagentCount: 0,
          firstTriggerTarget: null,
        };
      }),
      skillsSummary: {
        totalCount: 8,
        enabledCount: 8,
        disabledCount: 0,
        triggeredCount: 1,
        mainTriggeredCount: 1,
        subagentTriggeredCount: 0,
      },
      compaction: {
        totalCount: 3,
        loadedCount: 0,
        unloadedEarlierCount: 3,
        latest: {
          beforeTokenCount: 160_000,
          afterTokenCount: 48_000,
          savedTokens: 112_000,
          savedPercentLabel: "70%",
          trigger: "auto",
          completedAtMs: NOW - 300_000,
          turnOrdinal: 10,
        },
      },
    });

    await using screen = await render(
      <ComposerTelemetryDialog
        open
        onOpenChange={onOpenChange}
        model={model}
        now={NOW}
        onOpenChangedFile={onOpenChangedFile}
        onJumpToTarget={onJumpToTarget}
      />,
    );

    const dialog = page.getByRole("dialog");
    await userEvent.click(dialog.getByRole("tab", { name: "Tools" }));
    await expect.element(dialog.getByText("Loop ×2")).toBeVisible();
    await userEvent.click(dialog.getByRole("button", { name: /Terminal commands/i }));
    await expect.element(dialog.getByText("Suspected loop")).toBeVisible();
    await expect.element(dialog.getByText(/omitted output/i)).toBeVisible();

    const changedFilesButton = dialog.getByRole("button", { name: /1 changed file/i });
    await expect.element(changedFilesButton).toBeVisible();
    expect(changedFilesButton.element().textContent).toContain("+42");
    expect(changedFilesButton.element().textContent).toContain("-12");
    await userEvent.click(changedFilesButton);
    await userEvent.click(dialog.getByRole("button", { name: /ChatView\.tsx/i }));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(onOpenChangedFile).toHaveBeenCalledWith(
      expect.objectContaining({
        path: "apps/web/src/components/ChatView.tsx",
        latestRunId: "run-3",
      }),
    );

    await expect.element(dialog.getByText("Skill 7")).not.toBeInTheDocument();
    await userEvent.click(dialog.getByRole("button", { name: "+2" }));
    await expect.element(dialog.getByText("Skill 7")).toBeVisible();
    await expect
      .element(dialog.getByText(/3 earlier compactions are outside loaded history/i))
      .toBeVisible();
    await expect.element(dialog.getByText("Latest compaction")).toBeVisible();
    await expect.element(dialog.getByText("-70%")).toBeVisible();

    // Missing line stats hide +0 / -0 on both the summary button and expanded file rows.
    const { model: noStatsModel } = setup({
      changedFilesSummary: {
        totalFiles: 1,
        additions: null,
        deletions: null,
        hasLineStats: false,
        isPartial: false,
      },
      changedFiles: {
        totalFiles: 1,
        totalAdditions: 0,
        totalDeletions: 0,
        files: [
          {
            path: "apps/web/src/components/ChatView.tsx",
            editCount: 2,
            additions: null,
            deletions: null,
            latestRunId: "run-3",
            latestTurnItemId: "edit-1",
          },
        ],
      },
    });
    await screen.rerender(
      <ComposerTelemetryDialog
        open
        onOpenChange={onOpenChange}
        model={noStatsModel}
        now={NOW}
        onOpenChangedFile={onOpenChangedFile}
        onJumpToTarget={onJumpToTarget}
      />,
    );
    await expect.element(dialog.getByText("+0")).not.toBeInTheDocument();
    await expect.element(dialog.getByText("-0")).not.toBeInTheDocument();
    await expect.element(dialog.getByText("apps/web/src/components/ChatView.tsx")).toBeVisible();
    await userEvent.click(dialog.getByRole("tab", { name: "Overview" }));
  });

  it("renders full subagent table without truncating to 5 rows and wires ComposerTelemetryBar props", async () => {
    const onSelectThread = vi.fn();
    const onOpenChangedFile = vi.fn();
    const onJumpToTarget = vi.fn();
    const remoteEnv = EnvironmentId.make("env-remote");
    const remoteThread = ThreadId.make("remote-child-7");

    const rows = Array.from({ length: 7 }, (_, i) => {
      const idx = i + 1;
      const isRemote = idx === 7;
      const statusBucket =
        idx === 1
          ? ("running" as const)
          : idx === 2
            ? ("failed" as const)
            : idx === 3
              ? ("interrupted" as const)
              : ("completed" as const);
      const subagent = makeSubagent(idx, {
        status:
          statusBucket === "running"
            ? "running"
            : statusBucket === "failed"
              ? "failed"
              : statusBucket === "interrupted"
                ? "interrupted"
                : "completed",
        ...(isRemote
          ? {
              childThreadId: null,
              remoteChild: {
                environmentId: remoteEnv,
                threadId: remoteThread,
                label: "Remote VPS",
                title: "Wave 2B - Audit module 7",
              },
            }
          : {}),
      });
      return {
        statusBucket,
        timelineRange: {
          startMs: NOW - 60_000 + i * 5_000,
          endMs: NOW - 60_000 + (i + 2) * 5_000,
          leftPercent: i * 10,
          widthPercent: 18,
        },
        subagent,
        displayTitle: `Audit module ${idx}`,
        fullTitle: `Wave 2B - Audit module ${idx}`,
        modelLabel: "gpt-5.4",
        durationMs: idx * 5_000,
        totalTokens: idx === 1 ? 18_400 : idx <= 4 ? idx * 3_000 : null,
        statusGroup:
          statusBucket === "running"
            ? ("active" as const)
            : statusBucket === "failed"
              ? ("failed" as const)
              : ("completed" as const),
      };
    });

    setup({
      subagentRows: rows,
      subagentsSummary: {
        interruptedCount: 1,
        descendantThreadCount: 7,
        hideTokenColumn: false,
        maxRowTokens: 18_400,
        timeline: { minStartMs: NOW - 60_000, maxEndMs: NOW, spanMs: 60_000 },
        totalCount: 7,
        loadedCount: 7,
        runningCount: 1,
        failedCount: 1,
        completedCount: 4,
      },
    });

    const runs = [{ id: RunId.make("run-1"), status: "completed" }] as const;
    const loadedMap = new Map<string, number>([["child-1", 18_400]]);

    await using _screen = await render(
      <ComposerTelemetryBar
        cwd="/repo/sub"
        repositoryRoot="/repo"
        runs={runs}
        isForkThread
        awaitingApproval
        loadedSubagentTokensByThreadId={loadedMap}
        telemetry={{
          turnCount: 39,
          stepCount: 1748,
          totalInputTokens: 398_400,
          totalCachedInputTokens: 385_651,
          totalOutputTokens: 12_800,
          totalOutputDurationMs: 53_333,
          timedOutputTokens: 12_800,
          compactionCount: 0,
        }}
        subagents={rows.map((row) => row.subagent)}
        onSelectThread={onSelectThread}
        onOpenChangedFile={onOpenChangedFile}
        onJumpToTarget={onJumpToTarget}
      />,
    );

    expect(mockState.derive).not.toHaveBeenCalled();
    await userEvent.click(page.getByRole("button", { name: /39 turns/i }));
    expect(mockState.derive).toHaveBeenCalledWith(
      expect.objectContaining({
        runs,
        workspaceRoot: "/repo/sub",
        repositoryRoot: "/repo",
        isForkThread: true,
        awaitingApproval: true,
        loadedSubagentTokensByThreadId: loadedMap,
      }),
    );

    const dialog = page.getByRole("dialog");
    await userEvent.click(dialog.getByRole("tab", { name: "Subagents" }));
    await expect.element(dialog.getByText(/7 subagents/i)).toBeVisible();

    const runningPill = dialog.getByRole("button", { name: /^Running 1$/ });
    const failedPill = dialog.getByRole("button", { name: /^Failed 1$/ });
    const completedPill = dialog.getByRole("button", { name: /^Completed 4$/ });
    const interruptedPill = dialog.getByRole("button", { name: /^Interrupted 1$/ });
    await expect.element(runningPill).toBeVisible();
    await expect.element(failedPill).toBeVisible();
    await expect.element(completedPill).toBeVisible();
    await expect.element(interruptedPill).toBeVisible();
    const capsuleSum = [runningPill, failedPill, completedPill, interruptedPill].reduce(
      (sum, pill) => sum + Number(pill.element().textContent?.match(/\d+/)?.[0] ?? 0),
      0,
    );
    expect(capsuleSum).toBe(7);

    const table = dialog.getByRole("table");
    await expect.element(table.getByText("Tokens", { exact: true })).toBeVisible();
    expect(
      Array.from(table.element().querySelectorAll("thead th")).map((th) => th.textContent?.trim()),
    ).toContain("Tokens");
    await expect.element(table.getByText("Audit module 1")).toBeVisible();
    await expect.element(table.getByText("18.4K")).toBeVisible();
    await expect.element(table.getByText("Audit module 7")).toBeVisible();
    expect(table.element().querySelectorAll("tbody tr")).toHaveLength(7);

    await userEvent.click(completedPill);
    await expect.element(completedPill).toHaveAttribute("aria-pressed", "true");
    expect(table.element().querySelectorAll("tbody tr")).toHaveLength(4);
    await expect.element(table.getByText("Audit module 1")).not.toBeInTheDocument();
    await expect.element(table.getByText("Audit module 7")).toBeVisible();

    await userEvent.click(completedPill);
    await expect.element(completedPill).toHaveAttribute("aria-pressed", "false");
    expect(table.element().querySelectorAll("tbody tr")).toHaveLength(7);

    using scrollSpy = vi.spyOn(HTMLElement.prototype, "scrollIntoView");
    const ganttBar = dialog
      .element()
      .querySelector('[data-slot="telemetry-subagent-gantt"]')!
      .querySelectorAll("button")[4]!;
    await userEvent.click(ganttBar);
    const fifthRow = table.element().querySelectorAll("tbody tr")[4]!;
    expect(fifthRow.className).toContain("bg-telemetry-cat-blue-surface");
    expect(scrollSpy).toHaveBeenCalledTimes(1);
    expect(scrollSpy.mock.instances[0]).toBe(fifthRow);

    await userEvent.click(table.getByRole("button", { name: "Audit module 7" }));
    await expect.element(dialog).not.toBeInTheDocument();
    expect(onSelectThread).toHaveBeenCalledWith(remoteThread, remoteEnv);

    // Restore remembered tab to Overview so test ordering stays independent.
    await userEvent.click(page.getByRole("button", { name: /39 turns/i }));
    await userEvent.click(page.getByRole("dialog").getByRole("tab", { name: "Overview" }));
  });

  it("hides subagent Tokens column when hideTokenColumn is true and shows it when false", async () => {
    const rows = Array.from({ length: 3 }, (_, i) => {
      const idx = i + 1;
      return {
        statusBucket: "completed" as const,
        timelineRange: null,
        subagent: makeSubagent(idx),
        displayTitle: `Worker ${idx}`,
        fullTitle: `Worker ${idx}`,
        modelLabel: "gpt-5.4",
        durationMs: idx * 2_000,
        totalTokens: idx === 1 ? 12_000 : null,
        statusGroup: "completed" as const,
      };
    });
    const baseSummary = {
      interruptedCount: 0,
      descendantThreadCount: 3,
      maxRowTokens: 12_000,
      timeline: null,
      totalCount: 3,
      loadedCount: 3,
      runningCount: 0,
      failedCount: 0,
      completedCount: 3,
    };

    const { model: hiddenModel } = setup({
      subagentRows: rows,
      subagentsSummary: { ...baseSummary, hideTokenColumn: true },
    });

    await using screen = await render(
      <ComposerTelemetryDialog open onOpenChange={vi.fn()} model={hiddenModel} now={NOW} />,
    );

    const dialog = page.getByRole("dialog");
    await userEvent.click(dialog.getByRole("tab", { name: "Subagents" }));
    const table = dialog.getByRole("table");
    await expect.element(table.getByText("Tokens", { exact: true })).not.toBeInTheDocument();
    expect(
      Array.from(table.element().querySelectorAll("thead th")).map((th) => th.textContent?.trim()),
    ).not.toContain("Tokens");
    await expect.element(table.getByText("12K")).not.toBeInTheDocument();
    expect(table.element().querySelectorAll("tbody tr")[0]!.querySelectorAll("td")).toHaveLength(4);

    const { model: visibleModel } = setup({
      subagentRows: rows,
      subagentsSummary: { ...baseSummary, hideTokenColumn: false },
    });
    await screen.rerender(
      <ComposerTelemetryDialog open onOpenChange={vi.fn()} model={visibleModel} now={NOW} />,
    );
    await expect.element(table.getByText("Tokens", { exact: true })).toBeVisible();
    expect(
      Array.from(table.element().querySelectorAll("thead th")).map((th) => th.textContent?.trim()),
    ).toContain("Tokens");
    await expect.element(table.getByText("12K")).toBeVisible();
    expect(table.element().querySelectorAll("tbody tr")[0]!.querySelectorAll("td")).toHaveLength(5);

    await userEvent.click(dialog.getByRole("tab", { name: "Overview" }));
  });

  it("displays reported currency cost, cache savings, ownership split, and compacted-pending context on Tokens tab", async () => {
    const { model } = setup({
      costAndQuotaHasData: true,
      context: makeMockContext({
        usedTokens: null,
        modelMaxTokens: 512_000,
        autoCompactThreshold: 400_000,
        autoCompactThresholdSource: "observed",
        isCompactedPending: true,
        beforeTokenCount: 185_000,
      }),
      tokenBreakdown: {
        ...makeBaseViewModel().tokenBreakdown,
        showSubagentSplit: true,
        ownershipRows: [
          {
            id: "main_thread",
            tokens: 300_000,
            percent: 73.0,
            percentLabel: "73.0%",
            color: "var(--emerald-accent)",
          },
          {
            id: "subagents",
            tokens: 111_200,
            percent: 27.0,
            percentLabel: "27.0%",
            color: "var(--warning)",
          },
        ],
      },
      cost: {
        reported: { amount: 1.45, currency: "EUR" },
        estimatedCostUsd: 2.1,
        cacheSavingsUsd: 0.85,
      },
    });

    await using screen = await render(
      <ComposerTelemetryDialog open onOpenChange={vi.fn()} model={model} now={NOW} />,
    );

    const dialog = page.getByRole("dialog");
    await userEvent.click(dialog.getByRole("tab", { name: "Tokens" }));
    await expect.element(dialog.getByText("Compacted / 400K")).toBeVisible();
    await expect
      .element(dialog.getByText("Context usage updates after the next reply."))
      .toBeVisible();
    await expect.element(dialog.getByText("Before 185K")).toBeVisible();
    await expect.element(dialog.getByRole("button", { name: "Context budget info" })).toBeVisible();
    await expect.element(dialog.getByText("Main thread vs subagents")).toBeVisible();
    await expect.element(dialog.getByText(/€1\.45|1\.45/)).toBeVisible();
    await expect.element(dialog.getByText(/Saved \$0\.85 from cache/i)).toBeVisible();

    const { model: freeModel } = setup({
      costAndQuotaHasData: true,
      context: makeMockContext({
        usedTokens: 194_560,
        modelMaxTokens: 512_000,
      }),
      cost: {
        reported: { amount: 0, currency: "USD" },
        estimatedCostUsd: 2.1,
        cacheSavingsUsd: null,
      },
    });
    await screen.rerender(
      <ComposerTelemetryDialog open onOpenChange={vi.fn()} model={freeModel} now={NOW} />,
    );
    await expect.element(dialog.getByText("$0.00")).toBeVisible();
    await expect.element(dialog.getByText("Reported")).toBeVisible();
    await expect.element(dialog.getByText("$2.10")).not.toBeInTheDocument();
    const contextSection = dialog
      .element()
      .querySelector('[data-slot="telemetry-context-window"]')!;
    expect(contextSection.textContent).toContain("38%");
    await expect.element(dialog.getByText("194.6K / 512K")).toBeVisible();
    await expect.element(dialog.getByText("Remaining")).toBeVisible();
    await expect.element(dialog.getByText("317.4K (62%)")).toBeVisible();

    const { model: subtotal } = setup({
      costAndQuotaHasData: true,
      cost: { reported: null, estimatedCostUsd: 2.1, cacheSavingsUsd: null, isPartial: true },
    });
    await screen.rerender(
      <ComposerTelemetryDialog open onOpenChange={vi.fn()} model={subtotal} now={NOW} />,
    );
    await expect.element(dialog.getByText("\u2265 $2.10")).toBeVisible();

    const { model: calibratedModel } = setup({
      costAndQuotaHasData: false,
      context: makeMockContext({
        usedTokens: 194_560,
        modelMaxTokens: 512_000,
        autoCompactThreshold: 400_000,
        autoCompactThresholdSource: "observed",
      }),
    });
    await screen.rerender(
      <ComposerTelemetryDialog open onOpenChange={vi.fn()} model={calibratedModel} now={NOW} />,
    );
    await expect.element(dialog.getByText("194.6K / 400K")).toBeVisible();
    expect(contextSection.textContent).toContain("49%");
    await expect.element(dialog.getByText("205.4K (51%)")).toBeVisible();
    expect(dialog.element().querySelector('[data-slot="telemetry-cost-quota"]')).toBeNull();

    const { model: overshootModel } = setup({
      context: makeMockContext({
        usedTokens: 430_000,
        modelMaxTokens: 512_000,
        autoCompactThreshold: 400_000,
        autoCompactThresholdSource: "observed",
      }),
    });
    await screen.rerender(
      <ComposerTelemetryDialog open onOpenChange={vi.fn()} model={overshootModel} now={NOW} />,
    );
    await expect.element(dialog.getByText("430K / 400K")).toBeVisible();
    expect(contextSection.textContent).toContain("100%");
    await expect.element(dialog.getByText("0 (0%)")).toBeVisible();
    await expect
      .element(dialog.getByText("Reached estimated auto-compact threshold"))
      .toBeVisible();

    await userEvent.click(dialog.getByRole("tab", { name: "Overview" }));
  });

  it("opens in-dialog step detail drawer for Top 5 and tool calls, fetches omitted output, and keeps dialog open on Back/Escape", async () => {
    const onOpenChange = vi.fn();
    const onJumpToTarget = vi.fn();
    const envId = EnvironmentId.make("env-1");
    const threadId = ThreadId.make("thread-1");
    const runId = RunId.make("run-1");
    const cmdId = TurnItemId.make("cmd-omitted-1");
    const wireCmd = {
      id: cmdId,
      threadId,
      runId,
      nodeId: NodeId.make("node-1"),
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 1,
      title: null,
      startedAt: null,
      completedAt: null,
      updatedAt: DT,
      type: "command_execution" as const,
      status: "completed" as const,
      input: "git status --short",
      outputOmitted: true,
      exitCode: 0,
    };
    const fetchedCmd = {
      ...wireCmd,
      outputOmitted: false,
      output: "M apps/web/src/index.css\n?? new-file.ts",
    };
    const fetchSpy = vi.fn(() => Atom.make(AsyncResult.success({ item: fetchedCmd })));
    const target = {
      turnItemId: cmdId,
      providerTurnId: "pt-1",
      runId,
      turnOrdinal: 1,
      unloaded: false,
    };
    const { model } = setup({
      topSlowSteps: [
        {
          bucketId: "terminal_commands",
          sharePercent: 100,
          itemId: cmdId,
          stepOrdinal: 2,
          turnOrdinal: 1,
          toolName: "command_execution",
          detailLabel: "git status --short",
          durationMs: 24_000,
          estimatedTokens: 82,
          failed: false,
          jumpTarget: target,
        },
      ],
      toolDistribution: [
        makeEmptyBucket("file_read_search"),
        {
          ...makeEmptyBucket("terminal_commands"),
          count: 1,
          percent: 100,
          maxRatioPercent: 100,
          estimatedTokens: 82,
          omittedCount: 1,
          calls: [
            {
              itemId: cmdId,
              stepOrdinal: 2,
              turnOrdinal: 1,
              toolName: "command_execution",
              label: "git status --short",
              durationMs: 24_000,
              estimatedTokens: 82,
              failed: false,
              exitCode: 0,
              omitted: true,
              loopStreak: null,
              jumpTarget: target,
            },
          ],
        },
        makeEmptyBucket("code_edits_writes"),
        makeEmptyBucket("subagents_mcp"),
      ],
    });

    await using _screen = await render(
      <ComposerTelemetryDialog
        open
        onOpenChange={onOpenChange}
        environmentId={envId}
        turnItemDetailSource={fetchSpy}
        turnItems={[wireCmd]}
        model={model}
        now={NOW}
        onJumpToTarget={onJumpToTarget}
      />,
    );

    const dialog = page.getByRole("dialog");
    await userEvent.click(dialog.getByRole("button", { name: /git status --short/i }));
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(fetchSpy).toHaveBeenCalledTimes(1);
    const drawer = dialog.element().querySelector('[data-slot="telemetry-step-detail-drawer"]');
    expect(drawer).not.toBeNull();
    await expect.element(dialog.getByText(/M apps\/web\/src\/index\.css/)).toBeVisible();

    await userEvent.keyboard("{Escape}");
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(dialog.element().querySelector('[data-slot="telemetry-step-detail-drawer"]')).toBeNull();

    await userEvent.click(dialog.getByRole("tab", { name: "Tools" }));
    await userEvent.click(dialog.getByRole("button", { name: /Terminal commands/i }));
    await userEvent.click(dialog.getByRole("button", { name: /git status --short/i }));
    expect(onOpenChange).not.toHaveBeenCalled();
    await expect.element(dialog.getByText(/M apps\/web\/src\/index\.css/)).toBeVisible();

    await userEvent.click(dialog.getByRole("button", { name: "Back" }));
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(dialog.element().querySelector('[data-slot="telemetry-step-detail-drawer"]')).toBeNull();

    await userEvent.click(dialog.getByRole("button", { name: /git status --short/i }));
    await userEvent.click(dialog.getByRole("button", { name: "Locate in chat" }));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(onJumpToTarget).toHaveBeenCalledWith(target);

    await userEvent.click(dialog.getByRole("tab", { name: "Overview" }));
  });

  it("loads disabled skills, filters chips, expands via click and keyboard, and previews SKILL.md + bundled files without desktopBridge", async () => {
    const previousBridge = window.desktopBridge;
    Object.defineProperty(window, "desktopBridge", {
      value: undefined,
      configurable: true,
      writable: true,
    });
    using _restoreBridge = {
      [Symbol.dispose]() {
        Object.defineProperty(window, "desktopBridge", {
          value: previousBridge,
          configurable: true,
          writable: true,
        });
      },
    };
    expect(window.desktopBridge).toBeUndefined();

    const envId = EnvironmentId.make("env-remote");
    const providerId = ProviderInstanceId.make("codex-remote");
    const onOpenChange = vi.fn();
    const onOpenSkillManager = vi.fn();
    const disabledSkill: ServerProviderSkill = {
      name: "legacy-helper",
      displayName: "Legacy Helper",
      description: "Full description restored from server list RPC",
      path: "/remote/.codex/skills/.coop-disabled/legacy-helper/SKILL.md",
      scope: "user",
      enabled: false,
    };
    const enabledSkills: ReadonlyArray<ServerProviderSkill> = Array.from(
      { length: 6 },
      (_, idx) => ({
        name: `skill-${idx + 1}`,
        displayName: `Skill ${idx + 1}`,
        path: `/remote/.codex/skills/skill-${idx + 1}/SKILL.md`,
        scope: idx % 2 === 0 ? "user" : "workspace",
        enabled: true,
      }),
    );
    const { model } = setup();
    mockState.derive.mockImplementation((input) => {
      const skills = input.skills ?? [];
      const skillRows = skills.map((skill) => {
        const count = skill.name === "skill-1" ? 2 : skill.name === disabledSkill.name ? 1 : 0;
        return {
          key: skill.path,
          skill,
          enabled: skill.enabled !== false,
          count,
          mainCount: count,
          subagentCount: 0,
          firstTriggerTarget: null,
        };
      });
      const enabledCount = skillRows.filter((row) => row.enabled).length;
      const disabledCount = skillRows.length - enabledCount;
      const triggeredCount = skillRows.filter((row) => row.count > 0).length;
      return makeBaseViewModel({
        skillRows,
        skillsSummary: {
          totalCount: skillRows.length,
          enabledCount,
          disabledCount,
          triggeredCount,
          mainTriggeredCount: triggeredCount,
          subagentTriggeredCount: 0,
        },
      });
    });
    mockState.listProviderSkills.mockResolvedValue(
      AsyncResult.success({
        skills: [
          {
            key: enabledSkills[0]!.path,
            name: enabledSkills[0]!.name,
            displayName: enabledSkills[0]!.displayName,
            description: "Merged enabled description from server list RPC",
            path: enabledSkills[0]!.path,
            scope: "user",
            enabled: true,
            updatedAtMs: null,
            manageable: false,
            canToggle: false,
            canTrash: false,
            canReveal: false,
          },
          {
            key: disabledSkill.path,
            name: disabledSkill.name,
            displayName: disabledSkill.displayName,
            description: disabledSkill.description,
            path: disabledSkill.path,
            scope: "user",
            enabled: false,
            updatedAtMs: null,
            manageable: false,
            canToggle: false,
            canTrash: false,
            canReveal: false,
          },
        ],
      }),
    );
    mockState.readProviderSkillDetail.mockImplementation(
      ({ input }: { input: { skillPath: string } }) =>
        Promise.resolve(
          AsyncResult.success(
            input.skillPath === disabledSkill.path
              ? {
                  name: disabledSkill.name,
                  displayName: disabledSkill.displayName,
                  agentId: "codex",
                  description: "Detailed description from on-demand SKILL.md RPC",
                  enabled: false,
                  rawContent: "---\nname: legacy-helper\n---\n# Legacy Guide\nUse carefully.",
                  bodyMarkdown: "# Legacy Guide\nUse carefully.",
                  skillPath: disabledSkill.path,
                  skillDirPath: "/remote/.codex/skills/.coop-disabled/legacy-helper",
                  updatedAtMs: null,
                  bundledFiles: ["references/checklist.md"],
                  scopeLabel: "User",
                  manageable: false,
                }
              : {
                  name: enabledSkills[0]!.name,
                  displayName: enabledSkills[0]!.displayName,
                  agentId: "codex",
                  description: "",
                  enabled: true,
                  rawContent: "# Skill 1\nBody text.",
                  bodyMarkdown: "# Skill 1\nBody text.",
                  skillPath: enabledSkills[0]!.path,
                  skillDirPath: "/remote/.codex/skills/skill-1",
                  updatedAtMs: null,
                  bundledFiles: [],
                  scopeLabel: "User",
                  manageable: false,
                },
          ),
        ),
    );
    let resolveLateBundledFile: ((value: unknown) => void) | null = null;
    mockState.readProviderSkillBundledFile
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveLateBundledFile = resolve;
          }),
      )
      .mockResolvedValue(
        AsyncResult.success({
          relativePath: "references/checklist.md",
          content: "- Verify remote RPC read",
          truncated: false,
          byteLength: 24,
        }),
      );

    await using _screen = await render(
      <ComposerTelemetryDialog
        open
        onOpenChange={onOpenChange}
        environmentId={envId}
        providerInstanceId={providerId}
        cwd="/remote/project"
        skills={enabledSkills}
        model={model}
        now={NOW}
        onOpenSkillManager={onOpenSkillManager}
      />,
    );

    const dialog = page.getByRole("dialog");
    await userEvent.click(dialog.getByRole("tab", { name: "Tools" }));
    expect(mockState.listProviderSkills).toHaveBeenCalledTimes(1);

    await expect.element(dialog.getByRole("button", { name: "+1" })).toBeVisible();
    await userEvent.click(dialog.getByRole("button", { name: "+1" }));
    await expect.element(dialog.getByRole("button", { name: "Show less" })).toBeVisible();
    await userEvent.click(dialog.getByRole("button", { name: /Legacy Helper/ }));
    await expect.element(dialog.getByText("Legacy Guide")).toBeVisible();
    await userEvent.click(dialog.getByRole("button", { name: "Show less" }));
    await expect.element(dialog.getByRole("button", { name: "+1" })).toBeVisible();
    expect(dialog.element().querySelector('[data-slot="telemetry-skill-detail"]')).toBeNull();

    await userEvent.click(dialog.getByRole("button", { name: /Skill 1/ }));
    await expect
      .element(dialog.getByText("Merged enabled description from server list RPC"))
      .toBeVisible();

    await userEvent.click(dialog.getByRole("button", { name: /^Disabled\s*1$/ }));
    expect(dialog.element().querySelector('[data-slot="telemetry-skill-detail"]')).toBeNull();
    const chip = dialog.getByRole("button", { name: /Legacy Helper/ });
    await expect.element(chip).toHaveAttribute("aria-pressed", "false");
    (chip.element() as HTMLButtonElement).focus();
    await userEvent.keyboard("{Enter}");
    await expect.element(chip).toHaveAttribute("aria-pressed", "true");
    await userEvent.keyboard(" ");
    await expect.element(chip).toHaveAttribute("aria-pressed", "false");
    await userEvent.click(chip);
    await expect.element(chip).toHaveAttribute("aria-pressed", "true");
    await expect
      .element(dialog.getByText("Detailed description from on-demand SKILL.md RPC"))
      .toBeVisible();
    await expect.element(dialog.getByText("Legacy Guide")).toBeVisible();
    await expect.element(dialog.getByText("Use carefully.")).toBeVisible();

    await userEvent.click(dialog.getByRole("button", { name: "references/checklist.md" }));
    await expect.element(dialog.getByText("Loading file…")).toBeVisible();
    await userEvent.click(dialog.getByRole("button", { name: "Close bundled file preview" }));
    await expect.element(dialog.getByText("Loading file…")).not.toBeInTheDocument();
    await act(async () => {
      resolveLateBundledFile?.(
        AsyncResult.success({
          relativePath: "references/checklist.md",
          content: "- Stale late response",
          truncated: false,
          byteLength: 21,
        }),
      );
    });
    await expect.element(dialog.getByText("- Stale late response")).not.toBeInTheDocument();

    await userEvent.click(dialog.getByRole("button", { name: "references/checklist.md" }));
    await expect.element(dialog.getByText("- Verify remote RPC read")).toBeVisible();

    await userEvent.click(dialog.getByRole("button", { name: "Open skill manager" }));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(onOpenSkillManager).toHaveBeenCalledWith(disabledSkill.path);
  });

  it("explains the speed denominator on both the composer and the dialog", async () => {
    setup({
      metricStrip: { ...makeBaseViewModel().metricStrip, averageTtftMs: 500 },
    });
    await using _screen = await render(
      <ComposerTelemetryBar
        telemetry={{
          turnCount: 1,
          stepCount: 2,
          totalInputTokens: 1200,
          totalCachedInputTokens: 0,
          totalOutputTokens: 800,
          timedOutputTokens: 480,
          totalOutputDurationMs: 2000,
        }}
      />,
    );
    const trigger = page.getByRole("button", { name: /240.0 tok\/s/ });
    await userEvent.hover(trigger);
    await expect.element(page.getByText("Model generation time", { exact: true })).toBeVisible();
    const description = page.getByText(/main thread.*local tool runs, approval waits/i);
    await expect.element(description).toBeVisible();
    await userEvent.click(trigger);
    const dialog = page.getByRole("dialog");
    await userEvent.hover(dialog.getByText("Speed", { exact: true }));
    await expect.element(page.getByText("480 output tokens over 2.0s")).toBeVisible();
    await expect.element(description).toBeVisible();
    await expect.element(page.getByText(/TTFT measures time from dispatch/)).toBeVisible();
  });

  it("renders split trends, valid generation rates, compaction usage and the active 1Hz clock", async () => {
    using _timers = fakeTimers();
    vi.setSystemTime(NOW);
    const { model } = setup({
      header: {
        status: "running",
        activeActionKind: "tool",
        activeActionDetail: "Running check",
        activeStepElapsedMs: 1_000,
        scopeKind: "full_thread",
        loadedTurnCount: 2,
        totalTurnCount: 2,
      },
      compaction: {
        totalCount: 1,
        loadedCount: 0,
        unloadedEarlierCount: 1,
        usage: {
          inputTokens: 1_200,
          outputTokens: 180,
          cachedInputTokens: 400,
          cacheCreationTokens: 0,
          totalTokens: 1_380,
        },
        latest: null,
      },
      turnTrends: [
        {
          turnId: "t-split",
          turnOrdinal: 1,
          cachedInputTokens: 6_000,
          uncachedInputTokens: 4_000,
          inputTokens: 10_000,
          outputTokens: 1_000,
          totalTurnTokens: 11_000,
          usedTokens: 11_000,
          maxTokens: 100_000,
          cacheHitPercent: 60,
          cacheDropPoints: null,
          durationMs: 3_000,
          ttftMs: 240,
          outputDurationMs: 2_500,
          costUsd: 0.05,
          compacted: false,
          warning: false,
          hasAnomaly: false,
          anomalyCount: 0,
          jumpTarget: {
            turnItemId: null,
            providerTurnId: "t-split",
            runId: null,
            turnOrdinal: 1,
            unloaded: false,
          },
        },
        {
          turnId: "t-nocache",
          turnOrdinal: 2,
          cachedInputTokens: null,
          uncachedInputTokens: null,
          inputTokens: 8_000,
          outputTokens: 800,
          totalTurnTokens: 8_800,
          usedTokens: 8_800,
          maxTokens: 100_000,
          cacheHitPercent: null,
          cacheDropPoints: null,
          durationMs: 4_000,
          ttftMs: 310,
          outputDurationMs: 1_600,
          costUsd: null,
          compacted: false,
          warning: false,
          hasAnomaly: false,
          anomalyCount: 0,
          jumpTarget: {
            turnItemId: null,
            providerTurnId: "t-nocache",
            runId: null,
            turnOrdinal: 2,
            unloaded: false,
          },
        },
      ],
    });

    await using screen = await render(
      <ComposerTelemetryDialog
        open
        onOpenChange={() => {}}
        onJumpToTarget={() => {}}
        model={model}
        now={NOW}
      />,
    );

    const dialog = page.getByRole("dialog");
    // Switch to Overview explicitly in case prior test left another tab remembered.
    await userEvent.click(dialog.getByRole("tab", { name: "Overview" }));
    const segments = Array.from(dialog.element().querySelectorAll("[data-bar-segment]")).map((el) =>
      el.getAttribute("data-bar-segment"),
    );
    expect(segments).toEqual(["cached", "uncached", "output", "input", "output"]);

    await userEvent.hover(dialog.getByRole("button", { name: "Turn 1" }));
    await expect.element(dialog.getByText("240ms")).toBeVisible();
    await expect.element(dialog.getByText("400.0 tok/s")).toBeVisible();
    await expect
      .element(dialog.getByText(/main thread.*local tool runs, approval waits/i))
      .toBeVisible();
    await userEvent.hover(dialog.getByRole("button", { name: "Turn 2" }));
    await expect.element(dialog.getByText("310ms")).toBeVisible();
    await expect.element(dialog.getByText(/tok\/s/)).not.toBeInTheDocument();

    // Active visible 1Hz ticks advance `now` passed to derive.
    const callsBefore = mockState.derive.mock.calls.length;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000);
    });
    const lastNow = mockState.derive.mock.calls.at(-1)?.[0].now;
    expect(mockState.derive.mock.calls.length).toBeGreaterThan(callsBefore);
    expect(lastNow).toBe(NOW + 2_000);

    // Pause ticks when document becomes hidden.
    const visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    const callsWhileHidden = mockState.derive.mock.calls.length;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3_000);
    });
    expect(mockState.derive.mock.calls.length).toBe(callsWhileHidden);

    // Resume and immediately catch up when visible again.
    visibility.mockReturnValue("visible");
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(mockState.derive.mock.calls.at(-1)?.[0].now).toBe(NOW + 5_000);
    visibility.mockRestore();

    // Verify compactionUsage renders on Tokens tab.
    await userEvent.click(dialog.getByRole("tab", { name: "Tokens" }));
    await expect.element(dialog.getByText("Input 1.2K")).toBeVisible();
    await expect.element(dialog.getByText("Output 180")).toBeVisible();

    // Transition to idle: 1Hz clock must stop ticking.
    mockState.derive.mockReturnValue(
      makeBaseViewModel({
        header: {
          status: "idle",
          activeActionKind: null,
          activeActionDetail: null,
          activeStepElapsedMs: null,
          scopeKind: "full_thread",
          loadedTurnCount: 2,
          totalTurnCount: 2,
        },
      }),
    );
    await screen.rerender(
      <ComposerTelemetryDialog
        open
        onOpenChange={() => {}}
        onJumpToTarget={() => {}}
        model={model}
        now={NOW}
      />,
    );
    const callsAfterIdle = mockState.derive.mock.calls.length;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3_000);
    });
    expect(mockState.derive.mock.calls.length).toBe(callsAfterIdle);
  });

  it("exposes telemetry slots and wraps metric strip, token tab, and step detail drawer on narrow screens", async () => {
    const previousViewport = { width: window.innerWidth, height: window.innerHeight };
    await page.viewport(390, 844);
    await using _viewport = {
      [Symbol.asyncDispose]: () => page.viewport(previousViewport.width, previousViewport.height),
    };

    const longPath =
      "apps/web/src/components/chat/telemetry/extremely-long-segment-name-for-narrow-screen-wrapping-check/TelemetryStepDetailDrawer.tsx";
    const longValue = "https://example.invalid/".concat("segment-".repeat(18), "tail");
    const stepItemId = TurnItemId.make("item-narrow-step");
    const threadId = ThreadId.make("t-1");
    const runId = RunId.make("run-narrow");
    const vm = makeBaseViewModel({
      context: makeMockContext({
        usedTokens: 430_000,
        modelMaxTokens: 512_000,
        autoCompactThreshold: 400_000,
      }),
      topSlowSteps: [
        {
          bucketId: "file_read_search",
          sharePercent: 100,
          itemId: stepItemId,
          stepOrdinal: 7,
          turnOrdinal: 2,
          toolName: "read_very_long_diagnostic_telemetry_payload",
          detailLabel: longPath,
          durationMs: 420,
          estimatedTokens: 1_800,
          failed: false,
          jumpTarget: {
            turnItemId: stepItemId,
            providerTurnId: "pt-narrow",
            runId,
            turnOrdinal: 2,
            unloaded: false,
          },
        },
      ],
      usageLimits: {
        cards: [
          {
            key: "limit-1",
            providerLabel: "Primary Workspace Provider",
            windowLabel: "Five-hour rolling token budget window",
            showProviderLabel: true,
            remainingPercent: 42,
            resetsLabel: "Resets in 2h 15m",
            tone: "warning",
            fillColor: "var(--warning)",
          },
        ],
        unavailableMessage: null,
      },
      costAndQuotaHasData: true,
    });
    const turnItems = [
      {
        id: stepItemId,
        threadId,
        runId,
        nodeId: NodeId.make("node-narrow"),
        providerThreadId: null,
        providerTurnId: "pt-narrow",
        nativeItemRef: null,
        parentItemId: null,
        ordinal: 7,
        title: null,
        startedAt: null,
        completedAt: null,
        updatedAt: DT,
        type: "dynamic_tool" as const,
        status: "completed" as const,
        toolName: "read_very_long_diagnostic_telemetry_payload",
        input: {
          very_long_argument_key_name_without_spaces: longValue,
          filePath: longPath,
        },
        output: longValue,
      },
    ];
    mockState.derive.mockReturnValue(vm);
    const model = makeBaseTelemetry();

    await using _screen = await render(
      <ComposerTelemetryDialog
        open
        onOpenChange={() => {}}
        onJumpToTarget={() => {}}
        model={model}
        turnItems={turnItems as never}
        now={NOW}
      />,
    );

    const dialog = page.getByRole("dialog");
    const telemetryDialog = dialog.element().querySelector('[data-slot="telemetry-dialog"]');
    expect(telemetryDialog).not.toBeNull();

    const tabs = dialog.element().querySelector<HTMLElement>('[data-slot="telemetry-tabs"]');
    expect(tabs).not.toBeNull();
    expect(tabs!.classList.contains("overflow-x-auto")).toBe(true);
    expect(tabs!.classList.contains("scrollbar-none")).toBe(true);
    expect(getComputedStyle(tabs!).overflowX).toBe("auto");

    const strip = dialog
      .element()
      .querySelector<HTMLElement>('[data-slot="telemetry-metric-strip"]');
    expect(strip).not.toBeNull();
    expect(getComputedStyle(strip!).gridTemplateColumns.split(" ").length).toBe(2);
    expect(getComputedStyle(strip!).paddingLeft).toBe("16px");
    expect(strip!.scrollWidth).toBeLessThanOrEqual(strip!.clientWidth + 1);

    await userEvent.click(dialog.getByRole("tab", { name: "Tokens" }));
    const tokenTab = dialog
      .element()
      .querySelector<HTMLElement>('[data-slot="telemetry-token-tab"]');
    expect(tokenTab).not.toBeNull();
    const totalsGrid = tokenTab!.querySelector<HTMLElement>(
      '[data-slot="telemetry-exact-totals"] > div',
    );
    expect(totalsGrid).not.toBeNull();
    expect(getComputedStyle(totalsGrid!).gridTemplateColumns.split(" ").length).toBe(2);
    expect(tokenTab!.scrollWidth).toBeLessThanOrEqual(tokenTab!.clientWidth + 1);

    await userEvent.click(dialog.getByRole("tab", { name: "Overview" }));
    await userEvent.click(dialog.getByText(longPath));
    const drawer = dialog
      .element()
      .querySelector<HTMLElement>('[data-slot="telemetry-step-detail-drawer"]');
    expect(drawer).not.toBeNull();
    const argRow = drawer!.querySelector<HTMLElement>("dl > div");
    expect(argRow).not.toBeNull();
    expect(getComputedStyle(argRow!).gridTemplateColumns.split(" ").length).toBe(1);
    expect(drawer!.scrollWidth).toBeLessThanOrEqual(drawer!.clientWidth + 1);
  });
});
