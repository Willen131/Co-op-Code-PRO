import {
  EMPTY_THREAD_TELEMETRY,
  completedCompaction,
  updateCompactions,
  findLastEntityIndex,
  findRunFromTail,
  isCountedStepItem,
  timingMs,
  updateRunRollbackTelemetry,
  updateTurnTelemetry,
  type ProjectedTurn,
} from "./threadTelemetry.ts";
import { applyThreadPullRequestLinkUpdate } from "../threadPullRequests.ts";
import {
  applyOrchestrationV2ThreadVisit,
  isQueuedProviderThreadPlaceholder,
} from "@coop-code/contracts";
import type {
  OrchestrationV2ProviderThread,
  OrchestrationV2Run,
  OrchestrationV2ThreadProjection,
  OrchestrationV2ThreadStreamItem,
  OrchestrationV2TurnItem,
} from "@coop-code/contracts";
import {
  restoreSubagentBodies,
  restoreTurnItemBodies,
  type DedupedBodySource,
} from "@coop-code/shared/orchestrationV2DedupedBodies";
import { createOrchestrationV2TurnItemVisibility } from "@coop-code/shared/orchestrationV2Timeline";

export { canUseMainAgentSnapshot, providerTurnTelemetryUsage } from "./threadTelemetry.ts";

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

type ItemId = OrchestrationV2TurnItem["id"];
type TimelineIndexes = {
  turnItems?: Map<ItemId, number>;
  visibleTurnItems?: Map<ItemId, number>;
};

function findTimelineIndex<T>(
  indexes: TimelineIndexes | undefined,
  field: keyof TimelineIndexes,
  rows: ReadonlyArray<T>,
  id: ItemId,
  readId: (row: T) => ItemId,
): number {
  const cached = indexes?.[field];
  if (cached) return cached.get(id) ?? -1;
  const tail = rows.length - 1;
  if (tail < 0) return -1;
  if (readId(rows[tail]!) === id) return tail;
  if (!indexes) {
    for (let i = tail - 1; i >= 0; i--) {
      if (readId(rows[i]!) === id) return i;
    }
    return -1;
  }
  // Build only on a tail miss. Forward writes retain the last matching row.
  const index = new Map<ItemId, number>();
  for (let i = 0; i <= tail; i++) index.set(readId(rows[i]!), i);
  indexes[field] = index;
  return index.get(id) ?? -1;
}

function findVisibleItemIndex(
  rows: OrchestrationV2ThreadProjection["visibleTurnItems"],
  id: ItemId,
  indexes: TimelineIndexes | undefined,
): number {
  return findTimelineIndex(indexes, "visibleTurnItems", rows, id, (row) => row.sourceItemId);
}

function removeVisibleItem(
  rows: OrchestrationV2ThreadProjection["visibleTurnItems"],
  index: number,
): OrchestrationV2ThreadProjection["visibleTurnItems"] {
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

const WINDOW_SETTING_KEYS: ReadonlySet<string> = new Set([
  "maxTokens",
  "autoCompactThreshold",
  "autoCompactThresholdSource",
  "compactsAutomatically",
]);

function isPositiveFiniteNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value > 0;
}

function asRecord(value: object): Readonly<Record<string, unknown>> {
  return value as Record<string, unknown>;
}

// The server strips its transient compaction marker. During replay a manual
// compaction's terminal usage can precede the matching item's final update.
function isPostCompactionReading(
  draft: Pick<OrchestrationV2ThreadProjection, "turnItems" | "telemetry">,
  runId: ProjectionEvent["runId"],
  estimated: boolean | undefined,
  missingTurnUsage = false,
): boolean {
  if (runId == null || (estimated !== true && !missingTurnUsage)) return false;
  if (draft.telemetry?.latestCompaction?.runId === runId) return true;
  const items = draft.turnItems;
  for (let i = items.length - 1; i >= 0; i -= 1) {
    const item = items[i]!;
    if (
      item.runId === runId &&
      item.type === "compaction" &&
      (item.status === "completed" || (estimated === true && item.status === "running"))
    ) {
      return true;
    }
  }
  return false;
}

function mergeMeterCounters(
  prior: Readonly<Record<string, unknown>>,
  next: Readonly<Record<string, unknown>>,
  compacted: boolean,
): Record<string, unknown> {
  const previousMeasured = isPositiveFiniteNumber(prior.usedTokens) && prior.estimated !== true;
  const incomingUsed = isPositiveFiniteNumber(next.usedTokens);
  const freshContext = incomingUsed && typeof next.model === "string" && next.estimated !== true;
  if (!compacted && previousMeasured && next.estimated === true) {
    return isPositiveFiniteNumber(next.maxTokens)
      ? { ...prior, maxTokens: next.maxTokens }
      : { ...prior };
  }
  const merged: Record<string, unknown> = { ...next };
  if (incomingUsed && merged.estimated === undefined) {
    delete merged.estimated;
  }
  for (const [key, old] of Object.entries(prior)) {
    if (key === "ttftMs" || key === "outputDurationMs") continue;
    if (old === undefined || old === null) continue;
    if (
      ((compacted || freshContext) && !WINDOW_SETTING_KEYS.has(key)) ||
      (key === "estimated" && incomingUsed)
    ) {
      continue;
    }
    const value = merged[key];
    if (value === undefined || value === null || (value === 0 && isPositiveFiniteNumber(old))) {
      merged[key] = old;
    }
  }
  if (!compacted) {
    for (const field of ["otherUsage", "compactionUsage"]) {
      const current = merged[field];
      const previous = prior[field];
      if (!current || !previous || typeof current !== "object" || typeof previous !== "object")
        continue;
      if (current === previous) continue;
      const patch = { ...asRecord(current) };
      for (const key of [
        "inputTokens",
        "outputTokens",
        "cachedInputTokens",
        "cacheCreationTokens",
      ]) {
        const old = asRecord(previous)[key];
        if (patch[key] == null || (patch[key] === 0 && isPositiveFiniteNumber(old))) {
          if (typeof old === "number" && Number.isFinite(old) && old >= 0) patch[key] = old;
        }
      }
      merged[field] = patch;
    }
  }
  return merged;
}

function mergeMeter<T extends object>(
  previous: T,
  incoming: T,
  compacted: boolean,
  scope: "turn" | "thread",
): T {
  const prior = asRecord(previous);
  const next = asRecord(incoming);
  if (prior.model != null && next.model != null && prior.model !== next.model) return incoming;
  const merged = mergeMeterCounters(prior, next, compacted);
  // A context reading can belong to a different turn, even on the same binding.
  // Only one turn can retain its first token time and cumulative output duration.
  const earlier = scope === "turn" && !compacted ? prior : undefined;
  const ttft = timingMs(earlier?.ttftMs, 0) ?? timingMs(next.ttftMs, 0);
  const duration = Math.max(
    timingMs(earlier?.outputDurationMs, 1) ?? 0,
    timingMs(next.outputDurationMs, 1) ?? 0,
  );
  if (ttft === undefined) delete merged.ttftMs;
  else merged.ttftMs = ttft;
  if (duration === 0) delete merged.outputDurationMs;
  else merged.outputDurationMs = duration;
  return merged as T;
}

function mergeOptionalMeter<T extends object>(
  previous: T | undefined,
  incoming: T | undefined,
  compacted: boolean,
): T | undefined {
  if (!incoming) return compacted ? undefined : previous;
  if (!previous) return incoming;
  return mergeMeter(previous, incoming, compacted, "turn");
}

function retainThreadUsage(
  previous: OrchestrationV2ProviderThread | undefined,
  next: OrchestrationV2ProviderThread,
  compacted: boolean,
) {
  const sameNativeThread =
    previous?.nativeThreadRef == null ||
    (next.nativeThreadRef != null &&
      previous.nativeThreadRef.driver === next.nativeThreadRef.driver &&
      previous.nativeThreadRef.nativeId === next.nativeThreadRef.nativeId);
  const rewoundRunOrdinal =
    previous?.lastRunOrdinal != null &&
    (next.lastRunOrdinal == null || next.lastRunOrdinal < previous.lastRunOrdinal);
  const sameBinding =
    previous !== undefined &&
    previous.providerInstanceId === next.providerInstanceId &&
    previous.driver === next.driver &&
    previous.appThreadId === next.appThreadId &&
    sameNativeThread &&
    !rewoundRunOrdinal;
  if (next.contextUsage != null) {
    const prior = sameBinding ? previous.contextUsage : null;
    if (next.postCompactionPending === undefined && !prior) return next;
    const { postCompactionPending: _pending, ...reported } = next;
    return prior
      ? {
          ...reported,
          contextUsage: mergeMeter(
            prior,
            next.contextUsage,
            compacted ||
              next.postCompactionPending === true ||
              previous?.postCompactionPending === true,
            "thread",
          ),
        }
      : reported;
  }
  if (next.postCompactionPending || !sameBinding) return next;
  if (previous.contextUsage != null) return { ...next, contextUsage: previous.contextUsage };
  return previous.postCompactionPending ? { ...next, postCompactionPending: true } : next;
}

type ProjectionEvent = Extract<OrchestrationV2ThreadStreamItem, { kind: "event" }>["event"];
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
  indexes: TimelineIndexes | undefined;
  owned: number;
  messagesReplacedIndex: number;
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

function replaceVisibleRows(
  batch: ProjectionBatch,
  rows: OrchestrationV2ThreadProjection["visibleTurnItems"],
): void {
  if (rows === batch.draft.visibleTurnItems) return;
  batch.draft.visibleTurnItems = rows;
  if (batch.indexes) delete batch.indexes.visibleTurnItems;
  batch.owned |= OWNED_VISIBLE_TURN_ITEMS;
  batch.visibleReplacedIndex = -2;
}

function upsertVisibleTurnItemInDraft(
  batch: ProjectionBatch,
  item: OrchestrationV2TurnItem,
  partialTimeline: boolean,
  latestLocalTurnOrdinal: number | null | undefined,
): void {
  const rows = batch.draft.visibleTurnItems;
  const index = findVisibleItemIndex(rows, item.id, batch.indexes);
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
      batch.indexes?.visibleTurnItems?.set(next.sourceItemId, ownedRows.length);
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
  replaceVisibleRows(batch, updated);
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
  indexes: TimelineIndexes | undefined,
): ProjectionBatch {
  return {
    draft: { ...projection },
    indexes,
    owned: 0,
    messagesReplacedIndex: -1,
    turnItemsReplacedIndex: -1,
    visibleReplacedIndex: -1,
    latestLocalTurnOrdinal,
    watermarkChanged: false,
  };
}

function reconcileActiveVisibleTurnItems(batch: ProjectionBatch): void {
  replaceVisibleRows(batch, activeVisibleTurnItems(batch.draft));
}

function applyEventStep(
  projection: OrchestrationV2ThreadProjection,
  existingBatch: ProjectionBatch | null,
  event: ProjectionEvent,
  partialTimeline: boolean,
  latestLocalTurnOrdinal: number | null | undefined,
  indexes?: TimelineIndexes,
): ProjectionBatch | null {
  const current = existingBatch?.draft ?? projection;
  if (event.threadId !== current.thread.id) return existingBatch;

  const ensureBatch = () =>
    existingBatch ?? createProjectionBatch(projection, latestLocalTurnOrdinal ?? null, indexes);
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
        const rollback = nextStatus === "rolled_back";
        updateRunRollbackTelemetry(batch.draft, event.payload.id, rollback);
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
      const index = findLastEntityIndex(batch.draft.providerThreads, event.payload.id);
      const compacted = isPostCompactionReading(
        batch.draft,
        event.runId,
        event.payload.contextUsage?.estimated,
      );
      const thread = retainThreadUsage(
        batch.draft.providerThreads[index],
        event.payload,
        compacted,
      );
      upsertEntityInDraft(batch, OWNED_PROVIDER_THREADS, "providerThreads", thread, index);
      return batch;
    }
    case "provider-turn.updated": {
      const batch = touch();
      const index = findLastEntityIndex(batch.draft.providerTurns, event.payload.id);
      const prev = index === -1 ? undefined : batch.draft.providerTurns[index];
      const compacted = isPostCompactionReading(
        batch.draft,
        event.runId,
        event.payload.tokenUsage?.estimated,
        prev?.tokenUsage != null && event.payload.tokenUsage == null,
      );
      const prior =
        prev?.model != null && event.payload.model != null && prev.model !== event.payload.model
          ? undefined
          : prev;
      const tokenUsage = mergeOptionalMeter(prior?.tokenUsage, event.payload.tokenUsage, compacted);
      const turnTokenUsage = mergeOptionalMeter(
        prior?.turnTokenUsage,
        event.payload.turnTokenUsage,
        false,
      );
      const next: ProjectedTurn = {
        ...event.payload,
        ...(tokenUsage === undefined ? {} : { tokenUsage }),
        ...(turnTokenUsage === undefined ? {} : { turnTokenUsage }),
      };
      upsertEntityInDraft(batch, OWNED_PROVIDER_TURNS, "providerTurns", next, index);
      updateTurnTelemetry(batch.draft, prev, next);
      return batch;
    }
    case "runtime-request.updated": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_RUNTIME_REQUESTS, "runtimeRequests", event.payload);
      return batch;
    }
    case "message.updated": {
      const batch = touch();
      const messageIndex = findLastEntityIndex(batch.draft.messages, event.payload.id);
      if (messageIndex === -1) {
        ensureOwnedArray(batch, OWNED_MESSAGES, "messages").push(event.payload);
        batch.messagesReplacedIndex = -2;
      } else if (batch.draft.messages[messageIndex] !== event.payload) {
        ensureOwnedArray(batch, OWNED_MESSAGES, "messages")[messageIndex] = event.payload;
        batch.messagesReplacedIndex =
          batch.messagesReplacedIndex === -1 || batch.messagesReplacedIndex === messageIndex
            ? messageIndex
            : -2;
      }
      return batch;
    }
    case "plan.updated": {
      const batch = touch();
      upsertEntityInDraft(batch, OWNED_PLANS, "plans", event.payload);
      return batch;
    }
    case "turn-item.updated": {
      let payload = restoreTurnItemBodies(event.payload, latestBodies(current));
      const itemIndex = findTimelineIndex(
        indexes,
        "turnItems",
        current.turnItems,
        payload.id,
        (item) => item.id,
      );
      const previous = itemIndex === -1 ? undefined : current.turnItems[itemIndex];
      if (previous?.deferredWork !== undefined)
        payload = { ...payload, deferredWork: previous.deferredWork };
      const effectiveWatermark =
        existingBatch?.latestLocalTurnOrdinal ?? latestLocalTurnOrdinal ?? null;
      if (
        partialTimeline &&
        itemIndex === -1 &&
        findVisibleItemIndex(current.visibleTurnItems, payload.id, indexes) === -1 &&
        shouldDropMissingPartialTurnItem(current, payload, effectiveWatermark)
      ) {
        return existingBatch;
      }
      const batch = touch();
      if (itemIndex === -1) {
        indexes?.turnItems?.set(payload.id, current.turnItems.length);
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
      if (
        !alreadyRecordedLatestCompaction &&
        !(
          previous !== undefined &&
          previous.type === payload.type &&
          previous.status === payload.status &&
          previous.runId === payload.runId &&
          previous.providerTurnId === payload.providerTurnId
        )
      ) {
        const stepDelta =
          Number(isCountedStepItem(batch.draft, payload)) -
          Number(previous !== undefined && isCountedStepItem(batch.draft, previous));
        if (stepDelta !== 0 && (stepDelta > 0 || batch.draft.telemetry !== undefined)) {
          const base = batch.draft.telemetry ?? EMPTY_THREAD_TELEMETRY;
          batch.draft.telemetry = { ...base, stepCount: Math.max(0, base.stepCount + stepDelta) };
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
        const rows = batch.draft.visibleTurnItems;
        replaceVisibleRows(
          batch,
          removeVisibleItem(rows, findVisibleItemIndex(rows, payload.id, indexes)),
        );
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
  if (batch.messagesReplacedIndex >= 0 && batch.draft.messages !== projection.messages) {
    recordProjectionArrayReplacement(
      projection.messages,
      batch.draft.messages,
      batch.messagesReplacedIndex,
    );
  }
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
  const indexes: TimelineIndexes | undefined = events.length > 1 ? {} : undefined;
  let batch: ProjectionBatch | null = null;
  for (let i = 0; i < events.length; i += 1) {
    batch = applyEventStep(
      projection,
      batch,
      events[i]!,
      partialTimeline,
      initialWatermark,
      indexes,
    );
  }
  return finalizeProjectionBatch(projection, batch, options?.onLatestLocalTurnOrdinal);
}
