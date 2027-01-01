import { providerTurnTelemetryUsage } from "@coop-code/client-runtime/state/orchestration-v2-projection";
import * as DateTime from "effect/DateTime";

import { telemetryOutputRate, telemetryScope } from "../composerTelemetry.logic";
import { unsuccessfulChange } from "../outputFileChanges";
import { changedFileStats, collectCheckpoints, type FileEdit } from "./telemetryChangedFiles";
import type {
  ChildItem,
  ComposerTelemetryDialogLogicInput,
  DialogTurn,
  Interval,
  TelemetryAnomaly,
  TelemetryAnomalyKind,
  TelemetryDialogTurnItem,
  TelemetryHeaderModel,
  TelemetryJumpTarget,
  TelemetrySubagentRow,
  ToolItem,
} from "./telemetryDialogTypes";
import { currentAction, resolveCompactionSummary } from "./telemetryHeaderCompaction";
import { rankCalls, toolSignature, type LoadedCall } from "./telemetryLoopDetect";
import { computeCompactionUsage, computeTurnsReportedCost } from "./telemetryQuota";
import { buildSkillRows } from "./telemetrySkills";
import { subagentBucket, summarizeSubagents } from "./telemetrySubagents";
import {
  duration,
  epoch,
  field,
  interval,
  isActive,
  terminalFailure,
  timing,
} from "./telemetryTime";
import {
  addTool,
  createBucket,
  describeTool,
  finishBucket,
  type DescribedTool,
} from "./telemetryTools";
import { buildTrends } from "./telemetryTrends";

export function buildActivity(input: ComposerTelemetryDialogLogicInput) {
  const retained = telemetryScope(input.runs, input.providerTurns);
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
  const turnRunIds = new Map<string, string>();
  const childItems = new Map<ChildItem["subagentId"], ChildItem>();
  for (const item of items) {
    if (item.type !== "user_message") steps.set(item.id, steps.size + 1);
    if (item.type === "subagent") childItems.set(item.subagentId, item);
    if (item.providerTurnId) {
      const first = firstItems.get(item.providerTurnId);
      if (!first || first.type === "user_message") firstItems.set(item.providerTurnId, item);
      if (item.runId && !turnRunIds.has(item.providerTurnId)) {
        turnRunIds.set(item.providerTurnId, item.runId);
      }
    }
  }
  const attemptRunIds = new Map<string, string>();
  for (const run of input.runs ?? []) {
    if (run.activeAttemptId) attemptRunIds.set(run.activeAttemptId, run.id);
  }
  for (const turn of turns) {
    const resolvedRunId =
      turn.runId ??
      turnRunIds.get(turn.id) ??
      (turn.runAttemptId ? attemptRunIds.get(turn.runAttemptId) : undefined);
    if (resolvedRunId) turnRunIds.set(turn.id, resolvedRunId);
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
      runId: turnRunIds.get(turn.id) ?? item?.runId ?? null,
      turnOrdinal: turn.ordinal,
      unloaded: !item,
    };
  };
  let output = incomplete ? 0 : input.model.totalOutputDurationMs;
  const compactedTurnIds = new Set<string>();
  const standaloneCompactionTimesMs: number[] = [];
  const modelSwitchTurnIds = new Set<string>();
  const modelSwitchRunIds = new Set<string>();
  const compactions: Extract<TelemetryDialogTurnItem, { type: "compaction" }>[] = [];
  const turnSpans: Interval[] = [];
  const toolSpans: Interval[] = [];
  const otherSpans: Interval[] = [];
  const buckets = {
    file_read_search: createBucket("file_read_search"),
    terminal_commands: createBucket("terminal_commands"),
    code_edits_writes: createBucket("code_edits_writes"),
    subagents_mcp: createBucket("subagents_mcp"),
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
    call: DescribedTool,
    span: Interval | null,
    status: string,
    segmentKey: string,
    itemAtMs: number | null,
    key?: string,
  ) {
    const bucket = buckets[call.id];
    const estimatedTokens = addTool(bucket, call, span, status, key);
    if (!item) return;
    if (call.changes && !unsuccessfulChange(item.status) && inScope(item)) {
      edits.push({ item, changes: call.changes });
    }
    calls.push({
      bucket,
      signature: toolSignature(item, call),
      segmentKey,
      atMs: itemAtMs,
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
    counts[kind] += 1;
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
    if (item.type === "subagent" && !childItems.has(item.subagentId) && !retained(item)) {
      excludedChildren.add(item.subagentId);
    }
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
  const errorTurnIds = new Set<string>();
  const errorRunIdsWithoutTurn = new Set<string>();
  const interruptedTurnIds = new Set<string>();
  const interruptedRunIdsWithoutTurn = new Set<string>();
  const seenErrorFingerprints = new Set<string>();
  let userBoundaryIndex = 0;

  for (const item of items) {
    const atMs =
      epoch(item.completedAt) ??
      ("updatedAt" in item ? epoch(item.updatedAt) : null) ??
      epoch(item.startedAt);
    switch (item.type) {
      case "user_message":
        userBoundaryIndex += 1;
        if (item.modelSwitch != null) {
          if (item.providerTurnId) modelSwitchTurnIds.add(item.providerTurnId);
          else if (item.runId) modelSwitchRunIds.add(item.runId);
        }
        break;
      case "handoff":
        if (item.providerTurnId) modelSwitchTurnIds.add(item.providerTurnId);
        else if (item.runId) modelSwitchRunIds.add(item.runId);
        break;
      case "compaction":
        if (item.status === "completed") {
          if (item.providerTurnId) compactedTurnIds.add(item.providerTurnId);
          else if (atMs !== null) standaloneCompactionTimesMs.push(atMs);
          compactions.push(item);
        }
        break;
      case "error": {
        if (!item.retry) {
          const sourceKey =
            item.runId ??
            (item.providerTurnId ? turnRunIds.get(item.providerTurnId) : undefined) ??
            item.providerTurnId ??
            "";
          const fp = `${sourceKey}\0${(item.failure.code ?? item.failure.class ?? "").toLowerCase()}\0${item.failure.message.trim().toLowerCase()}`;
          if (item.providerTurnId) errorTurnIds.add(item.providerTurnId);
          else if (item.runId) errorRunIdsWithoutTurn.add(item.runId);
          if (sourceKey && seenErrorFingerprints.has(fp)) break;
          if (sourceKey) seenErrorFingerprints.add(fp);
        }
        anomaly(
          item.retry ? "retry" : "error",
          item.title ?? item.failure.code ?? item.failure.class,
          item.failure.message,
          itemTarget(item),
          atMs,
          "item:" + item.id,
        );
        break;
      }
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
        const segKey = `${userBoundaryIndex}\0${item.providerTurnId ?? ""}\0${item.runId ?? ""}`;
        collectCall(item, call, span, item.status, segKey, atMs);
        const kind = call.failed ? "tool_failure" : terminalFailure(item.status);
        if (kind) {
          if (kind === "interrupted") {
            if (item.providerTurnId) interruptedTurnIds.add(item.providerTurnId);
            else if (item.runId) interruptedRunIdsWithoutTurn.add(item.runId);
          }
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
  const subagentRows: TelemetrySubagentRow[] = [];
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
    if (kind) {
      if (kind === "interrupted") {
        if (item?.providerTurnId) interruptedTurnIds.add(item.providerTurnId);
        else if (row.runId) interruptedRunIdsWithoutTurn.add(row.runId);
      }
      anomaly(kind, label, result || row.progress || "", target, atMs, "child:" + id);
    }
    if (child?.connectionRetry) {
      anomaly(
        "retry",
        label,
        child.progress || String(child.connectionRetry.attempt),
        target,
        epoch(child.updatedAt),
        "child:" + id,
      );
    }
    const childSegKey = `child\0${item?.providerTurnId ?? ""}\0${row.runId ?? ""}`;
    collectCall(
      item,
      {
        id: "subagents_mcp",
        name: "subagent",
        changes: null,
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
      childSegKey,
      atMs,
      id,
    );
  }
  for (const turn of turns) {
    const span = interval(turn, effectiveNow);
    if (span) turnSpans.push(span);
    if (incomplete) output += providerTurnTelemetryUsage(turn).outputDurationMs;
    const turnRunId = turnRunIds.get(turn.id);
    if (turnRunId && modelSwitchRunIds.has(turnRunId)) {
      modelSwitchTurnIds.add(turn.id);
    }
    const kind = terminalFailure(turn.status);
    if (!kind) continue;
    const coveredBySameSource =
      (kind === "failed" &&
        (errorTurnIds.has(turn.id) ||
          (turnRunId != null && errorRunIdsWithoutTurn.has(turnRunId)))) ||
      (kind === "interrupted" &&
        (interruptedTurnIds.has(turn.id) ||
          (turnRunId != null && interruptedRunIdsWithoutTurn.has(turnRunId))));
    if (coveredBySameSource) continue;
    anomaly(
      kind,
      "",
      "",
      targetForTurn(turn),
      epoch(turn.completedAt) ?? epoch(turn.startedAt),
      "turn:" + turn.id,
    );
  }
  const { compactionHistory, compactionCount, latestCompaction, latest } = resolveCompactionSummary(
    {
      input,
      compactions,
      retained,
      ordinals,
      turnOrdinal,
      compactedTurnIds,
      standaloneCompactionTimesMs,
    },
  );
  const allBuckets = Object.values(buckets);
  const maxCount = Math.max(...allBuckets.map((b) => b.count));
  const total = allBuckets.reduce((sum, b) => sum + b.count, 0);
  const skillRows = buildSkillRows(
    items,
    input.skills ?? [],
    itemTarget,
    children,
    childItems,
    input.isSubagentThread,
    input.telemetry?.skillUsages,
  );
  const enabledSkillNames = skillRows
    .filter((row) => row.enabled)
    .map(({ skill }) => skill.displayName ?? skill.name);
  skillRows.sort((a, b) => b.count - a.count);
  const triggeredSkillNames = skillRows
    .filter((row) => row.count > 0)
    .map(({ skill }) => skill.displayName ?? skill.name);
  const ranked = rankCalls(calls, (row, size, atMs) => {
    anomaly("suspected_loop", row.toolName, "×" + size, row.jumpTarget, atMs, row.itemId);
  });
  const trends = buildTrends(
    turns,
    { compactedTurnIds, modelSwitchTurnIds, standaloneCompactionTimesMs },
    effectiveNow,
    targetForTurn,
  );
  for (const trend of trends) {
    if (trend.warning) {
      anomaly(
        "cache_drop",
        "",
        "↓ " + trend.cacheDropPoints?.toFixed(1) + " pp",
        trend.jumpTarget,
        trend.atMs,
        trend.turnId,
      );
    }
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
  const compactionUsage = computeCompactionUsage(input.telemetry?.compactionUsage, turns, isActive);
  const { turnsReportedCostUsd, missingReport } = computeTurnsReportedCost(
    turns,
    input.providerTurns,
    input.liveTokenUsage,
    incomplete,
  );
  const fileStats = changedFileStats(
    edits,
    collectCheckpoints(input, scopedItems, turns, incomplete),
    input,
  );
  for (const file of fileStats.changedFiles.files) {
    if (file.latestTurnItemId !== null) buckets.code_edits_writes.fileCount += 1;
  }
  return {
    header,
    turnsReportedCostUsd,
    missingReport,
    recentSpeedSeries: turns
      .filter((turn) => turn.status === "completed")
      .slice(-20)
      .map((turn) => {
        const { timedOutputTokens, outputDurationMs } = providerTurnTelemetryUsage(turn);
        return telemetryOutputRate(timedOutputTokens, outputDurationMs);
      }),
    ...timing(output, turnSpans, toolSpans, otherSpans),
    ...ranked,
    ...fileStats,
    compaction: {
      totalCount: compactionCount,
      loadedCount: compactions.length,
      unloadedEarlierCount: compactionCount - compactions.length,
      usage: compactionUsage,
      latest,
    },
    toolDistribution: allBuckets.map((b) => finishBucket(b, total, maxCount)),
    skillsAndCompaction: { enabledSkillNames, triggeredSkillNames, latestCompaction },
    skillsSummary: {
      totalCount: skillRows.length,
      enabledCount: enabledSkillNames.length,
      disabledCount: skillRows.length - enabledSkillNames.length,
      triggeredCount: triggeredSkillNames.length,
      mainTriggeredCount: skillRows.filter((row) => row.mainCount > 0).length,
      subagentTriggeredCount: skillRows.filter((row) => row.subagentCount > 0).length,
    },
    skillRows,
    compactionHistory,
    ...summarizeSubagents(subagentRows, input.model.subagentCount),
    turnTrends: trends.map(({ atMs: _atMs, ...trend }) => {
      const anomalyCount = byTurn.get(trend.turnId) ?? 0;
      return { ...trend, anomalyCount, hasAnomaly: anomalyCount > 0 };
    }),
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
