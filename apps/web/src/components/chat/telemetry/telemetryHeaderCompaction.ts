import type { OrchestrationV2Subagent } from "@coop-code/contracts";

import type {
  ChildItem,
  ComposerTelemetryDialogLogicInput,
  DialogTurn,
  TelemetryActiveActionKind,
  TelemetryDialogTurnItem,
  TelemetryHeaderStatusKind,
} from "./telemetryDialogTypes";
import { compactSummary } from "./telemetryQuota";
import { subagentBucket } from "./telemetrySubagents";
import { epoch, isActive, isRunClosedForThinking, isSettled } from "./telemetryTime";
import { describeTool } from "./telemetryTools";

export function currentAction(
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
    if (run?.activeAttemptId && turn.runAttemptId && run.activeAttemptId !== turn.runAttemptId) {
      return false;
    }
    return true;
  });
  type Action = { kind: TelemetryActiveActionKind; detail: string | null; start: number | null };
  let action: Action | undefined;
  let approval: Action | undefined;
  const select = (candidate: Action) => {
    if (!action || (candidate.start ?? -Infinity) >= (action.start ?? -Infinity)) {
      action = candidate;
    }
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
    ) {
      continue;
    }
    const start = epoch(item.startedAt);
    switch (item.type) {
      case "approval_request":
        approval = { kind: "approval", detail: item.title ?? item.requestKind, start };
        break;
      case "subagent":
        if (!children.has(item.subagentId)) {
          select({ kind: "subagent", detail: item.title || item.prompt, start });
        }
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

export function resolveCompactionSummary(params: {
  readonly input: ComposerTelemetryDialogLogicInput;
  readonly compactions: Extract<TelemetryDialogTurnItem, { type: "compaction" }>[];
  readonly retained: (row: {
    readonly runId?: string | null | undefined;
    readonly providerTurnId?: string | null | undefined;
    readonly status?: string;
  }) => boolean;
  readonly ordinals: ReadonlyMap<string, number>;
  readonly turnOrdinal: (item: TelemetryDialogTurnItem | undefined) => number | null;
  readonly compactedTurnIds: Set<string>;
  readonly standaloneCompactionTimesMs: number[];
}) {
  const {
    input,
    compactions,
    retained,
    ordinals,
    turnOrdinal,
    compactedTurnIds,
    standaloneCompactionTimesMs,
  } = params;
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
  if (earlier) {
    if (earlier.providerTurnId) compactedTurnIds.add(earlier.providerTurnId);
    else {
      const earlierAtMs = epoch(earlier.completedAt);
      if (earlierAtMs !== null) standaloneCompactionTimesMs.push(earlierAtMs);
    }
  }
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
  return { compactionHistory, compactionCount, latestCompaction, latest };
}
