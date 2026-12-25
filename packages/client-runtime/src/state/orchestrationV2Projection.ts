import { applyThreadPullRequestLinkUpdate } from "../threadPullRequests.ts";
import {
  applyOrchestrationV2ThreadVisit,
  isQueuedProviderThreadPlaceholder,
} from "@coop-code/contracts";
import type {
  OrchestrationV2ProviderTurn,
  OrchestrationV2Run,
  OrchestrationV2ThreadProjection,
  OrchestrationV2ThreadStreamItem,
  OrchestrationV2ThreadTelemetry,
  OrchestrationV2TurnItem,
} from "@coop-code/contracts";
import {
  restoreSubagentBodies,
  restoreTurnItemBodies,
  type DedupedBodySource,
} from "@coop-code/shared/orchestrationV2DedupedBodies";
import { createOrchestrationV2TurnItemVisibility } from "@coop-code/shared/orchestrationV2Timeline";
import * as DateTime from "effect/DateTime";

export type ApplyOrchestrationV2ProjectionEventOptions = {
  readonly partialTimeline?: boolean;
  readonly latestLocalTurnOrdinal?: number | null;
};

export type ApplyOrchestrationV2ProjectionEventsOptions =
  ApplyOrchestrationV2ProjectionEventOptions & {
    readonly onLatestLocalTurnOrdinal?: (ordinal: number) => void;
  };

// Only this exact pair differs at one index. Both keys are weak so hints
// neither retain streaming history nor apply to replacement snapshots.
const arrayReplacements = new WeakMap<
  ReadonlyArray<unknown>,
  WeakMap<ReadonlyArray<unknown>, number>
>();

export function getProjectionArrayReplacementIndex(
  previous: ReadonlyArray<unknown>,
  next: ReadonlyArray<unknown>,
): number | undefined {
  return arrayReplacements.get(previous)?.get(next);
}

export function recordProjectionArrayReplacement(
  previous: ReadonlyArray<unknown>,
  next: ReadonlyArray<unknown>,
  index: number,
): void {
  let replacements = arrayReplacements.get(previous);
  if (replacements === undefined) {
    replacements = new WeakMap();
    arrayReplacements.set(previous, replacements);
  }
  replacements.set(next, index);
}

function findLastEntityIndex<T extends { readonly id: unknown }>(
  items: ReadonlyArray<T>,
  id: unknown,
): number {
  for (let i = items.length - 1; i >= 0; i -= 1) {
    if (items[i]!.id === id) return i;
  }
  return -1;
}

function findRunFromTail(
  runs: OrchestrationV2ThreadProjection["runs"],
  runId: OrchestrationV2Run["id"],
): OrchestrationV2Run | undefined {
  for (let i = runs.length - 1; i >= 0; i -= 1) {
    const candidate = runs[i]!;
    if (candidate.id === runId) return candidate;
  }
  return undefined;
}

type CompactionItem = Extract<OrchestrationV2TurnItem, { type: "compaction" }>;

function completedCompaction(
  draft: MutableProjection,
  item: OrchestrationV2TurnItem | undefined,
): item is CompactionItem {
  return (
    item?.type === "compaction" &&
    item.status === "completed" &&
    (item.runId === null || findRunFromTail(draft.runs, item.runId)?.status !== "rolled_back")
  );
}

function updateCompactions(draft: MutableProjection, delta: number, refreshLatest: boolean) {
  const base = draft.telemetry ?? EMPTY_THREAD_TELEMETRY;
  let latestCompaction = base.latestCompaction;
  if (refreshLatest) {
    let latest: CompactionItem | undefined;
    const rolledBack = new Set(
      draft.runs.filter((run) => run.status === "rolled_back").map((run) => run.id),
    );
    for (const item of draft.turnItems) {
      if (
        item.type !== "compaction" ||
        item.status !== "completed" ||
        (item.runId !== null && rolledBack.has(item.runId))
      )
        continue;
      if (
        !latest ||
        item.ordinal > latest.ordinal ||
        (item.ordinal === latest.ordinal &&
          DateTime.toEpochMillis(item.updatedAt) > DateTime.toEpochMillis(latest.updatedAt))
      ) {
        latest = item;
      }
    }
    latestCompaction = latest && {
      itemId: latest.id,
      runId: latest.runId,
      providerTurnId: latest.providerTurnId,
      trigger: latest.trigger,
      beforeTokenCount: latest.beforeTokenCount,
      afterTokenCount: latest.afterTokenCount,
      completedAt: latest.completedAt,
    };
  }
  draft.telemetry = {
    ...base,
    compactionCount: Math.max(0, toNonNegativeInt(base.compactionCount) + delta),
    latestCompaction,
  };
}

function isVisibilityAffectingRunStatus(status: OrchestrationV2Run["status"]): boolean {
  return status === "rolled_back" || status === "queued" || status === "cancelled";
}

// A deduped item repeats a record the stream just sent, so search newest first.
function latestBodies(projection: OrchestrationV2ThreadProjection): DedupedBodySource {
  return {
    messageText: (id) => projection.messages.findLast((message) => message.id === id)?.text,
    checkpointFiles: (id) =>
      projection.checkpoints.findLast((checkpoint) => checkpoint.id === id)?.files,
    subagent: (id) => projection.subagents.findLast((subagent) => subagent.id === id),
  };
}

function removeVisibleItem(
  rows: OrchestrationV2ThreadProjection["visibleTurnItems"],
  sourceItemId: OrchestrationV2TurnItem["id"],
): OrchestrationV2ThreadProjection["visibleTurnItems"] {
  let index = rows.length - 1;
  while (index >= 0 && rows[index]!.sourceItemId !== sourceItemId) index -= 1;
  if (index === -1) return rows;
  const next = new Array<(typeof rows)[number]>(rows.length - 1);
  for (let i = 0; i < index; i += 1) {
    const row = rows[i]!;
    next[i] = row.position === i ? row : { ...row, position: i };
  }
  for (let i = index + 1; i < rows.length; i += 1) {
    const row = rows[i]!;
    const position = i - 1;
    next[position] = row.position === position ? row : { ...row, position };
  }
  return next;
}

function renumberVisibleItems(
  rows: OrchestrationV2ThreadProjection["visibleTurnItems"],
): OrchestrationV2ThreadProjection["visibleTurnItems"] {
  let firstMismatch = -1;
  for (let i = 0; i < rows.length; i += 1) {
    if (rows[i]!.position !== i) {
      firstMismatch = i;
      break;
    }
  }
  if (firstMismatch === -1) return rows;
  const next = rows.slice();
  for (let i = firstMismatch; i < next.length; i += 1) {
    const row = next[i]!;
    if (row.position !== i) next[i] = { ...row, position: i };
  }
  return next;
}

function shouldShowLocalTurnItem(
  projection: OrchestrationV2ThreadProjection,
  item: OrchestrationV2TurnItem,
): boolean {
  if (item.runId !== null) {
    const run = findRunFromTail(projection.runs, item.runId);
    if (run !== undefined) {
      if (run.status === "rolled_back") return false;
      if (
        item.type === "user_message" &&
        item.inputIntent === "queued_turn" &&
        (run.status === "queued" || run.status === "cancelled")
      ) {
        return false;
      }
    }
  }
  if (item.type !== "run_interrupt_result" || item.runId === null || item.nodeId === null) {
    return true;
  }
  const attempts = projection.attempts;
  let isSuperseded = false;
  for (let i = attempts.length - 1; i >= 0; i -= 1) {
    const attempt = attempts[i]!;
    if (
      attempt.runId === item.runId &&
      attempt.rootNodeId === item.nodeId &&
      attempt.status === "superseded"
    ) {
      isSuperseded = true;
      break;
    }
  }
  if (!isSuperseded) return true;
  const items = projection.turnItems;
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const candidate = items[i]!;
    if (candidate.type === "run_interrupt_request" && candidate.runId === item.runId) {
      return true;
    }
  }
  return false;
}

function activeVisibleTurnItems(
  projection: OrchestrationV2ThreadProjection,
): OrchestrationV2ThreadProjection["visibleTurnItems"] {
  const rows = projection.visibleTurnItems;
  const isVisible = createOrchestrationV2TurnItemVisibility({
    runs: projection.runs,
    attempts: projection.attempts,
    items: projection.turnItems,
  });
  let next: Array<(typeof rows)[number]> | null = null;
  for (let index = 0; index < rows.length; index += 1) {
    const row = rows[index]!;
    const keep = row.visibility !== "local" || isVisible(row.item);
    if (!keep) {
      next ??= rows.slice(0, index);
      continue;
    }
    next?.push(row);
  }
  return next === null ? rows : renumberVisibleItems(next);
}

function oldestLocalTurnOrdinal(
  rows: OrchestrationV2ThreadProjection["visibleTurnItems"],
): number | null {
  let oldest: number | null = null;
  for (const row of rows) {
    if (row.visibility !== "local") continue;
    if (oldest === null || row.item.ordinal < oldest) {
      oldest = row.item.ordinal;
    }
  }
  return oldest;
}

const UNFINISHED_RUN_STATUSES: ReadonlySet<OrchestrationV2Run["status"]> = new Set([
  "preparing",
  "queued",
  "starting",
  "running",
  "waiting",
]);

function shouldDropMissingPartialTurnItem(
  projection: OrchestrationV2ThreadProjection,
  item: OrchestrationV2TurnItem,
  latestLocalTurnOrdinal: number | null | undefined,
): boolean {
  const rows = projection.visibleTurnItems;
  for (let i = rows.length - 1; i >= 0; i -= 1) {
    if (rows[i]!.sourceItemId === item.id) return false;
  }
  if (item.type === "compaction") {
    return false;
  }
  if (item.runId === null) {
    return isBelowPartialWindow(projection, item, latestLocalTurnOrdinal);
  }
  // A queued run keeps the ordinal it got when queued, so a steer sent later
  // can raise the watermark past it. Items of a run that has not finished are
  // new, not unloaded history: the first lands while the run is still queued,
  // and a bounded window can start after the ones before it.
  const run = findRunFromTail(projection.runs, item.runId);
  if (run !== undefined && UNFINISHED_RUN_STATUSES.has(run.status)) {
    return false;
  }
  for (let i = rows.length - 1; i >= 0; i -= 1) {
    const row = rows[i]!;
    if (
      row.visibility === "local" &&
      row.item.runId === item.runId &&
      row.item.ordinal <= item.ordinal
    ) {
      return false;
    }
  }
  return isBelowPartialWindow(projection, item, latestLocalTurnOrdinal);
}

function isBelowPartialWindow(
  projection: OrchestrationV2ThreadProjection,
  item: OrchestrationV2TurnItem,
  latestLocalTurnOrdinal: number | null | undefined,
): boolean {
  if (
    latestLocalTurnOrdinal !== null &&
    latestLocalTurnOrdinal !== undefined &&
    item.ordinal <= latestLocalTurnOrdinal
  ) {
    return true;
  }
  const oldest = oldestLocalTurnOrdinal(projection.visibleTurnItems);
  return oldest !== null && item.ordinal < oldest;
}

type MutableProjection = {
  -readonly [K in keyof OrchestrationV2ThreadProjection]: OrchestrationV2ThreadProjection[K];
};

type ProjectionArrayField = {
  [
    K in keyof OrchestrationV2ThreadProjection
  ]-?: OrchestrationV2ThreadProjection[K] extends ReadonlyArray<unknown> ? K : never;
}[keyof OrchestrationV2ThreadProjection];

const EMPTY_THREAD_TELEMETRY: OrchestrationV2ThreadTelemetry = {
  turnCount: 0,
  stepCount: 0,
  totalInputTokens: 0,
  totalCachedInputTokens: 0,
  totalOutputTokens: 0,
  totalOutputDurationMs: 0,
  timedOutputTokens: 0,
  compactionCount: 0,
  subagentInputTokens: 0,
  subagentCachedInputTokens: 0,
  subagentOutputTokens: 0,
  subagentCount: 0,
};

function isActiveTelemetryStatus(status: string): boolean {
  return (
    status === "idle" ||
    status === "pending" ||
    status === "starting" ||
    status === "running" ||
    status === "waiting"
  );
}

function toNonNegativeInt(value: number | null | undefined): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? Math.floor(value) : 0;
}

function providerTurnTelemetryUsage(turn: OrchestrationV2ProviderTurn) {
  const source =
    turn.turnTokenUsage?.outputTokens !== undefined ? turn.turnTokenUsage : turn.tokenUsage;
  const outputTokens = toNonNegativeInt(source?.outputTokens);
  const rawDurationMs = toNonNegativeInt(source?.outputDurationMs);
  const outputDurationMs = outputTokens > 0 ? rawDurationMs : 0;
  const timedOutputTokens = outputTokens > 0 && outputDurationMs > 0 ? outputTokens : 0;
  return {
    inputTokens: toNonNegativeInt(source?.inputTokens),
    cachedInputTokens: toNonNegativeInt(source?.cachedInputTokens),
    outputTokens,
    outputDurationMs,
    timedOutputTokens,
  };
}

type ProjectionEvent = Extract<OrchestrationV2ThreadStreamItem, { kind: "event" }>["event"];
type ProjectedTurn = OrchestrationV2ThreadProjection["providerTurns"][number];

function settledCost(
  base: OrchestrationV2ThreadTelemetry,
  turns: readonly ProjectedTurn[],
  prev: ProjectedTurn | undefined,
  next: ProjectedTurn,
) {
  if (!next.usageEstimate || base.subagentInputTokens || base.subagentOutputTokens)
    return undefined;
  if (base.turnCount === 0 && !prev) return next.usageEstimate;
  if (
    base.estimatedCostUsd !== undefined &&
    base.cacheSavingsUsd !== undefined &&
    (!prev || prev.usageEstimate)
  ) {
    const estimatedCostUsd =
      base.estimatedCostUsd +
      (next.usageEstimate.estimatedCostUsd - (prev?.usageEstimate?.estimatedCostUsd ?? 0));
    const cacheSavingsUsd =
      base.cacheSavingsUsd +
      (next.usageEstimate.cacheSavingsUsd - (prev?.usageEstimate?.cacheSavingsUsd ?? 0));
    return Number.isFinite(estimatedCostUsd) &&
      estimatedCostUsd >= 0 &&
      Number.isFinite(cacheSavingsUsd)
      ? { estimatedCostUsd, cacheSavingsUsd }
      : undefined;
  }
  // Late usage can complete a previously unpriced turn. A partial window cannot prove the total.
  if (!prev || prev.usageEstimate || turns.length < base.turnCount) return undefined;
  let estimatedCostUsd = 0;
  let cacheSavingsUsd = 0;
  let count = 0;
  for (const turn of turns) {
    if (isActiveTelemetryStatus(turn.status)) continue;
    if (!turn.usageEstimate) return undefined;
    estimatedCostUsd += turn.usageEstimate.estimatedCostUsd;
    cacheSavingsUsd += turn.usageEstimate.cacheSavingsUsd;
    count++;
  }
  return count === base.turnCount &&
    Number.isFinite(estimatedCostUsd) &&
    Number.isFinite(cacheSavingsUsd)
    ? { estimatedCostUsd, cacheSavingsUsd }
    : undefined;
}

type ProjectionElement<K extends ProjectionArrayField> =
  OrchestrationV2ThreadProjection[K] extends ReadonlyArray<infer T> ? T : never;

const OWNED_RUNS = 1 << 0;
const OWNED_ATTEMPTS = 1 << 1;
const OWNED_NODES = 1 << 2;
const OWNED_SUBAGENTS = 1 << 3;
const OWNED_PROVIDER_SESSIONS = 1 << 4;
const OWNED_PROVIDER_THREADS = 1 << 5;
const OWNED_PROVIDER_TURNS = 1 << 6;
const OWNED_RUNTIME_REQUESTS = 1 << 7;
const OWNED_MESSAGES = 1 << 8;
const OWNED_PLANS = 1 << 9;
const OWNED_TURN_ITEMS = 1 << 10;
const OWNED_VISIBLE_TURN_ITEMS = 1 << 11;
const OWNED_CHECKPOINT_SCOPES = 1 << 12;
const OWNED_CHECKPOINTS = 1 << 13;
const OWNED_CONTEXT_HANDOFFS = 1 << 14;
const OWNED_CONTEXT_TRANSFERS = 1 << 15;

interface ProjectionBatch {
  draft: MutableProjection;
  owned: number;
  turnItemsReplacedIndex: number;
  visibleReplacedIndex: number;
  latestLocalTurnOrdinal: number | null;
  watermarkChanged: boolean;
}

function ensureOwnedArray<K extends ProjectionArrayField>(
  batch: ProjectionBatch,
  bit: number,
  field: K,
): Array<ProjectionElement<K>> {
  if ((batch.owned & bit) !== 0) {
    return batch.draft[field] as Array<ProjectionElement<K>>;
  }
  const copy = batch.draft[field].slice() as Array<ProjectionElement<K>>;
  batch.draft[field] = copy as MutableProjection[K];
  batch.owned |= bit;
  return copy;
}

function upsertEntityInDraft<
  K extends ProjectionArrayField,
  T extends ProjectionElement<K> & { readonly id: unknown },
>(batch: ProjectionBatch, bit: number, field: K, item: T, knownIndex?: number): void {
  const items = batch.draft[field] as ReadonlyArray<T>;
  const index = knownIndex ?? findLastEntityIndex(items, item.id);
  if (index === -1) {
    ensureOwnedArray(batch, bit, field).push(item);
    return;
  }
  if (items[index] === item) return;
  ensureOwnedArray(batch, bit, field)[index] = item;
}

function upsertVisibleTurnItemInDraft(
  batch: ProjectionBatch,
  item: OrchestrationV2TurnItem,
  partialTimeline: boolean,
  latestLocalTurnOrdinal: number | null | undefined,
): void {
  const rows = batch.draft.visibleTurnItems;
  // Streamed updates land on the newest rows. Item ids are unique, so the
  // search can start there.
  let index = rows.length - 1;
  while (index >= 0 && rows[index]!.sourceItemId !== item.id) index -= 1;
  const next = {
    position: 0,
    visibility: "local" as const,
    sourceThreadId: item.threadId,
    sourceItemId: item.id,
    item,
  };
  const previous = index === -1 ? undefined : rows[index]!;
  if (
    previous !== undefined &&
    previous.visibility === next.visibility &&
    previous.sourceThreadId === next.sourceThreadId
  ) {
    if (previous.item === item) return;
    if (previous.item.ordinal === item.ordinal) {
      const ownedRows = ensureOwnedArray(batch, OWNED_VISIBLE_TURN_ITEMS, "visibleTurnItems");
      ownedRows[index] = { ...next, position: previous.position };
      batch.visibleReplacedIndex =
        batch.visibleReplacedIndex === -1 || batch.visibleReplacedIndex === index ? index : -2;
      return;
    }
  }
  if (
    index === -1 &&
    partialTimeline &&
    shouldDropMissingPartialTurnItem(batch.draft, item, latestLocalTurnOrdinal)
  ) {
    return;
  }
  if (index === -1) {
    let lastLocal: (typeof rows)[number] | undefined;
    for (let i = rows.length - 1; i >= 0; i -= 1) {
      if (rows[i]!.visibility === "local") {
        lastLocal = rows[i]!;
        break;
      }
    }
    if (
      lastLocal === undefined ||
      lastLocal.item.ordinal < item.ordinal ||
      (lastLocal.item.ordinal === item.ordinal &&
        String(lastLocal.item.id).localeCompare(String(item.id)) <= 0)
    ) {
      const ownedRows = ensureOwnedArray(batch, OWNED_VISIBLE_TURN_ITEMS, "visibleTurnItems");
      ownedRows.push({ ...next, position: ownedRows.length });
      batch.visibleReplacedIndex = -2;
      return;
    }
  }
  // The item goes before the first later local row, as if its old row were
  // removed first. Inserts, reorders, and inherited-to-local changes need
  // this ordering pass; replacements above preserve every other row.
  let insertion = rows.length;
  for (let candidate = 0; candidate < rows.length; candidate += 1) {
    const row = rows[candidate]!;
    if (
      candidate !== index &&
      row.visibility === "local" &&
      (row.item.ordinal > item.ordinal ||
        (row.item.ordinal === item.ordinal &&
          String(row.item.id).localeCompare(String(item.id)) > 0))
    ) {
      insertion = candidate;
      break;
    }
  }
  const updated: Array<(typeof rows)[number]> = [];
  for (let source = 0; source < rows.length; source += 1) {
    if (source === insertion) updated.push(next);
    if (source !== index) updated.push(rows[source]!);
  }
  if (insertion === rows.length) updated.push(next);
  const renumberStart = index === -1 ? insertion : Math.min(insertion, index);
  for (let position = renumberStart; position < updated.length; position += 1) {
    const row = updated[position]!;
    if (row.position !== position) updated[position] = { ...row, position };
  }
  batch.draft.visibleTurnItems = updated;
  batch.owned |= OWNED_VISIBLE_TURN_ITEMS;
  batch.visibleReplacedIndex = -2;
}

// A user item retained for a queued run stays hidden until the run leaves the
// queue, and its update can arrive before or after that run update. Items in
// `turnItems` were loaded or streamed, so they skip the partial-window check;
// items never received stay absent.
function restoreQueuedUserItemsInDraft(
  batch: ProjectionBatch,
  runId: OrchestrationV2Run["id"],
): void {
  let isVisible: ReturnType<typeof createOrchestrationV2TurnItemVisibility> | undefined;
  for (const item of batch.draft.turnItems) {
    if (item.runId !== runId || item.type !== "user_message" || item.inputIntent !== "queued_turn")
      continue;
    isVisible ??= createOrchestrationV2TurnItemVisibility({
      runs: batch.draft.runs,
      attempts: batch.draft.attempts,
      items: batch.draft.turnItems,
    });
    if (!isVisible(item)) continue;
    upsertVisibleTurnItemInDraft(batch, item, false, null);
  }
}

function createProjectionBatch(
  projection: OrchestrationV2ThreadProjection,
  latestLocalTurnOrdinal: number | null,
): ProjectionBatch {
  return {
    draft: { ...projection },
    owned: 0,
    turnItemsReplacedIndex: -1,
    visibleReplacedIndex: -1,
    latestLocalTurnOrdinal,
    watermarkChanged: false,
  };
}

function reconcileActiveVisibleTurnItems(batch: ProjectionBatch): void {
  const filtered = activeVisibleTurnItems(batch.draft);
  if (filtered !== batch.draft.visibleTurnItems) {
    batch.draft.visibleTurnItems = filtered;
    batch.owned |= OWNED_VISIBLE_TURN_ITEMS;
    batch.visibleReplacedIndex = -2;
  }
}

function applyEventStep(
  projection: OrchestrationV2ThreadProjection,
  existingBatch: ProjectionBatch | null,
  event: ProjectionEvent,
  partialTimeline: boolean,
  latestLocalTurnOrdinal: number | null | undefined,
): ProjectionBatch | null {
  const current = existingBatch?.draft ?? projection;
  if (event.threadId !== current.thread.id) return existingBatch;

  const ensureBatch = () =>
    existingBatch ?? createProjectionBatch(projection, latestLocalTurnOrdinal ?? null);
  const touch = () => {
    const batch = ensureBatch();
    batch.draft.updatedAt = event.occurredAt;
    return batch;
  };

  switch (event.type) {
    case "thread.pull-request-link-updated": {
      const batch = touch();
      batch.draft.thread = applyThreadPullRequestLinkUpdate(batch.draft.thread, event.payload);
      return batch;
    }
    case "thread.created":
    case "thread.archived":
    case "thread.unarchived":
    case "thread.deleted":
    case "thread.settled":
    case "thread.unsettled":
    case "thread.snoozed":
    case "thread.unsnoozed":
    case "thread.auto-settle-set":
    case "thread.pinned":
    case "thread.unpinned":
    case "thread.pin-reordered":
    case "thread.active-reordered":
    case "thread.metadata-updated":
    case "thread.pull-request-synced":
    case "thread.issue-synced":
    case "thread.runtime-mode-updated":
    case "thread.interaction-mode-updated":
    case "thread.model-selection-updated":
    case "thread.provider-switched":
    case "thread.guest-share-updated": {
      const batch = touch();
      batch.draft.thread = event.payload;
      return batch;
    }
    // Visited tracking and tags are not activity: skip the updatedAt bump.
    case "thread.visited":
    case "thread.tags-updated":
    case "thread.marked-unread": {
      const batch = ensureBatch();
      batch.draft.thread = event.payload;
      return batch;
    }
    case "thread.visit-recorded": {
      const batch = ensureBatch();
      batch.draft.thread = applyOrchestrationV2ThreadVisit(batch.draft.thread, event.payload);
      return batch;
    }
    case "run.created":
    case "run.updated": {
      const batch = touch();
      const index = findLastEntityIndex(batch.draft.runs, event.payload.id);
      const previousRun = index === -1 ? undefined : batch.draft.runs[index];
      upsertEntityInDraft(batch, OWNED_RUNS, "runs", event.payload, index);
      const previousStatus = previousRun?.status;
      const nextStatus = event.payload.status;
      if ((previousStatus === "rolled_back") !== (nextStatus === "rolled_back")) {
        let delta = 0;
        for (const item of batch.draft.turnItems) {
          if (
            item.runId === event.payload.id &&
            item.type === "compaction" &&
            item.status === "completed"
          )
            delta++;
        }
        const wasLatest = batch.draft.telemetry?.latestCompaction?.runId === event.payload.id;
        const rollback = nextStatus === "rolled_back";
        const countDelta = rollback ? -(delta || (wasLatest ? 1 : 0)) : delta;
        if (delta || wasLatest) updateCompactions(batch.draft, countDelta, !rollback || wasLatest);
      }
      if (
        previousStatus !== nextStatus &&
        (isVisibilityAffectingRunStatus(nextStatus) ||
          (previousStatus !== undefined && isVisibilityAffectingRunStatus(previousStatus)))
      ) {
        reconcileActiveVisibleTurnItems(batch);
      }
      if (previousStatus === "queued" && nextStatus !== "queued") {
        restoreQueuedUserItemsInDraft(batch, event.payload.id);
      }
      return batch;
    }
    case "run.background-work-cancelled": {
      const batch = touch();
      const runs = batch.draft.runs;
      for (let i = 0; i < runs.length; i += 1) {
        const run = runs[i]!;
        if (run.id === event.payload.runId) {
          ensureOwnedArray(batch, OWNED_RUNS, "runs")[i] = {
            ...run,
            restartCancelledBackgroundWork: event.payload.restartCancelledBackgroundWork,
          };
        }
      }
      return batch;
    }
    case "run-attempt.created":
    case "run-attempt.updated": {
      const batch = touch();
      const index = findLastEntityIndex(batch.draft.attempts, event.payload.id);
      const previousAttempt = index === -1 ? undefined : batch.draft.attempts[index];
      upsertEntityInDraft(batch, OWNED_ATTEMPTS, "attempts", event.payload, index);
      const visibilityChanged =
        event.payload.status === "superseded"
          ? previousAttempt?.status !== "superseded" ||
            previousAttempt.runId !== event.payload.runId ||
            previousAttempt.rootNodeId !== event.payload.rootNodeId
          : previousAttempt?.status === "superseded";
      if (visibilityChanged) {
        reconcileActiveVisibleTurnItems(batch);
      }
      return batch;
    }
    case "node.updated": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_NODES, "nodes", event.payload);
      return batch;
    }
    case "subagent.updated": {
      const batch = touch();
      const index = findLastEntityIndex(batch.draft.subagents, event.payload.id);
      const restored = restoreSubagentBodies(
        event.payload,
        index === -1 ? undefined : batch.draft.subagents[index],
      );
      upsertEntityInDraft(batch, OWNED_SUBAGENTS, "subagents", restored, index);
      return batch;
    }
    case "provider-session.attached":
    case "provider-session.updated": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_PROVIDER_SESSIONS, "providerSessions", event.payload);
      return batch;
    }
    case "provider-session.detached": {
      const batch = touch();
      const filtered = batch.draft.providerSessions.filter(
        (session) => session.id !== event.payload.providerSessionId,
      );
      if (filtered.length !== batch.draft.providerSessions.length) {
        batch.draft.providerSessions = filtered;
        batch.owned |= OWNED_PROVIDER_SESSIONS;
      }
      return batch;
    }
    case "provider-thread.updated": {
      const batch = touch();
      if (
        event.payload.appThreadId === batch.draft.thread.id &&
        !isQueuedProviderThreadPlaceholder(event.payload)
      ) {
        batch.draft.thread = { ...batch.draft.thread, activeProviderThreadId: event.payload.id };
      }
      upsertEntityInDraft(batch, OWNED_PROVIDER_THREADS, "providerThreads", event.payload);
      return batch;
    }
    case "provider-turn.updated": {
      const batch = touch();
      const index = findLastEntityIndex(batch.draft.providerTurns, event.payload.id);
      const prev = index === -1 ? undefined : batch.draft.providerTurns[index];
      const tokenUsage = event.payload.tokenUsage ?? prev?.tokenUsage;
      const turnTokenUsage = event.payload.turnTokenUsage ?? prev?.turnTokenUsage;
      const next: ProjectedTurn = {
        ...event.payload,
        ...(tokenUsage === undefined ? {} : { tokenUsage }),
        ...(turnTokenUsage === undefined ? {} : { turnTokenUsage }),
      };
      upsertEntityInDraft(batch, OWNED_PROVIDER_TURNS, "providerTurns", next, index);
      const prevFinished = prev !== undefined && !isActiveTelemetryStatus(prev.status);
      const nextFinished = !isActiveTelemetryStatus(next.status);
      if (prevFinished || nextFinished) {
        const base = batch.draft.telemetry ?? EMPTY_THREAD_TELEMETRY;
        const cost = nextFinished
          ? settledCost(base, batch.draft.providerTurns, prevFinished ? prev : undefined, next)
          : undefined;
        const { estimatedCostUsd: _cost, cacheSavingsUsd: _savings, ...unpriced } = base;
        batch.draft.telemetry = cost ? { ...unpriced, ...cost } : unpriced;
      }
      if (nextFinished) {
        const other = next.turnTokenUsage?.otherUsage;
        const previousOther = prevFinished ? prev.turnTokenUsage?.otherUsage : undefined;
        // Match thread_telemetry.sql: app-owned child turns are already counted separately.
        if (
          (other || previousOther) &&
          batch.draft.thread.lineage?.relationshipToParent !== "subagent" &&
          !batch.draft.subagents.some(
            (agent) =>
              agent.parentNodeId === next.nodeId &&
              agent.origin === "app_owned" &&
              agent.childThreadId !== null,
          )
        ) {
          const totals = batch.draft.telemetry ?? EMPTY_THREAD_TELEMETRY;
          batch.draft.telemetry = {
            ...totals,
            subagentInputTokens: Math.max(
              0,
              (totals.subagentInputTokens ?? 0) +
                toNonNegativeInt(other?.inputTokens) -
                toNonNegativeInt(previousOther?.inputTokens),
            ),
            subagentOutputTokens: Math.max(
              0,
              (totals.subagentOutputTokens ?? 0) +
                toNonNegativeInt(other?.outputTokens) -
                toNonNegativeInt(previousOther?.outputTokens),
            ),
          };
        }
        const base = batch.draft.telemetry ?? EMPTY_THREAD_TELEMETRY;
        const nextUsage = providerTurnTelemetryUsage(next);
        if (!prevFinished) {
          let turnSteps = 0;
          for (const item of batch.draft.turnItems) {
            if (item.type !== "user_message" && item.providerTurnId === next.id) {
              turnSteps += 1;
            }
          }
          batch.draft.telemetry = {
            ...base,
            turnCount: base.turnCount + 1,
            stepCount: base.stepCount + turnSteps,
            totalInputTokens: base.totalInputTokens + nextUsage.inputTokens,
            totalCachedInputTokens: base.totalCachedInputTokens + nextUsage.cachedInputTokens,
            totalOutputTokens: base.totalOutputTokens + nextUsage.outputTokens,
            totalOutputDurationMs: base.totalOutputDurationMs + nextUsage.outputDurationMs,
            timedOutputTokens:
              toNonNegativeInt(base.timedOutputTokens) + nextUsage.timedOutputTokens,
          };
        } else {
          const prevUsage = providerTurnTelemetryUsage(prev);
          const dInput = nextUsage.inputTokens - prevUsage.inputTokens;
          const dCached = nextUsage.cachedInputTokens - prevUsage.cachedInputTokens;
          const dOutput = nextUsage.outputTokens - prevUsage.outputTokens;
          const dDuration = nextUsage.outputDurationMs - prevUsage.outputDurationMs;
          const dTimedOutput = nextUsage.timedOutputTokens - prevUsage.timedOutputTokens;
          if (
            dInput !== 0 ||
            dCached !== 0 ||
            dOutput !== 0 ||
            dDuration !== 0 ||
            dTimedOutput !== 0
          ) {
            batch.draft.telemetry = {
              ...base,
              totalInputTokens: Math.max(0, base.totalInputTokens + dInput),
              totalCachedInputTokens: Math.max(0, base.totalCachedInputTokens + dCached),
              totalOutputTokens: Math.max(0, base.totalOutputTokens + dOutput),
              totalOutputDurationMs: Math.max(0, base.totalOutputDurationMs + dDuration),
              timedOutputTokens: Math.max(
                0,
                toNonNegativeInt(base.timedOutputTokens) + dTimedOutput,
              ),
            };
          }
        }
      }
      return batch;
    }
    case "runtime-request.updated": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_RUNTIME_REQUESTS, "runtimeRequests", event.payload);
      return batch;
    }
    case "message.updated": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_MESSAGES, "messages", event.payload);
      return batch;
    }
    case "plan.updated": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_PLANS, "plans", event.payload);
      return batch;
    }
    case "turn-item.updated": {
      let payload = restoreTurnItemBodies(event.payload, latestBodies(current));
      const itemIndex = findLastEntityIndex(current.turnItems, payload.id);
      const previous = itemIndex === -1 ? undefined : current.turnItems[itemIndex];
      if (previous?.deferredWork !== undefined)
        payload = { ...payload, deferredWork: previous.deferredWork };
      const effectiveWatermark =
        existingBatch?.latestLocalTurnOrdinal ?? latestLocalTurnOrdinal ?? null;
      if (
        partialTimeline &&
        itemIndex === -1 &&
        shouldDropMissingPartialTurnItem(current, payload, effectiveWatermark)
      ) {
        return existingBatch;
      }
      const batch = touch();
      if (itemIndex === -1) {
        ensureOwnedArray(batch, OWNED_TURN_ITEMS, "turnItems").push(payload);
        batch.turnItemsReplacedIndex = -2;
      } else if (batch.draft.turnItems[itemIndex] !== payload) {
        ensureOwnedArray(batch, OWNED_TURN_ITEMS, "turnItems")[itemIndex] = payload;
        batch.turnItemsReplacedIndex =
          batch.turnItemsReplacedIndex === -1 || batch.turnItemsReplacedIndex === itemIndex
            ? itemIndex
            : -2;
      }
      const alreadyRecordedLatestCompaction =
        previous === undefined &&
        payload.type === "compaction" &&
        batch.draft.telemetry?.latestCompaction?.itemId === payload.id;
      if (payload.type !== "user_message" && !alreadyRecordedLatestCompaction) {
        let incrementStep = false;
        if (payload.providerTurnId !== null) {
          if (itemIndex === -1) {
            const turnIndex = findLastEntityIndex(
              batch.draft.providerTurns,
              payload.providerTurnId,
            );
            if (
              turnIndex !== -1 &&
              !isActiveTelemetryStatus(batch.draft.providerTurns[turnIndex]!.status)
            ) {
              incrementStep = true;
            }
          }
        } else {
          const prevFinished = previous !== undefined && !isActiveTelemetryStatus(previous.status);
          const nextFinished = !isActiveTelemetryStatus(payload.status);
          if (!prevFinished && nextFinished) {
            incrementStep = true;
          }
        }
        if (incrementStep) {
          const base = batch.draft.telemetry ?? EMPTY_THREAD_TELEMETRY;
          batch.draft.telemetry = { ...base, stepCount: base.stepCount + 1 };
        }
      }
      if (payload.type === "compaction" || previous?.type === "compaction") {
        const wasCompletedCompaction =
          completedCompaction(batch.draft, previous) || alreadyRecordedLatestCompaction;
        const isCompletedCompaction = completedCompaction(batch.draft, payload);
        if (wasCompletedCompaction || isCompletedCompaction) {
          updateCompactions(
            batch.draft,
            Number(isCompletedCompaction) - Number(wasCompletedCompaction),
            isCompletedCompaction || batch.draft.telemetry?.latestCompaction?.itemId === payload.id,
          );
        }
      }
      // Only interrupt requests can change another item's visibility.
      if (payload.type === "run_interrupt_request" || previous?.type === "run_interrupt_request") {
        reconcileActiveVisibleTurnItems(batch);
      }
      if (shouldShowLocalTurnItem(batch.draft, payload)) {
        upsertVisibleTurnItemInDraft(batch, payload, partialTimeline, effectiveWatermark);
      } else {
        const removed = removeVisibleItem(batch.draft.visibleTurnItems, payload.id);
        if (removed !== batch.draft.visibleTurnItems) {
          batch.draft.visibleTurnItems = removed;
          batch.owned |= OWNED_VISIBLE_TURN_ITEMS;
          batch.visibleReplacedIndex = -2;
        }
      }
      if (
        partialTimeline &&
        (effectiveWatermark === null || payload.ordinal > effectiveWatermark)
      ) {
        batch.latestLocalTurnOrdinal = payload.ordinal;
        batch.watermarkChanged = true;
      }
      return batch;
    }
    case "checkpoint-scope.created": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_CHECKPOINT_SCOPES, "checkpointScopes", event.payload);
      return batch;
    }
    case "checkpoint.captured": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_CHECKPOINTS, "checkpoints", event.payload);
      return batch;
    }
    case "checkpoint.rollback-requested":
      return touch();
    case "context-handoff.updated": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_CONTEXT_HANDOFFS, "contextHandoffs", event.payload);
      return batch;
    }
    case "context-transfer.created":
    case "context-transfer.updated": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_CONTEXT_TRANSFERS, "contextTransfers", event.payload);
      return batch;
    }
  }
}

function finalizeProjectionBatch(
  projection: OrchestrationV2ThreadProjection,
  batch: ProjectionBatch | null,
  onLatestLocalTurnOrdinal?: (ordinal: number) => void,
): OrchestrationV2ThreadProjection {
  if (batch === null) return projection;
  if (batch.turnItemsReplacedIndex >= 0 && batch.draft.turnItems !== projection.turnItems) {
    recordProjectionArrayReplacement(
      projection.turnItems,
      batch.draft.turnItems,
      batch.turnItemsReplacedIndex,
    );
  }
  if (
    batch.visibleReplacedIndex >= 0 &&
    batch.draft.visibleTurnItems !== projection.visibleTurnItems
  ) {
    recordProjectionArrayReplacement(
      projection.visibleTurnItems,
      batch.draft.visibleTurnItems,
      batch.visibleReplacedIndex,
    );
  }
  if (batch.watermarkChanged && batch.latestLocalTurnOrdinal !== null) {
    onLatestLocalTurnOrdinal?.(batch.latestLocalTurnOrdinal);
  }
  return batch.draft;
}

export function applyOrchestrationV2ProjectionEvent(
  projection: OrchestrationV2ThreadProjection | null,
  event: ProjectionEvent,
  options?: ApplyOrchestrationV2ProjectionEventOptions,
): OrchestrationV2ThreadProjection | null {
  if (projection === null) return null;
  const batch = applyEventStep(
    projection,
    null,
    event,
    options?.partialTimeline === true,
    options?.latestLocalTurnOrdinal,
  );
  return finalizeProjectionBatch(projection, batch);
}

export function applyOrchestrationV2ProjectionEvents(
  projection: OrchestrationV2ThreadProjection | null,
  events: ReadonlyArray<ProjectionEvent>,
  options?: ApplyOrchestrationV2ProjectionEventsOptions,
): OrchestrationV2ThreadProjection | null {
  if (projection === null || events.length === 0) return projection;
  const partialTimeline = options?.partialTimeline === true;
  const initialWatermark = options?.latestLocalTurnOrdinal;
  let batch: ProjectionBatch | null = null;
  for (let i = 0; i < events.length; i += 1) {
    batch = applyEventStep(projection, batch, events[i]!, partialTimeline, initialWatermark);
  }
  return finalizeProjectionBatch(projection, batch, options?.onLatestLocalTurnOrdinal);
}
