import type { PostCompactionPendingContext } from "@coop-code/client-runtime/state/context-window";
import type { ThreadStructure } from "@coop-code/client-runtime/state/shell";
import type {
  AutoCompactThresholdSource,
  CompactionTrigger,
  OrchestrationV2Subagent,
  OrchestrationV2ThreadTelemetry,
  ProviderInstanceId,
  ServerProvider,
  ServerProviderSkill,
  ThreadTokenUsageSnapshot,
  UsageLimitSourceSnapshots,
} from "@coop-code/contracts";
import type { formatResetsIn } from "@coop-code/shared/usageLimitsCopy";

import type { ContextUsageTone } from "../ContextUsageMiniPill";
import type { ComposerTelemetryInput, ComposerTelemetryModel } from "../composerTelemetry.logic";
import type { describeThreadContextBudget } from "../threadDetailsContext.logic";

export type TelemetryDialogTurnItem = ThreadStructure["turnItems"][number];
export type MessageResolver = Parameters<typeof formatResetsIn>[2];

export type DialogTurn = NonNullable<ComposerTelemetryInput["providerTurns"]>[number];
export type ToolItem = Extract<
  TelemetryDialogTurnItem,
  {
    type:
      | "command_execution"
      | "file_change"
      | "file_search"
      | "web_search"
      | "dynamic_tool"
      | "subagent";
  }
>;
export type ChildItem = Extract<ToolItem, { type: "subagent" }>;
export type TelemetryToolBucketId = ToolDistributionBucket["id"];
export type BucketId = TelemetryToolBucketId;
export type Interval = readonly [number, number];

export interface TelemetryDialogContextWindow {
  readonly estimated?: boolean | null | undefined;
  readonly cost?: ThreadTokenUsageSnapshot["cost"] | null;
  readonly usedTokens?: number | null | undefined;
  readonly maxTokens?: number | null | undefined;
  readonly autoCompactThreshold?: number | null | undefined;
  readonly autoCompactThresholdSource?: AutoCompactThresholdSource | null | undefined;
  readonly compactsAutomatically?: boolean | null | undefined;
}

export interface ComposerTelemetryDialogLogicInput {
  readonly workspaceRoot?: string | null | undefined;
  readonly repositoryRoot?: string | null | undefined;
  readonly checkpoints?:
    | ReadonlyArray<
        Pick<
          ThreadStructure["checkpoints"][number],
          "id" | "runId" | "status" | "files" | "filesTotal"
        >
      >
    | undefined;
  readonly runs?: ComposerTelemetryInput["runs"];
  readonly isForkThread?: boolean | undefined;
  readonly awaitingApproval?: boolean | undefined;
  readonly loadedSubagentTokensByThreadId?: ReadonlyMap<string, number> | undefined;
  readonly providerTurns?: ComposerTelemetryInput["providerTurns"];
  readonly liveTokenUsage?: ComposerTelemetryInput["liveTokenUsage"];
  readonly allowUsageLimits?: boolean | undefined;
  readonly historyIncomplete?: boolean | undefined;
  readonly telemetry?: OrchestrationV2ThreadTelemetry | undefined;
  readonly model: ComposerTelemetryModel;
  readonly isSubagentThread?: boolean | undefined;
  readonly contextWindow?: TelemetryDialogContextWindow | null | undefined;
  readonly postCompactionPending?: PostCompactionPendingContext | null | undefined;
  readonly modelMaxContextTokens?: number | null | undefined;
  readonly presetMaxContextTokens?: number | null | undefined;
  readonly turnItems?: ReadonlyArray<TelemetryDialogTurnItem> | undefined;
  readonly subagents?: ReadonlyArray<OrchestrationV2Subagent> | undefined;
  readonly activeProviderInstanceId?: ProviderInstanceId | null | undefined;
  readonly providers?: ReadonlyArray<ServerProvider> | undefined;
  readonly usageLimitSources?: UsageLimitSourceSnapshots | undefined;
  readonly skills?: ReadonlyArray<ServerProviderSkill> | undefined;
  readonly now: number;
  readonly resolveMessage?: MessageResolver | undefined;
}

export interface TokenBreakdownRow {
  readonly id:
    | "cached_input"
    | "cache_creation"
    | "uncached_input"
    | "output"
    | "main_thread"
    | "subagents";
  readonly tokens: number;
  readonly percent: number;
  readonly percentLabel: string;
  readonly color: string;
}

export interface UsageLimitWindowCard {
  readonly key: string;
  readonly providerLabel: string;
  readonly showProviderLabel: boolean;
  readonly windowLabel: string;
  readonly remainingPercent: number;
  readonly tone: ContextUsageTone;
  readonly fillColor: string;
  readonly resetsLabel: string | null;
}

export interface TelemetryToolStats {
  readonly count: number;
  readonly failedCount: number;
  readonly percent: number;
  readonly estimatedTokens: number;
}

export interface TelemetryToolObject extends TelemetryToolStats {
  readonly label: string;
  readonly durationMs: number | null;
  readonly exitCode: number | null;
  readonly fileCount: number;
  readonly additions: number;
  readonly deletions: number;
  readonly status: string | null;
}

export type TelemetryTabId = "overview" | "tokens" | "tools" | "subagents";
export type TelemetryHeaderStatusKind = "running" | "idle" | "awaiting_approval" | "error";
export type TelemetryActiveActionKind =
  | "tool"
  | "subagent"
  | "approval"
  | "compacting"
  | "thinking"
  | null;
export type TelemetryScopeKind =
  | "full_thread"
  | "loaded_window"
  | "fork_branch"
  | "fork_loaded_window";

export interface TelemetryJumpTarget {
  readonly turnItemId: string | null;
  readonly providerTurnId: string | null;
  readonly runId: string | null;
  readonly turnOrdinal: number | null;
  readonly unloaded: boolean;
}

export interface TelemetryHeaderModel {
  readonly status: TelemetryHeaderStatusKind;
  readonly activeActionKind: TelemetryActiveActionKind;
  readonly activeActionDetail: string | null;
  readonly activeStepElapsedMs: number | null;
  readonly scopeKind: TelemetryScopeKind;
  readonly loadedTurnCount: number;
  readonly totalTurnCount: number;
}

export interface TelemetryMetricStripModel {
  readonly cacheHitRatePercent: number | null;
  readonly recentSpeedSeries: readonly (number | null)[];
  readonly timingSegments: readonly {
    readonly id: "model" | "tool" | "approval" | "other";
    readonly percent: number;
    readonly durationMs: number;
  }[];
  readonly turnCount: number;
  readonly stepCount: number;
  readonly contextPercent: number | null;
  readonly isCompactedPending: boolean;
  readonly cacheHitRateLabel: string | null;
  readonly tokensPerSecondLabel: string | null;
  readonly averageTtftMs: number | null;
  readonly latestTtftMs: number | null;
  readonly totalDurationMs: number | null;
}

export interface TelemetryTopStepRow {
  readonly bucketId: TelemetryToolBucketId;
  readonly sharePercent: number;
  readonly itemId: string;
  readonly stepOrdinal: number;
  readonly turnOrdinal: number | null;
  readonly toolName: string;
  readonly detailLabel: string;
  readonly durationMs: number | null;
  readonly estimatedTokens: number;
  readonly failed: boolean;
  readonly exitCode: number | null;
  readonly omitted: boolean;
  readonly jumpTarget: TelemetryJumpTarget;
}

export interface TelemetryToolCallRow extends Omit<
  TelemetryTopStepRow,
  "detailLabel" | "bucketId" | "sharePercent"
> {
  readonly label: string;
  readonly loopStreak: number | null;
}

export interface TelemetryChangedFileRow {
  readonly path: string;
  readonly editCount: number;
  readonly additions: number | null;
  readonly deletions: number | null;
  readonly latestRunId: string | null;
  readonly latestTurnItemId: string | null;
}

export type TelemetrySubagentStatusBucket = "running" | "failed" | "completed" | "interrupted";

export interface TelemetrySubagentRow {
  readonly statusBucket: TelemetrySubagentStatusBucket;
  readonly timelineRange: {
    readonly startMs: number;
    readonly endMs: number;
    readonly leftPercent: number;
    readonly widthPercent: number;
  } | null;
  readonly subagent: OrchestrationV2Subagent;
  readonly displayTitle: string;
  readonly fullTitle: string;
  readonly modelLabel: string | null;
  readonly durationMs: number | null;
  readonly totalTokens: number | null;
  readonly statusGroup: "active" | "failed" | "completed";
}

export interface ToolDistributionBucket extends TelemetryToolStats {
  readonly maxRatioPercent: number;
  readonly suspectedLoopCount: number;
  readonly calls: readonly TelemetryToolCallRow[];
  readonly id: "file_read_search" | "terminal_commands" | "code_edits_writes" | "subagents_mcp";
  readonly tools: readonly (TelemetryToolStats & { readonly name: string })[];
  readonly topObjects: readonly TelemetryToolObject[];
  readonly omittedCount: number;
  readonly fileCount: number;
  readonly additions: number;
  readonly deletions: number;
}

export interface LatestCompactionSummary {
  readonly beforeTokenCount: number | null;
  readonly afterTokenCount: number | null;
  readonly savedTokens: number | null;
  readonly savedPercentLabel: string | null;
}

export interface TelemetryCompactionUsage {
  readonly inputTokens: number;
  readonly outputTokens: number;
  readonly cachedInputTokens: number;
  readonly cacheCreationTokens: number;
  readonly totalTokens: number;
}

export interface TelemetryCompactionRow extends LatestCompactionSummary {
  readonly id: string;
  readonly completedAtMs: number | null;
  readonly turnOrdinal: number | null;
  readonly trigger: CompactionTrigger | null;
  readonly summary: string | null;
}

export interface TelemetryTurnTrend {
  readonly cachedInputTokens: number | null;
  readonly cacheCreationTokens?: number | null | undefined;
  readonly uncachedInputTokens: number | null;
  readonly hasAnomaly: boolean;
  readonly anomalyCount: number;
  readonly totalTurnTokens: number;
  readonly cacheDropPoints: number | null;
  readonly jumpTarget: TelemetryJumpTarget;
  readonly turnId: string;
  readonly turnOrdinal: number;
  readonly usedTokens: number | null;
  readonly maxTokens: number | null;
  readonly inputTokens: number | null;
  readonly outputTokens: number | null;
  readonly cacheHitPercent: number | null;
  readonly durationMs: number | null;
  readonly ttftMs: number | null;
  readonly outputDurationMs: number | null;
  readonly costUsd: number | null;
  readonly compacted: boolean;
  readonly warning: boolean;
}

export type TelemetryAnomalyKind =
  | "error"
  | "retry"
  | "tool_failure"
  | "interrupted"
  | "failed"
  | "suspected_loop"
  | "cache_drop";

export interface TelemetryAnomaly {
  readonly id: string;
  readonly stepOrdinal: number | null;
  readonly jumpTarget: TelemetryJumpTarget | null;
  readonly title: string;
  readonly kind: TelemetryAnomalyKind;
  readonly turnOrdinal: number | null;
  readonly atMs: number | null;
  readonly message: string;
}

export interface TelemetrySkillRow {
  readonly skill: ServerProviderSkill;
  readonly count: number;
  readonly key: string;
  readonly enabled: boolean;
  readonly firstTriggerTarget: TelemetryJumpTarget | null;
  readonly mainCount: number;
  readonly subagentCount: number;
  readonly lastUsedAtMs: number | null;
}

export interface TelemetryDialogBaseModel {
  readonly cacheHitRateLabel: string | null;
  readonly cacheHitRatePercent: number | null;
  readonly context: {
    readonly hasWindow: boolean;
    readonly estimated: boolean;
    readonly hasUsedOnly: boolean;
    readonly isCompactedPending: boolean;
    readonly beforeTokenCount: number | null;
    readonly usedTokens: number | null;
    readonly maxTokens: number;
    readonly modelMaxTokens: number;
    readonly presetCap: number | null;
    readonly usesPresetCap: boolean;
    readonly compactBudgetTokens: number;
    readonly ratio: number;
    readonly percent: number;
    readonly precisePercentLabel: string;
    readonly tone: ContextUsageTone;
    readonly fillColor: string;
    readonly availableTokens: number;
    readonly availablePercent: number;
    readonly hasReachedCompactBudget: boolean;
    readonly hasReachedAutoCompact: boolean;
    readonly effectiveCompactAt: number | null;
    readonly autoCompactThresholdSource: AutoCompactThresholdSource | null;
    readonly autoCompactSourceLabel: string | null;
    readonly description: ReturnType<typeof describeThreadContextBudget>;
  };
  readonly tokenBreakdown: {
    readonly totalTokens: number;
    readonly rows: readonly TokenBreakdownRow[];
    readonly showSubagentSplit: boolean;
    readonly ownershipRows: readonly TokenBreakdownRow[];
  };
  readonly usageLimits: {
    readonly cards: readonly UsageLimitWindowCard[];
    readonly unavailableMessage: string | null;
  };
}

export interface ComposerTelemetryDialogModel extends Omit<
  TelemetryDialogBaseModel,
  "cacheHitRatePercent"
> {
  readonly costAndQuotaHasData: boolean;
  readonly changedFilesSummary: {
    readonly totalFiles: number;
    readonly additions: number | null;
    readonly deletions: number | null;
    readonly hasLineStats: boolean;
    readonly isPartial: boolean;
  };
  readonly header: TelemetryHeaderModel;
  readonly metricStrip: TelemetryMetricStripModel;
  readonly topSlowSteps: readonly TelemetryTopStepRow[];
  readonly topTokenSteps: readonly TelemetryTopStepRow[];
  readonly changedFiles: {
    readonly totalFiles: number;
    readonly totalAdditions: number;
    readonly totalDeletions: number;
    readonly files: readonly TelemetryChangedFileRow[];
  };
  readonly compaction: {
    readonly totalCount: number;
    readonly loadedCount: number;
    readonly unloadedEarlierCount: number;
    readonly usage: TelemetryCompactionUsage | null;
    readonly latest:
      | (LatestCompactionSummary & {
          readonly trigger: CompactionTrigger | null;
          readonly completedAtMs: number | null;
          readonly turnOrdinal: number | null;
        })
      | null;
  };
  readonly toolDistribution: readonly ToolDistributionBucket[];
  readonly skillsAndCompaction: {
    readonly enabledSkillNames: readonly string[];
    readonly triggeredSkillNames: readonly string[];
    readonly latestCompaction: LatestCompactionSummary | null;
  };
  readonly compactionHistory: readonly TelemetryCompactionRow[];
  readonly skillRows: readonly TelemetrySkillRow[];
  readonly skillsSummary: {
    readonly totalCount: number;
    readonly enabledCount: number;
    readonly disabledCount: number;
    readonly triggeredCount: number;
    readonly mainTriggeredCount: number;
    readonly subagentTriggeredCount: number;
  };
  readonly subagentRows: readonly TelemetrySubagentRow[];
  readonly subagentsSummary: {
    readonly interruptedCount: number;
    readonly descendantThreadCount: number;
    readonly hideTokenColumn: boolean;
    readonly maxRowTokens: number;
    readonly timeline: {
      readonly minStartMs: number;
      readonly maxEndMs: number;
      readonly spanMs: number;
    } | null;
    readonly totalCount: number;
    readonly loadedCount: number;
    readonly runningCount: number;
    readonly failedCount: number;
    readonly completedCount: number;
  };
  readonly turnTrends: readonly TelemetryTurnTrend[];
  readonly timing: {
    readonly outputMs: number | null;
    readonly toolMs: number | null;
    readonly otherMs: number | null;
    readonly unattributedMs: number | null;
  };
  readonly anomalies: {
    readonly hasAnySignal: boolean;
    readonly capsules: {
      readonly toolFailures: number;
      readonly suspectedLoops: number;
      readonly cacheDrops: number;
      readonly otherErrors: number;
    };
    readonly totalCount: number;
    readonly dominantKind: TelemetryAnomalyKind | null;
    readonly dominantCount: number;
    readonly latestTurnOrdinal: number | null;
    readonly counts: Readonly<Record<TelemetryAnomalyKind, number>>;
    readonly items: readonly TelemetryAnomaly[];
  };
  readonly cost: {
    readonly reported: ThreadTokenUsageSnapshot["cost"] | null;
    readonly isPartial?: boolean;
    readonly estimatedCostUsd: number | null;
    readonly cacheSavingsUsd: number | null;
  };
}

export type ComposerTelemetryViewModel = ComposerTelemetryDialogModel;

type OptionalFields<T, K extends keyof T> = Omit<T, K> & Partial<Pick<T, K>>;
type LegacyStep = OptionalFields<
  TelemetryTopStepRow,
  "bucketId" | "sharePercent" | "exitCode" | "omitted"
>;
type AnomalySummary = ComposerTelemetryDialogModel["anomalies"];

// Existing consumers can still supply snapshots without chart data.
export interface ComposerTelemetryDialogViewModel extends OptionalFields<
  Omit<
    ComposerTelemetryDialogModel,
    | "compaction"
    | "metricStrip"
    | "topSlowSteps"
    | "topTokenSteps"
    | "toolDistribution"
    | "skillRows"
    | "subagentRows"
    | "subagentsSummary"
    | "turnTrends"
    | "anomalies"
  >,
  "changedFilesSummary" | "costAndQuotaHasData" | "skillsSummary"
> {
  readonly compaction: OptionalFields<ComposerTelemetryDialogModel["compaction"], "usage">;
  readonly skillRows: readonly OptionalFields<
    TelemetrySkillRow,
    "key" | "enabled" | "firstTriggerTarget" | "mainCount" | "subagentCount" | "lastUsedAtMs"
  >[];
  readonly metricStrip: OptionalFields<
    TelemetryMetricStripModel,
    | "cacheHitRatePercent"
    | "recentSpeedSeries"
    | "timingSegments"
    | "averageTtftMs"
    | "latestTtftMs"
  >;
  readonly topSlowSteps: readonly LegacyStep[];
  readonly topTokenSteps: readonly LegacyStep[];
  readonly toolDistribution: readonly OptionalFields<ToolDistributionBucket, "maxRatioPercent">[];
  readonly subagentRows: readonly OptionalFields<
    TelemetrySubagentRow,
    "statusBucket" | "timelineRange"
  >[];
  readonly subagentsSummary: OptionalFields<
    ComposerTelemetryDialogModel["subagentsSummary"],
    "interruptedCount" | "descendantThreadCount" | "timeline" | "hideTokenColumn" | "maxRowTokens"
  >;
  readonly turnTrends: readonly OptionalFields<
    TelemetryTurnTrend,
    | "cachedInputTokens"
    | "cacheCreationTokens"
    | "uncachedInputTokens"
    | "hasAnomaly"
    | "anomalyCount"
    | "ttftMs"
    | "outputDurationMs"
    | "costUsd"
  >[];
  readonly anomalies: OptionalFields<
    Omit<AnomalySummary, "counts">,
    "capsules" | "hasAnySignal"
  > & {
    readonly counts: OptionalFields<AnomalySummary["counts"], "suspected_loop" | "cache_drop">;
  };
}
