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
  ServerProviderUsageWindow,
  ThreadTokenUsageSnapshot,
  UsageLimitSourceSnapshots,
} from "@coop-code/contracts";
import {
  collectToolFilePaths,
  detectSkillToolInvocation,
  isFileReadTool,
  normalizeSkillFilePath,
  parseSkillFilePath,
  singleToolFilePath,
} from "@coop-code/shared/toolActivity";
import { collectProviderUsageLimits, remainingPercent } from "@coop-code/shared/usageLimits";
import { formatResetsIn } from "@coop-code/shared/usageLimitsCopy";
import * as DateTime from "effect/DateTime";

import {
  CONTEXT_USAGE_COLOR_CRITICAL,
  CONTEXT_USAGE_COLOR_NORMAL,
  CONTEXT_USAGE_COLOR_WARNING,
  computeContextUsagePill,
  type ContextUsageTone,
} from "./ContextUsageMiniPill";
import {
  formatCompactTokenCount,
  telemetryOutputRate,
  telemetryScope,
  type ComposerTelemetryInput,
  type ComposerTelemetryModel,
} from "./composerTelemetry.logic";
import {
  describeThreadContextBudget,
  resolveThreadContextBudget,
} from "./threadDetailsContext.logic";

export type TelemetryDialogTurnItem = ThreadStructure["turnItems"][number];
type MessageResolver = Parameters<typeof formatResetsIn>[2];

const MAX_USAGE_LIMIT_CARDS = 6;
const MAX_ESTIMATE_CHARS = 400_000;

const READ_SEARCH_TOOL_RE =
  /(?:read|search|grep|glob|find|list|view|inspect|outline|dir|ls|cat|fetch|web|browse)/i;
const TERMINAL_TOOL_RE = /(?:^|_|-)(?:bash|shell|terminal|command|cmd|exec|run)(?:$|_|-)/i;
const EDIT_WRITE_TOOL_RE =
  /(?:edit|write|patch|replace|create_file|delete_file|apply_diff|multi_replace)/i;
const SUBAGENT_MCP_TOOL_RE = /(?:subagent|delegate|swarm|workflow|mcp)/i;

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
  readonly id: "cached_input" | "uncached_input" | "output" | "main_thread" | "subagents";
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
    readonly id: "model" | "tool" | "approval";
    readonly percent: number;
    readonly durationMs: number;
  }[];
  readonly turnCount: number;
  readonly stepCount: number;
  readonly contextPercent: number | null;
  readonly isCompactedPending: boolean;
  readonly cacheHitRateLabel: string | null;
  readonly tokensPerSecondLabel: string | null;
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
  readonly jumpTarget: TelemetryJumpTarget;
}

export interface TelemetryToolCallRow extends Omit<
  TelemetryTopStepRow,
  "detailLabel" | "bucketId" | "sharePercent"
> {
  readonly label: string;
  readonly exitCode: number | null;
  readonly omitted: boolean;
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

export interface TelemetryCompactionRow extends LatestCompactionSummary {
  readonly id: string;
  readonly completedAtMs: number | null;
  readonly turnOrdinal: number | null;
  readonly trigger: CompactionTrigger | null;
  readonly summary: string | null;
}

export interface TelemetryTurnTrend {
  readonly cachedInputTokens: number | null;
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
}

export type ComposerTelemetryViewModel = ComposerTelemetryDialogModel;

export interface ComposerTelemetryDialogModel extends Omit<
  ReturnType<typeof deriveDialogBase>,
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
    readonly estimatedCostUsd: number | null;
    readonly cacheSavingsUsd: number | null;
  };
}

function toPercent(part: number, total: number): number {
  if (total <= 0 || part <= 0) return 0;
  return Math.min(100, Math.max(0, (part / total) * 100));
}

function toneForRemainingPercent(remaining: number): {
  readonly tone: ContextUsageTone;
  readonly fillColor: string;
} {
  if (remaining >= 35) {
    return { tone: "normal", fillColor: CONTEXT_USAGE_COLOR_NORMAL };
  }
  if (remaining >= 15) {
    return { tone: "warning", fillColor: CONTEXT_USAGE_COLOR_WARNING };
  }
  return { tone: "critical", fillColor: CONTEXT_USAGE_COLOR_CRITICAL };
}

function estimateValueChars(value: unknown, depth = 0): number {
  if (value == null || depth > 3) return 0;
  if (typeof value === "string") return Math.min(value.length, MAX_ESTIMATE_CHARS);
  if (typeof value === "number" || typeof value === "boolean") return String(value).length;
  if (Array.isArray(value)) {
    let total = 0;
    for (const entry of value) {
      total += estimateValueChars(entry, depth + 1);
      if (total >= MAX_ESTIMATE_CHARS) return MAX_ESTIMATE_CHARS;
    }
    return total;
  }
  if (typeof value === "object") {
    let total = 0;
    for (const entry of Object.values(value)) {
      total += estimateValueChars(entry, depth + 1);
      if (total >= MAX_ESTIMATE_CHARS) return MAX_ESTIMATE_CHARS;
    }
    return total;
  }
  return 0;
}

function buildUsageLimitCards(input: {
  readonly activeProviderInstanceId?: ProviderInstanceId | null | undefined;
  readonly providers: readonly ServerProvider[];
  readonly sources: UsageLimitSourceSnapshots;
  readonly now: number;
  readonly resolveMessage?: MessageResolver | undefined;
}): {
  readonly cards: readonly UsageLimitWindowCard[];
  readonly unavailableMessage: string | null;
} {
  const rawEntries: Array<{
    readonly key: string;
    readonly providerId: string;
    readonly providerLabel: string;
    readonly window: ServerProviderUsageWindow;
  }> = [];
  const seenProviderIds = new Set<string>();
  const seenKeys = new Set<string>();

  const pushWindows = (
    providerId: string,
    providerLabel: string,
    windows: readonly ServerProviderUsageWindow[],
  ) => {
    for (const window of windows) {
      const key = `${providerId}:${window.id}`;
      if (seenKeys.has(key)) continue;
      seenKeys.add(key);
      rawEntries.push({ key, providerId, providerLabel, window });
    }
  };

  const activeId = input.activeProviderInstanceId ?? null;
  if (activeId !== null && input.providers.length > 0) {
    const report = collectProviderUsageLimits(activeId, input.providers, input.sources, input.now);
    if (report) {
      const sortedAccounts = [...report.accounts].sort(
        (left, right) =>
          Number(right.instanceId === activeId) - Number(left.instanceId === activeId),
      );
      for (const account of sortedAccounts) {
        const providerId = account.instanceId ?? account.id;
        seenProviderIds.add(providerId);
        if (account.limits.windows.length === 0) continue;
        const providerLabel = account.displayName?.trim() || account.label;
        pushWindows(providerId, providerLabel, account.limits.windows);
      }
    }
  }

  for (const provider of input.providers) {
    if (!provider.enabled || !provider.installed) continue;
    if (seenProviderIds.has(provider.instanceId)) continue;
    const windows = provider.usageLimits?.windows ?? [];
    if (windows.length === 0) continue;
    seenProviderIds.add(provider.instanceId);
    const providerLabel = provider.displayName?.trim() || String(provider.driver);
    pushWindows(provider.instanceId, providerLabel, windows);
  }

  const distinctProviders = new Set(rawEntries.map((entry) => entry.providerId));
  const showProviderLabel = distinctProviders.size > 1;
  const cards = rawEntries.slice(0, MAX_USAGE_LIMIT_CARDS).map((entry): UsageLimitWindowCard => {
    const remaining = remainingPercent(entry.window);
    const { tone, fillColor } = toneForRemainingPercent(remaining);
    return {
      key: entry.key,
      providerLabel: entry.providerLabel,
      showProviderLabel,
      windowLabel: entry.window.label,
      remainingPercent: remaining,
      tone,
      fillColor,
      resetsLabel: formatResetsIn(entry.window, input.now, input.resolveMessage),
    };
  });

  const selectedProvider =
    activeId !== null
      ? input.providers.find((provider) => provider.instanceId === activeId)
      : undefined;
  const unavailableMessage =
    cards.length === 0 ? (selectedProvider?.usageLimits?.unavailable?.message ?? null) : null;

  return { cards, unavailableMessage };
}

function classifyDynamicTool(
  item: Extract<TelemetryDialogTurnItem, { readonly type: "dynamic_tool" }>,
): ToolDistributionBucket["id"] {
  if (item.toolSource?.kind === "integration") return "subagents_mcp";
  const name = item.toolName ?? "";
  if (SUBAGENT_MCP_TOOL_RE.test(name)) return "subagents_mcp";
  if (EDIT_WRITE_TOOL_RE.test(name)) return "code_edits_writes";
  if (TERMINAL_TOOL_RE.test(name)) return "terminal_commands";
  if (READ_SEARCH_TOOL_RE.test(name)) return "file_read_search";
  return "subagents_mcp";
}

type DialogTurn = NonNullable<ComposerTelemetryInput["providerTurns"]>[number];
type ToolItem = Extract<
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
type ChildItem = Extract<ToolItem, { type: "subagent" }>;
export type TelemetryToolBucketId = ToolDistributionBucket["id"];
type BucketId = TelemetryToolBucketId;
type Interval = readonly [number, number];

function epoch(value: DialogTurn["startedAt"]) {
  if (value == null) return null;
  const ms = typeof value === "string" ? Date.parse(value) : DateTime.toEpochMillis(value);
  return Number.isFinite(ms) ? ms : null;
}

function interval(
  row: Pick<DialogTurn, "startedAt" | "completedAt"> & { status: string },
  now: number,
): Interval | null {
  const start = epoch(row.startedAt);
  const end = epoch(row.completedAt) ?? (isActive(row.status) ? now : null);
  return start !== null && end !== null && end >= start ? [start, end] : null;
}

function duration(span: Interval | null) {
  return span === null ? null : span[1] - span[0];
}

function unionMs(spans: Interval[]) {
  let end = -Infinity;
  let total = 0;
  for (const [start, stop] of spans.sort((a, b) => a[0] - b[0])) {
    total += Math.max(0, stop - Math.max(start, end));
    end = Math.max(stop, end);
  }
  return total;
}

function timing(
  output: number,
  incomplete: boolean,
  turns: Interval[],
  tools: Interval[],
  other: Interval[],
) {
  const limit = turns.length ? unionMs(turns) : Infinity;
  const outputMs = output > 0 ? Math.min(limit, output) : null;
  const available = limit - (outputMs ?? 0);
  const waitMs = (spans: Interval[]) => {
    const total = unionMs(spans);
    if (!incomplete || !turns.length || !total) return total;
    // Intersect waits with the loaded turns, excluding gaps between pages.
    return Math.max(0, total + limit - unionMs([...turns, ...spans]));
  };
  const toolTime = waitMs(tools);
  const toolMs = tools.length ? Math.min(available, toolTime) : null;
  const otherMs = other.length
    ? Math.max(0, Math.min(available, waitMs([...tools, ...other])) - toolTime)
    : null;
  return { outputMs, toolMs, otherMs };
}

function field(value: unknown, ...keys: string[]) {
  if (typeof value === "string") return value.trim();
  if (value && typeof value === "object") {
    for (const key of keys) {
      const part: unknown = Reflect.get(value, key);
      if (typeof part === "string" && part.trim()) return part.trim();
    }
    const aliases = keys.map((key) => key.toLowerCase());
    for (const key of Object.keys(value)) {
      if (!aliases.includes(key.toLowerCase())) continue;
      const part: unknown = Reflect.get(value, key);
      if (typeof part === "string" && part.trim()) return part.trim();
    }
  }
  return "";
}

function normalizePath(path: string) {
  return path
    .replaceAll("\\", "/")
    .replace(/^\/([a-z]:\/)/i, "$1")
    .toLowerCase();
}

type MutableSkillRow = { -readonly [K in keyof TelemetrySkillRow]: TelemetrySkillRow[K] };

const skillScopes = ["project", "user", "plugin", "builtin", "system"];

function skillScope(row: MutableSkillRow) {
  const scope = row.skill.scope?.toLowerCase() ?? "";
  return scope === "repo" ? "project" : scope;
}

function skillMirrorRoot(key: string, pluginName: string | undefined) {
  if (pluginName === "coop-user-agents-skills") return { scope: "user", root: ".agents" };
  if (pluginName) return { scope: "plugin", root: "plugins/" + pluginName };
  const root = key.split("/").slice(0, -3).join("/");
  if (/(?:^|\/)builtin$/.test(root)) return { scope: "builtin", root: "builtin" };
  if (/(?:^|\/)antigravity-cli$/.test(root)) return { scope: "user", root: "antigravity-cli" };
  if (/(?:^|\/)providers\/antigravity\/[^/]+\/config$/.test(root)) {
    return { scope: "user", root: "config" };
  }
  return undefined;
}

function skillIndex(rows: MutableSkillRow[]) {
  const names = new Map<string, MutableSkillRow[]>();
  const paths = new Map<string, MutableSkillRow>();
  const directories = new Map<string, MutableSkillRow[]>();
  const rank = (row: MutableSkillRow) => {
    const scope = skillScopes.indexOf(skillScope(row));
    return scope < 0 ? skillScopes.length : scope;
  };
  for (const row of rows) {
    const name = row.skill.name.toLowerCase();
    const matches = names.get(name) ?? [];
    matches.push(row);
    names.set(name, matches);
    const parsed = parseSkillFilePath(row.key, { allowDisabledSuffix: true });
    if (!parsed) continue;
    paths.set(parsed.normalizedPath, row);
    const siblings = directories.get(parsed.skillDirName) ?? [];
    siblings.push(row);
    directories.set(parsed.skillDirName, siblings);
  }
  for (const matches of names.values()) {
    matches.sort(
      (a, b) =>
        Number(b.enabled) - Number(a.enabled) || rank(a) - rank(b) || a.key.localeCompare(b.key),
    );
  }
  function byPath(path: string) {
    const parsed = parseSkillFilePath(path, { allowDisabledSuffix: true });
    if (!parsed) return;
    const key = parsed.normalizedPath;
    const historical = parsed.isDisabledFile
      ? key.slice(0, -".coop-disabled".length)
      : key + ".coop-disabled";
    const exact = paths.get(key) ?? paths.get(historical);
    if (exact || !parsed.isKnownSkillsLayout) return exact;
    const candidates = directories.get(parsed.skillDirName);
    if (!candidates) return;
    const mirror = skillMirrorRoot(key, parsed.pluginName);
    if (candidates.length === 1 && (!mirror || !candidates[0]!.skill.scope)) return candidates[0];
    const scope =
      mirror?.scope ??
      (key.startsWith("~/") ? "user" : !/^(?:\/|[a-z]:\/)/.test(key) ? "project" : null);
    const scoped = candidates.filter((row) => skillScope(row) === scope);
    if (scoped.length === 1) return scoped[0];
    const suffix = mirror
      ? "/" + mirror.root + "/skills/" + parsed.skillDirName + "/skill.md"
      : "/" + key.replace(/^~?\//, "").replace(/\.coop-disabled$/, "");
    const matching = (scoped.length ? scoped : candidates).filter((row) =>
      row.key.replace(/\.coop-disabled$/, "").endsWith(suffix),
    );
    return matching.length === 1 ? matching[0] : undefined;
  }
  return { names, byPath };
}

function buildSkillRows(
  items: readonly TelemetryDialogTurnItem[],
  skills: readonly ServerProviderSkill[],
  itemTarget: (item: TelemetryDialogTurnItem) => TelemetryJumpTarget,
  children: ReadonlyMap<ChildItem["subagentId"], OrchestrationV2Subagent>,
  childItems: ReadonlyMap<ChildItem["subagentId"], ChildItem>,
  isSubagentThread = false,
) {
  const rows: MutableSkillRow[] = skills.map((skill) => ({
    skill,
    key: normalizeSkillFilePath(skill.path) || `${skill.scope}::${skill.name.toLowerCase()}`,
    enabled: skill.enabled,
    count: 0,
    mainCount: 0,
    subagentCount: 0,
    firstTriggerTarget: null,
  }));
  if (!rows.length) return rows;
  const { names, byPath } = skillIndex(rows);
  const childThreads = new Set<string>();
  for (const child of children.values()) {
    const thread = child.remoteChild?.threadId ?? child.childThreadId;
    if (thread) childThreads.add(thread);
  }
  const childItemIds = new Set<string>();
  for (const child of childItems.values()) {
    childItemIds.add(child.id);
    const thread = child.remoteChild?.threadId ?? child.childThreadId;
    if (thread) childThreads.add(thread);
  }
  for (const item of items) {
    const fromChild =
      isSubagentThread ||
      childThreads.has(item.threadId) ||
      (item.nodeId != null && (children.has(item.nodeId) || childItems.has(item.nodeId))) ||
      (item.parentItemId != null && childItemIds.has(item.parentItemId));
    if (!isSubagentThread && fromChild) childItemIds.add(item.id);
    if (
      item.type !== "user_message" &&
      item.type !== "command_execution" &&
      item.type !== "dynamic_tool"
    )
      continue;
    const hits = new Set<MutableSkillRow>();
    const matchName = (text: string) => {
      const matches = names.get(text.toLowerCase());
      if (matches && !matches.some((row) => hits.has(row))) hits.add(matches[0]!);
    };
    const matchPath = (text: string) => {
      const row = byPath(text);
      if (row) hits.add(row);
    };
    const matchCommand = (text: string) => {
      if (
        !/skill\.md/i.test(text) ||
        !/(?:^|[\s;|&("'=\\/])(?:cat|bat|head|tail|less|more|sed|awk|type|gc|get-content|read_file|readfile(?:sync)?|read_text|open|nl|rg|grep|python[\d.]*|node)(?:\.exe)?(?=[\s<("'])/i.test(
          text,
        )
      )
        return;
      for (const match of text.matchAll(
        /"([^"\r\n]*skill\.md(?:\.coop-disabled)?)"|'([^'\r\n]*skill\.md(?:\.coop-disabled)?)'|[^\s"'|;&()=<>]+/gi,
      )) {
        if (/skill\.md/i.test(match[0])) matchPath(match[1] ?? match[2] ?? match[0]);
      }
    };
    if (item.type === "user_message") {
      for (const match of item.text.matchAll(
        /\[The user invoked this skill\. Follow the instructions at:\s*([^\]\r\n]+)\]/gi,
      )) {
        matchPath(match[1]!);
      }
      for (const token of item.text.matchAll(/(?:^|[^\w./\\-])[$/]([\w.:-]+)(?![\w./\\-])/g)) {
        matchName(token[1]!.replace(/[.:]+$/, ""));
      }
    } else if (item.type === "command_execution") {
      matchCommand(item.input);
    } else if (item.type === "dynamic_tool") {
      const name = item.toolName ?? item.title ?? "";
      const skillTool = /(?:^|[._-])skill(?:$|[._-])/i.test(name);
      if (skillTool || isFileReadTool(name)) {
        const paths = collectToolFilePaths(item.input);
        if (!paths.length) {
          const path = field(
            item.input,
            "path",
            "absolutePath",
            "targetFile",
            "file_path",
            "filePath",
            "skillPath",
            "skill_path",
            "file",
          );
          if (path) paths.push(path);
        }
        const path = singleToolFilePath(paths);
        if (paths.length && !path) continue;
        if (path) matchPath(path);
        if (skillTool && !hits.size) {
          const invocation = detectSkillToolInvocation({ toolName: name, input: item.input });
          const arg =
            invocation?.name ?? field(item.input, "skill", "skillName", "skill_name", "name");
          matchPath(arg);
          if (!hits.size) matchName(arg);
        }
      }
      if (TERMINAL_TOOL_RE.test(name)) matchCommand(field(item.input, "command", "cmd", "input"));
    }
    for (const row of hits) {
      row.firstTriggerTarget ??= itemTarget(item);
      row.count++;
      if (fromChild) row.subagentCount++;
      else row.mainCount++;
    }
  }
  return rows;
}

function compactSummary(item: {
  beforeTokenCount?: number | null | undefined;
  afterTokenCount?: number | null | undefined;
}): LatestCompactionSummary {
  const before = item.beforeTokenCount ?? null;
  const after = item.afterTokenCount ?? null;
  const savedTokens = before !== null && after !== null ? Math.max(0, before - after) : null;
  return {
    beforeTokenCount: before,
    afterTokenCount: after,
    savedTokens,
    savedPercentLabel:
      before && savedTokens !== null
        ? String(Math.round((savedTokens / before) * 100)) + "%"
        : null,
  };
}

function buildTrends(
  turns: readonly DialogTurn[],
  compacted: Set<string>,
  now: number,
  targetForTurn: (turn: DialogTurn) => TelemetryJumpTarget,
) {
  const trends: Omit<TelemetryTurnTrend, "hasAnomaly" | "anomalyCount">[] = [];
  let previous: number | null = null;
  for (const turn of turns) {
    const usage = turn.turnTokenUsage;
    const snapshot = turn.tokenUsage;
    const inputUsage = usage?.inputTokens !== undefined ? usage : snapshot;
    const inputTokens = inputUsage?.inputTokens ?? null;
    const outputTokens = usage?.outputTokens ?? snapshot?.outputTokens ?? null;
    const usedTokens = snapshot?.usedTokens ?? inputTokens;
    if (usedTokens === null && outputTokens === null) continue;
    const cached = inputUsage?.cachedInputTokens;
    const cachedInputTokens =
      inputTokens == null || cached == null ? null : Math.min(inputTokens, cached);
    const cacheHitPercent =
      inputTokens && cached !== undefined ? toPercent(cached, inputTokens) : null;
    const cacheDropPoints =
      previous !== null && cacheHitPercent !== null
        ? Math.max(0, Number((previous - cacheHitPercent).toFixed(10)))
        : null;
    const valid = inputTokens !== null && inputTokens >= 4000 && cacheHitPercent !== null;
    if (valid) previous = cacheHitPercent;
    trends.push({
      cachedInputTokens,
      uncachedInputTokens:
        inputTokens === null || cachedInputTokens === null ? null : inputTokens - cachedInputTokens,
      totalTurnTokens: (inputTokens ?? 0) + (outputTokens ?? 0),
      cacheDropPoints,
      jumpTarget: targetForTurn(turn),
      turnId: turn.id,
      turnOrdinal: turn.ordinal,
      usedTokens,
      maxTokens: snapshot?.maxTokens ?? null,
      inputTokens,
      outputTokens,
      cacheHitPercent,
      durationMs: duration(interval(turn, now)),
      compacted: compacted.has(turn.id),
      warning: valid && cacheDropPoints !== null && cacheDropPoints > 20,
    });
  }
  return trends;
}

function stats() {
  return { count: 0, failedCount: 0, chars: 0 };
}

function bucket(id: BucketId) {
  return {
    id,
    suspectedLoopCount: 0,
    calls: [] as TelemetryToolCallRow[],
    ...stats(),
    tools: new Map<string, ReturnType<typeof stats>>(),
    objects: new Map<string, ReturnType<typeof objectStats>>(),
    files: new Set<string>(),
    additions: 0,
    deletions: 0,
    omittedCount: 0,
  };
}

function objectStats(label: string) {
  return {
    label,
    ...stats(),
    durationMs: null as number | null,
    exitCode: null as number | null,
    status: null as string | null,
    additions: 0,
    deletions: 0,
    fileCount: 0,
    outputChars: 0,
  };
}

function finishStats(
  { count, failedCount, chars }: ReturnType<typeof stats>,
  total: number,
): TelemetryToolStats {
  return {
    count,
    failedCount,
    percent: toPercent(count, total),
    estimatedTokens: chars ? Math.max(1, Math.round(chars / 4)) : 0,
  };
}

function finishBucket(
  entry: ReturnType<typeof bucket>,
  total: number,
  max: number,
): ToolDistributionBucket {
  const tools = Array.from(entry.tools, ([name, tool]) => ({
    name,
    ...finishStats(tool, entry.count),
  })).sort((a, b) => b.count - a.count);
  const ranked = [...entry.objects.values()].sort((a, b) => {
    if (entry.id === "terminal_commands") {
      return (
        b.failedCount - a.failedCount ||
        (b.durationMs ?? 0) - (a.durationMs ?? 0) ||
        b.outputChars - a.outputChars
      );
    }
    return (
      b.count - a.count ||
      b.additions + b.deletions - a.additions - a.deletions ||
      b.chars - a.chars
    );
  });
  if (entry.id === "terminal_commands" && ranked.length > 5) {
    const slowest = ranked.reduce((a, b) => ((a.durationMs ?? 0) >= (b.durationMs ?? 0) ? a : b));
    const largest = ranked.reduce((a, b) => (a.outputChars >= b.outputChars ? a : b));
    const highlights = new Set([ranked[0]!, slowest, largest]);
    for (const command of ranked) {
      if (highlights.size === 5) break;
      highlights.add(command);
    }
    ranked.splice(0, ranked.length, ...highlights);
  }
  const topObjects = ranked.slice(0, 5).map((obj) => ({
    ...finishStats(obj, entry.count),
    label: obj.label,
    durationMs: obj.durationMs,
    exitCode: obj.exitCode,
    status: obj.status,
    additions: obj.additions,
    deletions: obj.deletions,
    fileCount: obj.fileCount,
  }));
  return {
    id: entry.id,
    maxRatioPercent: toPercent(entry.count, max),
    ...finishStats(entry, total),
    suspectedLoopCount: entry.suspectedLoopCount,
    calls: entry.calls,
    tools,
    topObjects,
    omittedCount: entry.omittedCount,
    fileCount: entry.files.size,
    additions: entry.additions,
    deletions: entry.deletions,
  };
}

function dynamicPath(item: Extract<ToolItem, { type: "dynamic_tool" }>) {
  if (item.viewedImagePath) return item.viewedImagePath;
  if (typeof item.input === "string" && /[\r\n]/.test(item.input)) return "";
  return field(item.input, "file_path", "filePath", "file", "filename", "path");
}

function describeTool(item: Exclude<ToolItem, ChildItem>) {
  let id: BucketId;
  let name: string = item.type;
  let labels: readonly string[];
  let payload: unknown;
  let output: unknown;
  let exitCode: number | null = null;
  switch (item.type) {
    case "command_execution":
      id = "terminal_commands";
      labels = [item.input];
      payload = item.input;
      output = item.output;
      exitCode = item.exitCode ?? null;
      break;
    case "file_change":
      id = "code_edits_writes";
      labels = item.changes?.length
        ? [...new Set(item.changes.map((change) => change.path))]
        : [item.fileName];
      payload = item.diffStr ?? item.newStr;
      break;
    case "file_search":
      id = "file_read_search";
      labels = [item.pattern ?? ""];
      payload = item.pattern;
      output = item.results;
      break;
    case "web_search":
      id = "file_read_search";
      labels = item.patterns ?? [];
      payload = item.patterns;
      output = item.results;
      break;
    case "dynamic_tool": {
      id = classifyDynamicTool(item);
      name = item.toolName ?? item.title ?? item.type;
      payload = item.input;
      output = item.output;
      if (id === "subagents_mcp") {
        name =
          item.toolSource?.name ??
          /^mcp__(.+?)__/i.exec(name)?.[1] ??
          /^mcp_([^_]+)_/i.exec(name)?.[1] ??
          name;
        labels = [name];
      } else if (id === "terminal_commands") {
        labels = [field(payload, "command", "cmd", "input")];
        const code: unknown =
          output && typeof output === "object"
            ? (Reflect.get(output, "exitCode") ?? Reflect.get(output, "exit_code"))
            : null;
        if (typeof code === "number" && Number.isInteger(code)) exitCode = code;
      } else if (id === "code_edits_writes") {
        labels = [dynamicPath(item)];
      } else {
        labels = [
          item.viewedImagePath ?? (field(payload, "pattern", "query", "url") || dynamicPath(item)),
        ];
      }
      break;
    }
  }
  const failed =
    item.status === "failed" ||
    (exitCode !== null && exitCode !== 0) ||
    (item.type === "command_execution" && item.outputIndicatesFailure === true);
  return {
    id,
    name,
    labels,
    payload,
    output,
    exitCode,
    failed,
    omitted: "outputOmitted" in item && item.outputOmitted === true,
    additions: item.type === "file_change" ? (item.additions ?? 0) : 0,
    deletions: item.type === "file_change" ? (item.deletions ?? 0) : 0,
  };
}

function addTool(
  entry: ReturnType<typeof bucket>,
  call: ReturnType<typeof describeTool>,
  span: Interval | null,
  status: string,
  key?: string,
) {
  const outputChars = estimateValueChars(call.output);
  const chars = estimateValueChars(call.payload) + outputChars;
  const record = (row: ReturnType<typeof stats>) => {
    row.count++;
    if (call.failed) row.failedCount++;
    row.chars += chars;
  };
  record(entry);
  const tool = entry.tools.get(call.name) ?? stats();
  record(tool);
  entry.tools.set(call.name, tool);
  if (call.omitted) entry.omittedCount++;
  if (!call.failed) {
    entry.additions += call.additions;
    entry.deletions += call.deletions;
  }
  for (const label of new Set(call.labels)) {
    if (!label) continue;
    const objectKey = key ?? label;
    const obj = entry.objects.get(objectKey) ?? objectStats(label);
    record(obj);
    obj.outputChars += outputChars;
    if (span) obj.durationMs = (obj.durationMs ?? 0) + span[1] - span[0];
    obj.exitCode = call.exitCode;
    obj.status = call.failed ? "failed" : status;
    if (entry.id === "file_read_search" && /read|view|cat|open/i.test(call.name)) obj.fileCount = 1;
    if (entry.id === "code_edits_writes" && !call.failed) {
      entry.files.add(fileKey(label));
      obj.fileCount = 1;
      if (call.labels.length === 1) {
        obj.additions += call.additions;
        obj.deletions += call.deletions;
      }
    }
    entry.objects.set(objectKey, obj);
  }
  return chars ? Math.max(1, Math.round(chars / 4)) : 0;
}

function fileKey(path: string) {
  const relative = path.replaceAll("\\", "/").replace(/^(?:\.\/)+/, "");
  return /^\/?[a-z]:\//i.test(relative) ? normalizePath(relative) : relative;
}

type FileCheckpoint = NonNullable<ComposerTelemetryDialogLogicInput["checkpoints"]>[number];
type FileEdit = { item: ToolItem; labels: readonly string[] };

function collectCheckpoints(
  input: ComposerTelemetryDialogLogicInput,
  items: TelemetryDialogTurnItem[],
  turns: DialogTurn[],
  incomplete: boolean,
) {
  const retained = telemetryScope(input.runs);
  const loaded = new Set(turns.map((turn) => turn.runId));
  for (const item of items) if (item.providerTurnId) loaded.add(item.runId);
  const preferred = new Map<string, string>();
  const checkpointRuns = new Map<string, string>();
  for (const run of input.runs ?? []) {
    if (run.checkpointId && run.status !== "rolled_back") {
      preferred.set(run.id, run.checkpointId);
      checkpointRuns.set(run.checkpointId, run.id);
    }
  }
  const byId = new Map(input.checkpoints?.map((cp) => [cp.id, cp]));
  for (const item of items) {
    if (item.type !== "checkpoint" || item.status !== "completed" || byId.has(item.checkpointId))
      continue;
    byId.set(item.checkpointId, {
      id: item.checkpointId,
      runId: item.runId,
      status: "ready",
      files: item.files,
      ...(item.filesTotal ? { filesTotal: item.filesTotal } : {}),
    });
  }
  const byRun = new Map<string, FileCheckpoint>();
  for (const cp of byId.values()) {
    const runId = cp.runId ?? checkpointRuns.get(cp.id);
    if (!runId || cp.status !== "ready" || !retained(cp) || (incomplete && !loaded.has(runId)))
      continue;
    const wanted = preferred.get(runId);
    if (wanted && wanted !== cp.id) continue;
    if (cp.files.length || cp.filesTotal?.count) byRun.set(runId, cp);
  }
  return byRun;
}

function addLines(current: number | null | undefined, next: number | undefined) {
  return next === undefined ? (current ?? null) : (current ?? 0) + next;
}

function isAbsoluteFileKey(key: string): boolean {
  return /^(?:[a-z]:\/|\/)/i.test(key);
}

function matchesAbsoluteSuffix(absKey: string, relKey: string): boolean {
  return !isAbsoluteFileKey(relKey) && absKey.toLowerCase().endsWith(`/${relKey.toLowerCase()}`);
}

function resolveCanonicalFileKey(
  key: string,
  stats: ReadonlyMap<string, FileCheckpoint["files"][number]>,
  files: ReadonlyMap<string, TelemetryChangedFileRow>,
): string {
  if (!isAbsoluteFileKey(key)) return key;
  for (const candidate of stats.keys()) {
    if (matchesAbsoluteSuffix(key, candidate)) return candidate;
  }
  for (const candidate of files.keys()) {
    if (matchesAbsoluteSuffix(key, candidate)) return candidate;
  }
  return key;
}

function changedFileStats(
  edits: FileEdit[],
  checkpoints: Map<string, FileCheckpoint>,
  runs: ComposerTelemetryInput["runs"],
) {
  const files = new Map<string, TelemetryChangedFileRow>();
  const byRun = new Map<string | null, FileEdit[]>();
  for (const edit of edits) {
    const key = edit.item.runId;
    const group = byRun.get(key);
    if (group) group.push(edit);
    else byRun.set(key, [edit]);
  }
  let additions: number | null = null;
  let deletions: number | null = null;
  let partial = false;
  const runIds = new Set([
    ...(runs ?? []).map((run) => run.id),
    ...byRun.keys(),
    ...checkpoints.keys(),
  ]);
  for (const runId of runIds) {
    const checkpoint = runId ? checkpoints.get(runId) : undefined;
    const stats = new Map(checkpoint?.files.map((file) => [fileKey(file.path), file]));
    if (checkpoint?.filesTotal) {
      additions = addLines(additions, checkpoint.filesTotal.additions);
      deletions = addLines(deletions, checkpoint.filesTotal.deletions);
      if (checkpoint.filesTotal.count > stats.size) partial = true;
    } else {
      for (const file of stats.values()) {
        additions = addLines(additions, file.additions);
        deletions = addLines(deletions, file.deletions);
      }
    }
    const covered = new Set<string>();
    for (const { item, labels } of byRun.get(runId) ?? []) {
      const paths = new Map(labels.filter(Boolean).map((path) => [fileKey(path), path]));
      const fallback = !checkpoint && item.type === "file_change" ? item : undefined;
      if (fallback && paths.size) {
        additions = addLines(additions, fallback.additions);
        deletions = addLines(deletions, fallback.deletions);
      }
      for (const [rawKey, rawPath] of paths) {
        const key = resolveCanonicalFileKey(rawKey, stats, files);
        const cpFile = checkpoint ? stats.get(key) : undefined;
        const lines = cpFile ?? (paths.size === 1 ? fallback : undefined);
        const path = cpFile?.path ?? (key !== rawKey ? (files.get(key)?.path ?? rawPath) : rawPath);
        const prev = files.get(key);
        if (lines?.additions === undefined || lines.deletions === undefined) partial = true;
        const apply = !checkpoint || !covered.has(key);
        covered.add(key);
        files.delete(key);
        files.set(key, {
          path,
          editCount: (prev?.editCount ?? 0) + 1,
          additions: addLines(prev?.additions, apply ? lines?.additions : undefined),
          deletions: addLines(prev?.deletions, apply ? lines?.deletions : undefined),
          latestRunId: runId,
          latestTurnItemId: item.id,
        });
      }
    }
    for (const [key, file] of stats) {
      if (covered.has(key)) continue;
      let prev = files.get(key);
      if (!prev && !isAbsoluteFileKey(key)) {
        for (const [existingKey, existingRow] of files) {
          if (isAbsoluteFileKey(existingKey) && matchesAbsoluteSuffix(existingKey, key)) {
            prev = existingRow;
            files.delete(existingKey);
            break;
          }
        }
      }
      files.delete(key);
      files.set(key, {
        path: file.path,
        editCount: (prev?.editCount ?? 0) + 1,
        additions: addLines(prev?.additions, file.additions),
        deletions: addLines(prev?.deletions, file.deletions),
        latestRunId: runId,
        latestTurnItemId: prev?.latestTurnItemId ?? null,
      });
    }
  }
  const hasLineStats = additions !== null || deletions !== null;
  return {
    changedFilesSummary: {
      totalFiles: files.size,
      additions,
      deletions,
      hasLineStats,
      isPartial: hasLineStats && partial,
    },
    changedFiles: {
      totalFiles: files.size,
      totalAdditions: additions ?? 0,
      totalDeletions: deletions ?? 0,
      files: Array.from(files.values()).reverse(),
    },
  };
}

function stableArgs(value: unknown): string {
  return JSON.stringify(value, (_, part: unknown) => {
    if (!part || typeof part !== "object" || Array.isArray(part)) return part;
    return Object.fromEntries(Object.entries(part).sort(([a], [b]) => a.localeCompare(b)));
  });
}

function toolSignature(item: ToolItem, call: ReturnType<typeof describeTool>) {
  const tool = item.type === "dynamic_tool" ? (item.toolName ?? call.name) : call.name;
  const key = tool
    .trim()
    .toLowerCase()
    .replace(/[\s-]+/g, "_");
  const prefix =
    (item.type === "dynamic_tool" ? (item.toolSource?.key ?? "") : "") + "\0" + key + "\0";
  if (call.id === "terminal_commands" && call.labels[0]) {
    return prefix + call.labels[0].trim().replace(/\s+/g, " ");
  }
  if (item.type === "file_change") return prefix + call.labels.map(normalizePath).sort().join("\0");
  if (item.type === "dynamic_tool" && call.id !== "subagents_mcp") {
    const path = dynamicPath(item);
    const query =
      typeof item.input === "object" ? field(item.input, "pattern", "query", "url") : "";
    if (query && call.id === "file_read_search") {
      return prefix + normalizePath(path) + "\0" + query.replace(/\s+/g, " ");
    }
    if (path) return prefix + normalizePath(path);
    if (call.labels[0]) return prefix + call.labels[0].trim().replace(/\s+/g, " ");
  }
  if (item.type === "file_search" || item.type === "web_search") {
    return prefix + call.labels.map((label) => label.trim().replace(/\s+/g, " ")).join("\0");
  }
  return prefix + stableArgs(call.payload);
}

type LoadedCall = {
  bucket: ReturnType<typeof bucket>;
  signature: string;
  row: TelemetryToolCallRow;
};

function rankCalls(calls: LoadedCall[], onLoop: (row: TelemetryToolCallRow, size: number) => void) {
  calls.sort((a, b) => a.row.stepOrdinal - b.row.stepOrdinal);
  const steps: Omit<TelemetryTopStepRow, "sharePercent">[] = [];
  for (let i = 0; i < calls.length;) {
    const first = calls[i]!;
    let end = i + 1;
    while (end < calls.length && calls[end]!.signature === first.signature) end++;
    const loopStreak = end - i >= 3 ? end - i : null;
    if (loopStreak) {
      first.bucket.suspectedLoopCount++;
      onLoop(first.row, loopStreak);
    }
    for (; i < end; i++) {
      const { bucket, row } = calls[i]!;
      bucket.calls.push(loopStreak ? { ...row, loopStreak } : row);
      steps.push({
        bucketId: bucket.id,
        itemId: row.itemId,
        stepOrdinal: row.stepOrdinal,
        turnOrdinal: row.turnOrdinal,
        toolName: row.toolName,
        detailLabel: row.label,
        durationMs: row.durationMs,
        estimatedTokens: row.estimatedTokens,
        failed: row.failed,
        jumpTarget: row.jumpTarget,
      });
    }
  }
  function rank(key: "durationMs" | "estimatedTokens") {
    const ranked = steps
      .filter((s) => s[key] !== null)
      .sort((a, b) => b[key]! - a[key]!)
      .slice(0, 5);
    const max = ranked[0]?.[key] ?? 0;
    return ranked.map((row) => ({ ...row, sharePercent: toPercent(row[key]!, max) }));
  }
  return { topSlowSteps: rank("durationMs"), topTokenSteps: rank("estimatedTokens") };
}

function subagentBucket(status: OrchestrationV2Subagent["status"]): TelemetrySubagentStatusBucket {
  switch (status) {
    case "running":
    case "pending":
    case "waiting":
      return "running";
    case "failed":
      return "failed";
    case "completed":
    case "idle":
      return "completed";
    case "interrupted":
    case "cancelled":
      return "interrupted";
    default:
      return status satisfies never;
  }
}

function summarizeSubagents(rows: TelemetrySubagentRow[], descendantThreadCount: number) {
  const counts = { running: 0, failed: 0, completed: 0, interrupted: 0 };
  let minStartMs = Infinity;
  let maxEndMs = -Infinity;
  let missing = 0;
  let maxRowTokens = 0;
  for (const { statusBucket, timelineRange, totalTokens } of rows) {
    counts[statusBucket]++;
    if (totalTokens === null) missing++;
    else maxRowTokens = Math.max(maxRowTokens, totalTokens);
    if (timelineRange) {
      minStartMs = Math.min(minStartMs, timelineRange.startMs);
      maxEndMs = Math.max(maxEndMs, timelineRange.endMs);
    }
  }
  const spanMs = maxEndMs - minStartMs;
  return {
    subagentRows: sortSubagents(rows).map((row) => {
      const range = row.timelineRange;
      if (!range) return row;
      return {
        ...row,
        timelineRange: {
          ...range,
          leftPercent: toPercent(range.startMs - minStartMs, spanMs),
          widthPercent: toPercent(range.endMs - range.startMs, spanMs),
        },
      };
    }),
    subagentsSummary: {
      totalCount: rows.length,
      loadedCount: rows.length,
      descendantThreadCount,
      runningCount: counts.running,
      completedCount: counts.completed,
      failedCount: counts.failed,
      interruptedCount: counts.interrupted,
      hideTokenColumn: missing > rows.length / 2,
      maxRowTokens,
      timeline: spanMs >= 0 ? { minStartMs, maxEndMs, spanMs } : null,
    },
  };
}

function sortSubagents(rows: TelemetrySubagentRow[]) {
  const order = { active: 0, failed: 1, completed: 2 };
  rows.sort((a, b) => order[a.statusGroup] - order[b.statusGroup]);
  if (rows.length < 2) return rows;
  const first = rows[0]!.fullTitle;
  let length = first.length;
  for (const row of rows) {
    let i = 0;
    while (i < length && first[i] === row.fullTitle[i]) i++;
    length = i;
  }
  while (length >= 4 && !/[\s:：\]】/|·–—-]/u.test(first[length - 1]!)) length--;
  if (length < 4 || rows.some((row) => !row.fullTitle.slice(length).trim())) return rows;
  return rows.map((row) => ({ ...row, displayTitle: row.fullTitle.slice(length).trim() }));
}

function isActive(status: string) {
  return ["pending", "preparing", "starting", "running", "waiting"].includes(status);
}

function isSettled(owner: { readonly status: string; readonly completedAt?: unknown } | undefined) {
  return (
    owner &&
    (owner.completedAt != null ||
      owner.status === "completed" ||
      terminalFailure(owner.status) !== null)
  );
}

function isRunClosedForThinking(
  run: { readonly status: string; readonly completedAt?: unknown } | undefined,
) {
  return Boolean(isSettled(run) || run?.status === "waiting");
}

function currentAction(
  input: ComposerTelemetryDialogLogicInput,
  turns: DialogTurn[],
  items: TelemetryDialogTurnItem[],
  children: Map<ChildItem["subagentId"], OrchestrationV2Subagent>,
  now: number,
) {
  const runs = input.runs?.filter((run) => run.status !== "rolled_back") ?? [];
  const runById = new Map(runs.map((run) => [run.id, run]));
  const turnById = new Map(turns.map((turn) => [turn.id, turn]));
  const activeTurn = turns.findLast((turn) => {
    if ((turn.status !== "pending" && turn.status !== "running") || turn.completedAt) return false;
    const run = turn.runId ? runById.get(turn.runId) : undefined;
    if (isRunClosedForThinking(run)) return false;
    if (run?.activeAttemptId && turn.runAttemptId && run.activeAttemptId !== turn.runAttemptId)
      return false;
    return true;
  });
  type Action = { kind: TelemetryActiveActionKind; detail: string | null; start: number | null };
  let action: Action | undefined;
  let approval: Action | undefined;
  const select = (candidate: Action) => {
    if (!action || (candidate.start ?? -Infinity) >= (action.start ?? -Infinity))
      action = candidate;
  };
  for (const item of items) {
    if (!isActive(item.status) || item.completedAt || item.type === "user_message") continue;
    const owner = item.providerTurnId ? turnById.get(item.providerTurnId) : undefined;
    const runId = item.runId ?? owner?.runId;
    const ownerRun = runId ? runById.get(runId) : undefined;
    const isIndependent =
      item.type === "approval_request" || item.type === "subagent" || item.type === "compaction";
    if (
      isSettled(owner) ||
      (isIndependent ? isSettled(ownerRun) : isRunClosedForThinking(ownerRun))
    )
      continue;
    const start = epoch(item.startedAt);
    switch (item.type) {
      case "approval_request":
        approval = { kind: "approval", detail: item.title ?? item.requestKind, start };
        break;
      case "subagent":
        if (!children.has(item.subagentId))
          select({ kind: "subagent", detail: item.title || item.prompt, start });
        break;
      case "compaction":
        select({ kind: "compacting", detail: item.title ?? item.trigger ?? null, start });
        break;
      case "command_execution":
      case "dynamic_tool":
      case "file_change":
      case "file_search":
      case "web_search": {
        const tool = describeTool(item);
        select({ kind: "tool", detail: tool.labels[0] || tool.name, start });
        break;
      }
      default:
        select({ kind: "thinking", detail: item.title, start });
    }
  }
  for (const child of children.values()) {
    if (!child.completedAt && subagentBucket(child.status) === "running") {
      select({
        kind: "subagent",
        detail: child.title || child.prompt,
        start: epoch(child.startedAt),
      });
    }
  }
  const current =
    approval ??
    (input.awaitingApproval
      ? { kind: "approval" as const, detail: null, start: null }
      : (action ??
        (activeTurn
          ? {
              kind: "thinking" as const,
              detail: null,
              start: epoch(activeTurn.startedAt),
            }
          : null)));
  const lastRun = runs.findLast((run) => run.status !== "queued");
  const lastTurn =
    lastRun?.status === "waiting"
      ? turns.findLast((turn) => turn.runId === lastRun.id)
      : (lastRun ?? turns.at(-1));
  const lastItem = items.at(-1);
  const failed = lastTurn
    ? lastTurn.status === "failed"
    : lastItem
      ? lastItem.status === "failed" || (lastItem.type === "error" && !lastItem.retry)
      : Array.from(children.values()).at(-1)?.status === "failed";
  const status: TelemetryHeaderStatusKind =
    current?.kind === "approval"
      ? "awaiting_approval"
      : current
        ? "running"
        : failed
          ? "error"
          : "idle";
  return {
    status,
    activeActionKind: current?.kind ?? null,
    activeActionDetail: current?.detail?.trim().slice(0, 120) || null,
    activeStepElapsedMs: current?.start != null ? Math.max(0, now - current.start) : null,
  };
}

function buildActivity(input: ComposerTelemetryDialogLogicInput) {
  const retained = telemetryScope(input.runs);
  const items = Array.from(new Map((input.turnItems ?? []).map((item) => [item.id, item])).values())
    .filter(retained)
    .sort((a, b) => a.ordinal - b.ordinal);
  const turns = Array.from(
    new Map((input.providerTurns ?? []).map((turn) => [turn.id, turn])).values(),
  )
    .filter(retained)
    .sort((a, b) => a.ordinal - b.ordinal);
  const ordinals = new Map(turns.map((turn) => [turn.id, turn.ordinal]));
  const incomplete =
    input.historyIncomplete ||
    Math.max(input.telemetry?.turnCount ?? 0, input.model.turnCount) > turns.length;
  const inScope = (item: TelemetryDialogTurnItem | undefined) =>
    !incomplete || !item?.providerTurnId || ordinals.has(item.providerTurnId);
  const scopedItems = incomplete ? items.filter(inScope) : items;
  const turnOrdinal = (item: TelemetryDialogTurnItem | undefined) =>
    item?.providerTurnId ? (ordinals.get(item.providerTurnId) ?? null) : null;
  const steps = new Map<string, number>();
  const firstItems = new Map<string, TelemetryDialogTurnItem>();
  const childItems = new Map<ChildItem["subagentId"], ChildItem>();
  for (const item of items) {
    if (item.type !== "user_message") steps.set(item.id, steps.size + 1);
    if (item.type === "subagent") childItems.set(item.subagentId, item);
    if (item.providerTurnId) {
      const first = firstItems.get(item.providerTurnId);
      if (!first || first.type === "user_message") firstItems.set(item.providerTurnId, item);
    }
  }
  const itemTarget = (item: TelemetryDialogTurnItem): TelemetryJumpTarget => ({
    turnItemId: item.id,
    providerTurnId: item.providerTurnId,
    runId: item.runId,
    turnOrdinal: turnOrdinal(item),
    unloaded: false,
  });
  const targetForTurn = (turn: DialogTurn): TelemetryJumpTarget => {
    const item = firstItems.get(turn.id);
    return {
      turnItemId: item?.id ?? null,
      providerTurnId: turn.id,
      runId: turn.runId ?? item?.runId ?? null,
      turnOrdinal: turn.ordinal,
      unloaded: !item,
    };
  };
  let output = incomplete
    ? 0
    : Math.max(input.telemetry?.totalOutputDurationMs ?? 0, input.model.totalOutputDurationMs);
  const compacted = new Set<string>();
  const compactions: Extract<TelemetryDialogTurnItem, { type: "compaction" }>[] = [];
  const turnSpans: Interval[] = [];
  const toolSpans: Interval[] = [];
  const otherSpans: Interval[] = [];
  const buckets = {
    file_read_search: bucket("file_read_search"),
    terminal_commands: bucket("terminal_commands"),
    code_edits_writes: bucket("code_edits_writes"),
    subagents_mcp: bucket("subagents_mcp"),
  };
  const counts = {
    error: 0,
    retry: 0,
    tool_failure: 0,
    interrupted: 0,
    failed: 0,
    suspected_loop: 0,
    cache_drop: 0,
  };
  const edits: FileEdit[] = [];
  const calls: LoadedCall[] = [];
  function collectCall(
    item: ToolItem | undefined,
    call: ReturnType<typeof describeTool>,
    span: Interval | null,
    status: string,
    key?: string,
  ) {
    const bucket = buckets[call.id];
    const estimatedTokens = addTool(bucket, call, span, status, key);
    if (!item) return;
    if (call.id === "code_edits_writes" && !call.failed && inScope(item))
      edits.push({ item, labels: call.labels });
    calls.push({
      bucket,
      signature: toolSignature(item, call),
      row: {
        itemId: item.id,
        stepOrdinal: steps.get(item.id)!,
        turnOrdinal: turnOrdinal(item),
        toolName: call.name,
        label: (call.labels.join(", ") || call.name).slice(0, 180),
        durationMs: duration(span),
        estimatedTokens,
        failed: call.failed,
        jumpTarget: itemTarget(item),
        exitCode: call.exitCode,
        omitted: call.omitted,
        loopStreak: null,
      },
    });
  }
  const anomalies: TelemetryAnomaly[] = [];
  function anomaly(
    kind: TelemetryAnomalyKind,
    title: string,
    message: string,
    jumpTarget: TelemetryJumpTarget,
    atMs: number | null,
    sourceId: string,
  ) {
    counts[kind]++;
    anomalies.push({
      id: `${kind}:${sourceId}`,
      stepOrdinal: jumpTarget.turnItemId ? (steps.get(jumpTarget.turnItemId) ?? null) : null,
      jumpTarget,
      kind,
      title: title.slice(0, 120),
      message: message.slice(0, 300),
      turnOrdinal: jumpTarget.turnOrdinal,
      atMs,
    });
  }
  const excludedChildren = new Set<ChildItem["subagentId"]>();
  for (const item of input.turnItems ?? []) {
    if (item.type === "subagent" && !childItems.has(item.subagentId) && !retained(item))
      excludedChildren.add(item.subagentId);
  }
  const children = new Map(
    (input.subagents ?? [])
      .filter((child) => retained(child) && !excludedChildren.has(child.id))
      .map((child) => [child.id, child]),
  );
  let effectiveNow = input.now;
  const observeTime = (value: unknown) => {
    const ms = DateTime.isDateTime(value)
      ? DateTime.toEpochMillis(value)
      : typeof value === "string"
        ? epoch(value)
        : null;
    if (ms !== null && ms > effectiveNow) effectiveNow = ms;
  };
  for (const run of input.runs ?? []) {
    if (run.status === "rolled_back") continue;
    if ("startedAt" in run) observeTime(run.startedAt);
    if ("updatedAt" in run) observeTime(run.updatedAt);
    if ("completedAt" in run) observeTime(run.completedAt);
  }
  for (const turn of turns) {
    observeTime(turn.startedAt);
    observeTime(turn.completedAt);
  }
  for (const item of items) {
    observeTime(item.startedAt);
    if ("updatedAt" in item) observeTime(item.updatedAt);
    observeTime(item.completedAt);
  }
  for (const child of children.values()) {
    observeTime(child.startedAt);
    observeTime(child.updatedAt);
    observeTime(child.completedAt);
  }
  const subagentRows: TelemetrySubagentRow[] = [];
  for (const turn of turns) {
    const span = interval(turn, effectiveNow);
    if (span) turnSpans.push(span);
    if (incomplete) {
      const ms = turn.turnTokenUsage?.outputDurationMs ?? turn.tokenUsage?.outputDurationMs ?? 0;
      if (Number.isFinite(ms) && ms > 0) output += ms;
    }
    const kind = terminalFailure(turn.status);
    if (kind)
      anomaly(
        kind,
        "",
        "",
        targetForTurn(turn),
        epoch(turn.completedAt) ?? epoch(turn.startedAt),
        "turn:" + turn.id,
      );
  }
  for (const item of items) {
    const atMs =
      epoch(item.completedAt) ??
      ("updatedAt" in item ? epoch(item.updatedAt) : null) ??
      epoch(item.startedAt);
    switch (item.type) {
      case "compaction":
        if (item.status === "completed") {
          if (item.providerTurnId) compacted.add(item.providerTurnId);
          compactions.push(item);
        }
        break;
      case "error":
        anomaly(
          item.retry ? "retry" : "error",
          item.title ?? item.failure.code ?? item.failure.class,
          item.failure.message,
          itemTarget(item),
          atMs,
          "item:" + item.id,
        );
        break;
      case "approval_request": {
        const span = interval(item, effectiveNow);
        if (span && inScope(item)) otherSpans.push(span);
        break;
      }
      case "command_execution":
      case "file_change":
      case "file_search":
      case "web_search":
      case "dynamic_tool": {
        const call = describeTool(item);
        const span = interval(item, effectiveNow);
        if (span && inScope(item)) toolSpans.push(span);
        collectCall(item, call, span, item.status);
        const kind = call.failed ? "tool_failure" : terminalFailure(item.status);
        if (kind) {
          const label = call.labels[0] || call.name;
          const detail = field(call.output, "message", "error", "stderr");
          anomaly(
            kind,
            item.title ?? label,
            detail || (call.exitCode !== null ? "exit " + call.exitCode : ""),
            itemTarget(item),
            atMs,
            "item:" + item.id,
          );
        }
        break;
      }
    }
  }
  for (const id of new Set([...children.keys(), ...childItems.keys()])) {
    const item = childItems.get(id);
    const child = children.get(id);
    const row = child ?? item;
    if (!row) continue;
    const span = interval(row, effectiveNow);
    if (span && inScope(item)) otherSpans.push(span);
    if (child && !input.isSubagentThread) {
      const threadId = child.remoteChild?.threadId ?? child.childThreadId;
      const fullTitle = child.title || child.prompt || child.id;
      const childRow: TelemetrySubagentRow = {
        statusBucket: subagentBucket(child.status),
        timelineRange: span
          ? { startMs: span[0], endMs: span[1], leftPercent: 0, widthPercent: 0 }
          : null,
        subagent: child,
        fullTitle,
        displayTitle: fullTitle,
        durationMs: duration(span),
        modelLabel: child.executedModel ?? child.modelSelection?.model ?? child.model,
        totalTokens: threadId
          ? (input.loadedSubagentTokensByThreadId?.get(threadId) ?? null)
          : null,
        statusGroup: isActive(child.status)
          ? "active"
          : terminalFailure(child.status)
            ? "failed"
            : "completed",
      };
      subagentRows.push(childRow);
    }
    const label = child?.title || item?.title || row.prompt || "";
    const target = item
      ? itemTarget(item)
      : {
          turnItemId: null,
          providerTurnId: null,
          runId: row.runId,
          turnOrdinal: null,
          unloaded: true,
        };
    const atMs = epoch(row.completedAt) ?? epoch(row.updatedAt);
    const result = row.result ?? item?.result;
    const kind = terminalFailure(row.status);
    if (kind) anomaly(kind, label, result || row.progress || "", target, atMs, "child:" + id);
    if (child?.connectionRetry)
      anomaly(
        "retry",
        label,
        child.progress || String(child.connectionRetry.attempt),
        target,
        epoch(child.updatedAt),
        "child:" + id,
      );
    collectCall(
      item,
      {
        id: "subagents_mcp",
        name: "subagent",
        labels: [label || id],
        payload: row.prompt || item?.prompt,
        output: result,
        failed: kind === "failed",
        omitted: !!(child?.resultOmitted || item?.resultOmitted),
        exitCode: null,
        additions: 0,
        deletions: 0,
      },
      span,
      row.status,
      id,
    );
  }
  compactions.sort((a, b) => {
    const left = epoch(a.completedAt);
    const right = epoch(b.completedAt);
    if (left !== null && right !== null && left !== right) return left - right;
    const leftTurn = turnOrdinal(a);
    const rightTurn = turnOrdinal(b);
    return leftTurn !== null && rightTurn !== null ? leftTurn - rightTurn : 0;
  });
  const compactionHistory = compactions.map((item) => ({
    id: item.id,
    ...compactSummary(item),
    completedAtMs: epoch(item.completedAt) ?? epoch(item.updatedAt) ?? epoch(item.startedAt),
    turnOrdinal: turnOrdinal(item),
    trigger: item.trigger ?? null,
    summary: item.summary ?? null,
  }));
  const snapshot = input.telemetry?.latestCompaction;
  const earlier = snapshot && retained(snapshot) ? snapshot : null;
  const pending = input.postCompactionPending ?? input.model.postCompactionPending;
  const compactionCount = Math.max(
    input.model.compactionCount,
    compactionHistory.length,
    earlier || pending ? 1 : 0,
  );
  const lastLoaded = compactionHistory.at(-1);
  const latestCompaction =
    compactionCount > 0
      ? compactSummary(
          lastLoaded ??
            earlier ?? {
              beforeTokenCount: pending?.beforeTokenCount ?? undefined,
            },
        )
      : null;
  const latest =
    lastLoaded ??
    (latestCompaction && {
      ...latestCompaction,
      trigger: earlier?.trigger ?? null,
      completedAtMs: epoch(earlier ? earlier.completedAt : pending?.compactedAt),
      turnOrdinal: earlier?.providerTurnId ? (ordinals.get(earlier.providerTurnId) ?? null) : null,
    });
  const allBuckets = Object.values(buckets);
  const maxCount = Math.max(...allBuckets.map((b) => b.count));
  const total = allBuckets.reduce((sum, b) => sum + b.count, 0);
  const skills = input.skills ?? [];
  const skillRows = buildSkillRows(
    items,
    skills,
    itemTarget,
    children,
    childItems,
    input.isSubagentThread,
  );
  const enabledSkillNames = skillRows
    .filter((row) => row.enabled)
    .map(({ skill }) => skill.displayName ?? skill.name);
  skillRows.sort((a, b) => b.count - a.count);
  const triggeredSkillNames = skillRows
    .filter((row) => row.count > 0)
    .map(({ skill }) => skill.displayName ?? skill.name);
  const ranked = rankCalls(calls, (row, size) => {
    anomaly("suspected_loop", row.toolName, "×" + size, row.jumpTarget, null, row.itemId);
  });
  const trends = buildTrends(turns, compacted, effectiveNow, targetForTurn);
  for (const trend of trends) {
    if (trend.warning)
      anomaly(
        "cache_drop",
        "",
        "↓ " + trend.cacheDropPoints?.toFixed(1) + " pp",
        trend.jumpTarget,
        null,
        trend.turnId,
      );
  }
  const byTurn = new Map<string, number>();
  for (const { jumpTarget } of anomalies) {
    const id = jumpTarget?.providerTurnId;
    if (id) byTurn.set(id, (byTurn.get(id) ?? 0) + 1);
  }
  anomalies.sort(
    (a, b) =>
      (b.atMs ?? 0) - (a.atMs ?? 0) ||
      (b.turnOrdinal ?? 0) - (a.turnOrdinal ?? 0) ||
      (b.stepOrdinal ?? 0) - (a.stepOrdinal ?? 0),
  );
  let dominantKind: TelemetryAnomalyKind | null = null;
  let dominantCount = 0;
  for (const { kind } of anomalies) {
    if (counts[kind] > dominantCount) {
      dominantKind = kind;
      dominantCount = counts[kind];
    }
  }
  const header: TelemetryHeaderModel = {
    ...currentAction(input, turns, scopedItems, children, effectiveNow),
    scopeKind: input.isForkThread
      ? incomplete
        ? "fork_loaded_window"
        : "fork_branch"
      : incomplete
        ? "loaded_window"
        : "full_thread",
    loadedTurnCount: turns.length,
    totalTurnCount: Math.max(input.model.turnCount, input.telemetry?.turnCount ?? 0, turns.length),
  };
  return {
    header,
    recentSpeedSeries: turns
      .filter((turn) => turn.status === "completed")
      .slice(-20)
      .map((turn) => {
        const usage = turn.turnTokenUsage ?? turn.tokenUsage;
        return telemetryOutputRate(usage?.outputTokens ?? 0, usage?.outputDurationMs ?? 0);
      }),
    totalDurationMs: turnSpans.length ? unionMs(turnSpans) : null,
    ...ranked,
    ...changedFileStats(
      edits,
      collectCheckpoints(input, scopedItems, turns, incomplete),
      input.runs,
    ),
    compaction: {
      totalCount: compactionCount,
      loadedCount: compactions.length,
      unloadedEarlierCount: compactionCount - compactions.length,
      latest,
    },
    toolDistribution: allBuckets.map((b) => finishBucket(b, total, maxCount)),
    skillsAndCompaction: { enabledSkillNames, triggeredSkillNames, latestCompaction },
    skillsSummary: {
      totalCount: skills.length,
      enabledCount: enabledSkillNames.length,
      disabledCount: skills.length - enabledSkillNames.length,
      triggeredCount: triggeredSkillNames.length,
      mainTriggeredCount: skillRows.filter((row) => row.mainCount > 0).length,
      subagentTriggeredCount: skillRows.filter((row) => row.subagentCount > 0).length,
    },
    skillRows,
    compactionHistory,
    ...summarizeSubagents(subagentRows, input.model.subagentCount),
    turnTrends: trends.map((trend) => {
      const anomalyCount = byTurn.get(trend.turnId) ?? 0;
      return { ...trend, anomalyCount, hasAnomaly: anomalyCount > 0 };
    }),
    timing: timing(output, incomplete, turnSpans, toolSpans, otherSpans),
    anomalies: {
      hasAnySignal: anomalies.length > 0,
      capsules: {
        toolFailures: counts.tool_failure,
        suspectedLoops: counts.suspected_loop,
        cacheDrops: counts.cache_drop,
        otherErrors: counts.error + counts.failed + counts.retry + counts.interrupted,
      },
      counts,
      items: anomalies,
      totalCount: anomalies.length,
      dominantKind,
      dominantCount,
      latestTurnOrdinal: anomalies.find((row) => row.turnOrdinal !== null)?.turnOrdinal ?? null,
    },
  };
}

function terminalFailure(status: string) {
  if (status === "failed") return "failed";
  if (status === "cancelled" || status === "interrupted") return "interrupted";
  return null;
}

function deriveDialogBase(input: ComposerTelemetryDialogLogicInput) {
  const { model } = input;
  const isSubagent = input.isSubagentThread === true;

  const cacheHitRatePercent =
    model.totalInputTokens > 0
      ? toPercent(model.totalCachedInputTokens, model.totalInputTokens)
      : null;
  const cacheHitRateLabel =
    cacheHitRatePercent === null ? null : cacheHitRatePercent.toFixed(1) + "%";

  const usedTokens = input.contextWindow?.usedTokens ?? null;
  const isCompactedPending = usedTokens === null && input.postCompactionPending != null;
  const modelMaxTokens =
    input.contextWindow?.maxTokens ??
    (isCompactedPending ? input.postCompactionPending?.maxTokens : null) ??
    input.modelMaxContextTokens ??
    0;
  const rawCompactAt = isCompactedPending
    ? input.postCompactionPending?.compactsAutomatically === false
      ? null
      : (input.postCompactionPending?.autoCompactThreshold ?? null)
    : input.contextWindow?.compactsAutomatically === false
      ? null
      : (input.contextWindow?.autoCompactThreshold ?? null);
  const rawCompactSource = isCompactedPending
    ? input.postCompactionPending?.autoCompactThresholdSource
    : input.contextWindow?.autoCompactThresholdSource;
  const budget = resolveThreadContextBudget({
    usedTokens,
    modelMaxTokens,
    presetMaxContextTokens: input.presetMaxContextTokens,
    autoCompactThreshold: rawCompactAt,
    autoCompactThresholdSource: rawCompactAt !== null ? rawCompactSource : null,
  });
  const compactContextPill = computeContextUsagePill(usedTokens, budget.compactBudgetTokens);
  const description = describeThreadContextBudget(
    budget,
    usedTokens,
    formatCompactTokenCount,
    input.resolveMessage,
  );

  const cachedInputTokens = Math.min(model.totalCachedInputTokens, model.totalInputTokens);
  const uncachedInputTokens = Math.max(0, model.totalInputTokens - cachedInputTokens);
  const outputTokens = model.totalOutputTokens;
  const totalTokens = model.totalTokens;

  const makeRow = (
    id: TokenBreakdownRow["id"],
    tokens: number,
    color: string,
  ): TokenBreakdownRow => {
    const percent = toPercent(tokens, totalTokens);
    return {
      id,
      tokens,
      percent,
      percentLabel: `${percent.toFixed(1)}%`,
      color,
    };
  };

  const breakdownRows: readonly TokenBreakdownRow[] = [
    makeRow("cached_input", cachedInputTokens, "var(--info)"),
    makeRow("uncached_input", uncachedInputTokens, "var(--warning)"),
    makeRow("output", outputTokens, "var(--text-secondary)"),
  ];

  const showSubagentSplit = !isSubagent && model.subagentTokens > 0;
  const ownershipRows: readonly TokenBreakdownRow[] = showSubagentSplit
    ? [
        makeRow("main_thread", model.selfTokens, CONTEXT_USAGE_COLOR_NORMAL),
        makeRow("subagents", model.subagentTokens, CONTEXT_USAGE_COLOR_WARNING),
      ]
    : [];

  const usageLimits = buildUsageLimitCards({
    activeProviderInstanceId: input.activeProviderInstanceId,
    providers: input.providers ?? [],
    sources: input.usageLimitSources ?? [],
    now: input.now,
    resolveMessage: input.resolveMessage,
  });

  return {
    cacheHitRateLabel,
    cacheHitRatePercent,
    context: {
      hasWindow: compactContextPill.hasRatio,
      estimated: input.contextWindow?.estimated === true,
      hasUsedOnly:
        !compactContextPill.hasRatio &&
        typeof usedTokens === "number" &&
        Number.isFinite(usedTokens) &&
        usedTokens > 0,
      isCompactedPending,
      beforeTokenCount: isCompactedPending
        ? (input.postCompactionPending?.beforeTokenCount ?? null)
        : null,
      usedTokens,
      maxTokens: budget.effectiveMaxTokens,
      modelMaxTokens: budget.modelMaxTokens,
      presetCap: budget.presetCap,
      usesPresetCap: budget.usesPresetCap,
      compactBudgetTokens: budget.compactBudgetTokens,
      ratio: compactContextPill.ratio,
      percent: budget.usedPercent,
      precisePercentLabel: `${(compactContextPill.ratio * 100).toFixed(1)}%`,
      tone: compactContextPill.tone,
      fillColor: compactContextPill.fillColor,
      availableTokens: budget.space.available,
      availablePercent: budget.availablePercent,
      hasReachedCompactBudget: budget.hasReachedCompactBudget,
      hasReachedAutoCompact: budget.hasReachedAutoCompact,
      effectiveCompactAt: budget.effectiveCompactAt,
      autoCompactThresholdSource: budget.autoCompactThresholdSource,
      autoCompactSourceLabel: description.sourceLabel,
      description,
    },
    tokenBreakdown: {
      totalTokens,
      rows: breakdownRows,
      showSubagentSplit,
      ownershipRows,
    },
    usageLimits,
  };
}

export function deriveComposerTelemetryDialogModel(
  input: ComposerTelemetryDialogLogicInput,
): ComposerTelemetryDialogModel {
  const { cacheHitRatePercent, ...base } = deriveDialogBase(input);
  const { totalDurationMs, recentSpeedSeries, ...activity } = buildActivity(input);
  const { outputMs, toolMs, otherMs } = activity.timing;
  const segments = [
    ["model", outputMs ?? 0],
    ["tool", toolMs ?? 0],
    ["approval", otherMs ?? 0],
  ] as const;
  const total = totalDurationMs ?? segments.reduce((sum, [, ms]) => sum + ms, 0);
  const reported = input.contextWindow?.cost?.amount;
  const estimate = input.telemetry?.estimatedCostUsd;
  return {
    ...base,
    ...activity,
    costAndQuotaHasData:
      base.usageLimits.cards.length > 0 ||
      (reported != null && Number.isFinite(reported) && reported >= 0) ||
      (estimate != null && Number.isFinite(estimate) && estimate > 0),
    metricStrip: {
      recentSpeedSeries,
      timingSegments: segments.map(([id, durationMs]) => ({
        id,
        durationMs,
        percent: toPercent(durationMs, total),
      })),
      cacheHitRatePercent,
      turnCount: input.model.turnCount,
      stepCount: input.model.stepCount,
      contextPercent: base.context.hasWindow ? base.context.percent : null,
      isCompactedPending: base.context.isCompactedPending,
      cacheHitRateLabel: base.cacheHitRateLabel,
      tokensPerSecondLabel: input.model.tokensPerSecondLabel,
      totalDurationMs,
    },
    cost: {
      reported: input.contextWindow?.cost ?? null,
      estimatedCostUsd: input.telemetry?.estimatedCostUsd ?? null,
      cacheSavingsUsd: input.telemetry?.cacheSavingsUsd ?? null,
    },
  };
}

type OptionalFields<T, K extends keyof T> = Omit<T, K> & Partial<Pick<T, K>>;
type LegacyStep = OptionalFields<TelemetryTopStepRow, "bucketId" | "sharePercent">;
type AnomalySummary = ComposerTelemetryDialogModel["anomalies"];

// Existing consumers can still supply snapshots without chart data.
export interface ComposerTelemetryDialogViewModel extends OptionalFields<
  Omit<
    ComposerTelemetryDialogModel,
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
  readonly skillRows: readonly OptionalFields<
    TelemetrySkillRow,
    "key" | "enabled" | "firstTriggerTarget" | "mainCount" | "subagentCount"
  >[];
  readonly metricStrip: OptionalFields<
    TelemetryMetricStripModel,
    "cacheHitRatePercent" | "recentSpeedSeries" | "timingSegments"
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
    "cachedInputTokens" | "uncachedInputTokens" | "hasAnomaly" | "anomalyCount"
  >[];
  readonly anomalies: OptionalFields<
    Omit<AnomalySummary, "counts">,
    "capsules" | "hasAnySignal"
  > & {
    readonly counts: OptionalFields<AnomalySummary["counts"], "suspected_loop" | "cache_drop">;
  };
}
