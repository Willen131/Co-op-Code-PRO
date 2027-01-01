import { mFallback, msg } from "gt-i18n";
import type { MFunctionType } from "gt-i18n/types";
import {
  isOrchestrationV2WorkActive,
  ORCHESTRATION_V2_WS_METHODS,
  type EnvironmentId as EnvironmentIdType,
  type OrchestrationV2ThreadDetailSnapshot,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2ThreadStreamItem,
  type OrchestrationV2TurnItem,
  type ThreadId as ThreadIdType,
} from "@coop-code/contracts";
import { boundedSnapshotProjection } from "@coop-code/shared/orchestrationV2BoundedSnapshot";
import { pendingBackgroundTurnItems } from "@coop-code/shared/orchestrationV2PendingBackgroundWork";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Scope from "effect/Scope";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Random from "effect/Random";
import * as Ref from "effect/Ref";
import * as Result from "effect/Result";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import { HttpClient } from "effect/http";
import { Atom } from "effect/reactivity";

import * as RemoteEnvironmentAuthorization from "../authorization/service.ts";
import * as EnvironmentRegistry from "../connection/registry.ts";
import { connectionProjectionPhase } from "../connection/model.ts";
import * as EnvironmentSupervisor from "../connection/supervisor.ts";
import * as ConnectionWakeups from "../connection/wakeups.ts";
import * as Persistence from "../platform/persistence.ts";
import { runCachePersistence } from "./cachePersistence.ts";
import * as ManagedRelay from "../relay/managedRelay.ts";
import {
  isAuthorizationFailure,
  request,
  subscribeDynamic,
  subscriptionRetryDelay,
} from "../rpc/client.ts";
import { parseThreadKey, threadKey } from "./entities.ts";
import {
  buildResumeCursor,
  normalizeEventLogId,
  reconcileReplaySynchronized,
} from "./eventLogReplay.ts";
import { applyOrchestrationV2ProjectionEvents } from "./orchestrationV2Projection.ts";
import { THREAD_SNAPSHOT_IDLE_TTL_MS } from "./threadRetention.ts";
import {
  createThreadResumeIndex,
  type ThreadResumeCache,
  type ThreadResumeSnapshot,
} from "./threadResumes.ts";
export { createThreadResumeIndex } from "./threadResumes.ts";
import { createRuntimeCommand, followStreamInEnvironment } from "./runtime.ts";
import * as ThreadHistoryController from "./threadHistoryController.ts";
import { fetchEnvironmentThreadHistoryPage } from "./threadHistoryHttp.ts";
import {
  applyHistoryPageMeta,
  clearActiveHistoryLoading,
  EMPTY_THREAD_HISTORY_META,
  isActiveHistoryRequestCursor,
  mergeOlderHistoryIntoProjection,
  mergeOlderSubagentsIntoProjection,
  type ThreadHistoryMeta,
} from "./threadHistoryMerge.ts";
import * as ThreadSnapshotLoader from "./threadSnapshotHttp.ts";
import { makeThreadRequestsResolvedAnnouncer } from "./threadRequests.ts";
import {
  EMPTY_ENVIRONMENT_THREAD_STATE,
  type EnvironmentThreadState,
  type EnvironmentThreadStatus,
} from "./threadState.ts";

const THREAD_SUBSCRIPTION_RETRY_DELAY = "250 millis";
const THREAD_DEFECT_RETRY_BASE_MS = 250;
const THREAD_DEFECT_RETRY_MAX_MS = 30_000;
const NORMAL_LOAD_EARLIER_MAX_ITEMS = 500;
const NORMAL_LOAD_EARLIER_MAX_PAGES = 10;

function threadDefectRetryDelayMs(retries: number, random: number): number {
  const clampedRetries = Math.max(0, Math.min(retries, 20));
  const ceiling = Math.min(
    THREAD_DEFECT_RETRY_MAX_MS,
    THREAD_DEFECT_RETRY_BASE_MS * 2 ** clampedRetries,
  );
  const clampedRandom = Math.min(1, Math.max(0, random));
  // Equal jitter in [ceiling / 2, ceiling] spreads reconnects without exceeding the cap.
  return Math.round(ceiling / 2 + (ceiling / 2) * clampedRandom);
}

const threadSyncRetryHandlers = new Map<
  string,
  { readonly owner: object; readonly retry: () => void }
>();

/**
 * Triggers an immediate resubscription for an active thread, canceling any pending backoff delay.
 * @public
 */
export function retryEnvironmentThreadSync(
  environmentId: EnvironmentIdType,
  threadId: ThreadIdType,
): boolean {
  const entry = threadSyncRetryHandlers.get(threadKey({ environmentId, threadId }));
  if (entry === undefined) return false;
  entry.retry();
  return true;
}

function statusWithoutLiveData(
  data: Option.Option<OrchestrationV2ThreadProjection>,
): EnvironmentThreadStatus {
  return Option.isSome(data) ? "cached" : "empty";
}

const THREAD_SYNC_ERROR = msg("Could not synchronize the thread.");
const HISTORY_LOAD_ERROR = msg("Could not load earlier activity.");
const WORK_HISTORY_CHANGED_ERROR = msg("Work history changed. Retry loading it.");
const HISTORY_DID_NOT_ADVANCE_ERROR = msg("History did not advance.");
const WORK_HISTORY_DID_NOT_ADVANCE_ERROR = msg("Work history did not advance.");
const HISTORY_LONG_TURN_PAUSED_NOTICE = msg(
  "Paused while loading a long turn. Load earlier turns again to continue.",
);
const THREAD_ERRORS: ReadonlySet<string> = new Set([
  THREAD_SYNC_ERROR,
  HISTORY_LOAD_ERROR,
  WORK_HISTORY_CHANGED_ERROR,
  HISTORY_DID_NOT_ADVANCE_ERROR,
  WORK_HISTORY_DID_NOT_ADVANCE_ERROR,
  HISTORY_LONG_TURN_PAUSED_NOTICE,
]);

/**
 * A thread or history error in the active language. Errors this module wrote translate;
 * messages from the server or another error stay as they are.
 * @public
 */
export function threadErrorText(error: string, resolve: MFunctionType = mFallback): string {
  return THREAD_ERRORS.has(error) ? resolve(error) : error;
}

function formatThreadError(cause: Cause.Cause<unknown>): string {
  const error = Cause.squash(cause);
  return error instanceof Error && error.message.trim().length > 0
    ? error.message
    : THREAD_SYNC_ERROR;
}

function formatHistoryError(error: unknown): string {
  if (error instanceof Error && error.message.trim().length > 0) {
    return error.message;
  }
  return HISTORY_LOAD_ERROR;
}

// Steers join a running turn; every other user message opens one. The timeline shows every
// notification as a response boundary, whether it opened its run or arrived mid-run.
function startsTurn(item: OrchestrationV2TurnItem): boolean {
  return (
    item.type === "notification" ||
    (item.type === "user_message" &&
      item.inputIntent !== "steer" &&
      item.inputIntent !== "promoted_queued_to_steer")
  );
}

function historyMetaFromCachedSnapshot(
  snapshot: OrchestrationV2ThreadDetailSnapshot,
): ThreadHistoryMeta {
  const historyCursor = snapshot.historyCursor ?? null;
  const hasMoreHistory = snapshot.hasMoreHistory ?? false;
  return {
    historyCursor,
    hasMoreHistory,
    loading: false,
    error: null,
    expanded: false,
    latestLocalTurnOrdinal: snapshot.latestLocalTurnOrdinal ?? null,
  };
}

function snapshotToPersist(
  snapshotSequence: number,
  projection: OrchestrationV2ThreadProjection,
  history: ThreadHistoryMeta,
  acceptsBoundedSnapshots: boolean,
  eventLogId?: string,
): OrchestrationV2ThreadDetailSnapshot {
  const normalizedEventLogId = normalizeEventLogId(eventLogId);
  const base = {
    ...(normalizedEventLogId !== undefined ? { eventLogId: normalizedEventLogId } : {}),
    snapshotSequence,
    projection,
  };
  // A complete bounded snapshot still proves paging support. Retain that evidence
  // so a thread that grows while closed can resume with a bounded fallback.
  if (acceptsBoundedSnapshots || history.hasMoreHistory || history.historyCursor !== null) {
    return {
      ...base,
      historyCursor: history.historyCursor,
      hasMoreHistory: history.hasMoreHistory,
      latestLocalTurnOrdinal: history.latestLocalTurnOrdinal,
    };
  }
  return base;
}

function shouldPersistThread(
  thread: OrchestrationV2ThreadProjection,
  history: ThreadHistoryMeta,
): boolean {
  // After the user loads older pages the in-memory timeline can grow large.
  // Keep those expanded projections out of the monolithic cache.
  if (history.expanded) {
    return false;
  }
  return !thread.runs.some(
    (run) => run.status === "preparing" || run.status === "starting" || run.status === "running",
  );
}

// Only still-active local copies take the server's item: events applied meanwhile win,
// and inherited rows belong to another thread.
function settleTurnItems(
  threadId: ThreadIdType,
  projection: OrchestrationV2ThreadProjection,
  settled: ReadonlyMap<string, OrchestrationV2TurnItem>,
): OrchestrationV2ThreadProjection {
  let changed = false;
  const settle = (item: OrchestrationV2TurnItem, id: string) => {
    const server = settled.get(id);
    if (server === undefined || !isOrchestrationV2WorkActive(item.status)) return item;
    changed = true;
    return server;
  };
  const turnItems = projection.turnItems.map((item) => settle(item, item.id));
  const visibleTurnItems = projection.visibleTurnItems.map((row) => {
    if (row.sourceThreadId !== threadId) return row;
    const item = settle(row.item, row.sourceItemId);
    return item === row.item ? row : { ...row, item };
  });
  return changed ? { ...projection, turnItems, visibleTurnItems } : projection;
}

function matchesThreadSnapshot(
  current: ThreadResumeSnapshot,
  projection: OrchestrationV2ThreadProjection | null,
  sequence: number,
  history: Pick<ThreadHistoryMeta, "historyCursor" | "hasMoreHistory" | "latestLocalTurnOrdinal">,
  eventLogId?: string,
): boolean {
  if (
    current.sequence !== sequence ||
    normalizeEventLogId(current.eventLogId) !== normalizeEventLogId(eventLogId) ||
    Option.getOrNull(current.state.data) !== projection
  )
    return false;
  const currentHistory = current.state.history;
  return (
    currentHistory.historyCursor === history.historyCursor &&
    currentHistory.hasMoreHistory === history.hasMoreHistory &&
    (!(history.hasMoreHistory || history.historyCursor !== null) ||
      currentHistory.latestLocalTurnOrdinal === history.latestLocalTurnOrdinal)
  );
}

function cachedThreadState(value: EnvironmentThreadState): EnvironmentThreadState {
  return {
    ...value,
    status:
      value.status === "deleted" || (value.status === "live" && Option.isSome(value.data))
        ? value.status
        : statusWithoutLiveData(value.data),
    error: Option.none(),
    history: { ...value.history, loading: false, error: null },
  };
}

function requiresFreshSnapshot(projection: OrchestrationV2ThreadProjection): boolean {
  if (projection.subagents.some((agent) => isOrchestrationV2WorkActive(agent.status))) return true;
  // A bounded cache written before run-message hydration can look current forever.
  if (projection.runs.some((run) => run.status === "queued")) {
    const messages = new Set(projection.messages.map((message) => message.id));
    if (
      projection.runs.some((run) => run.status === "queued" && !messages.has(run.userMessageId))
    ) {
      return true;
    }
  }
  const pending = new Set(
    projection.runtimeRequests
      .filter((request) => request.kind === "user_input" && request.status === "pending")
      .map((request) => request.id),
  );
  if (pending.size === 0) return false;
  for (const item of projection.turnItems) {
    if (item.type === "user_input_request") pending.delete(item.requestId);
    if (pending.size === 0) return false;
  }
  return true;
}

export const makeEnvironmentThreadState = Effect.fn("EnvironmentThreadState.make")(function* (
  threadId: ThreadIdType,
  resumeCache?: ThreadResumeCache,
) {
  const supervisor = yield* EnvironmentSupervisor.EnvironmentSupervisor;
  const cache = yield* Persistence.EnvironmentCacheStore;
  const snapshotLoader = yield* ThreadSnapshotLoader.ThreadSnapshotLoader;
  const historyController = yield* Effect.serviceOption(
    ThreadHistoryController.ThreadHistoryController,
  );
  const httpClient = yield* Effect.serviceOption(HttpClient.HttpClient);
  const dpopSigner = yield* Effect.serviceOption(ManagedRelay.ManagedRelayDpopSigner);
  const remoteAuthorization = yield* Effect.serviceOption(
    RemoteEnvironmentAuthorization.RemoteEnvironmentAuthorization,
  );
  const wakeups = yield* Effect.serviceOption(ConnectionWakeups.ConnectionWakeups);
  const environmentId = supervisor.target.environmentId;
  if (resumeCache?.deleted) {
    return yield* SubscriptionRef.make<EnvironmentThreadState>({
      ...EMPTY_ENVIRONMENT_THREAD_STATE,
      status: "deleted",
    });
  }
  const candidate = resumeCache?.snapshot;
  const retained =
    candidate &&
    Option.isSome(candidate.state.data) &&
    requiresFreshSnapshot(candidate.state.data.value)
      ? undefined
      : candidate;
  const owner = {};
  if (resumeCache) {
    resumeCache.owner = owner;
    resumeCache.active = true;
    yield* Effect.addFinalizer(() =>
      Effect.sync(() => {
        if (resumeCache.owner === owner) resumeCache.active = false;
      }),
    );
  }
  const loaded =
    candidate === undefined
      ? yield* cache.loadThread(environmentId, threadId).pipe(
          Effect.catch((error) =>
            Effect.logWarning("Could not load cached thread.").pipe(
              Effect.annotateLogs({
                environmentId,
                threadId,
                error: error.message,
              }),
              Effect.as(Option.none<OrchestrationV2ThreadDetailSnapshot>()),
            ),
          ),
        )
      : Option.none<OrchestrationV2ThreadDetailSnapshot>();
  // Old bounded caches can omit a pending question's card; replay alone cannot restore it.
  const cached = Option.filter(loaded, (snapshot) => !requiresFreshSnapshot(snapshot.projection));
  const cachedThread = Option.map(cached, (snapshot) => snapshot.projection);
  // Seed the resume cursor from the cached snapshot so a warm cache can catch up
  // via `afterSequence` instead of re-downloading the full thread body.
  const initialSequence =
    retained?.sequence ??
    Option.match(cached, { onNone: () => 0, onSome: (snapshot) => snapshot.snapshotSequence });
  const initialEventLogId = normalizeEventLogId(
    retained?.eventLogId ??
      Option.match(cached, { onNone: () => undefined, onSome: (snapshot) => snapshot.eventLogId }),
  );
  const initialState: EnvironmentThreadState = retained
    ? cachedThreadState(retained.state)
    : {
        data: cachedThread,
        status: statusWithoutLiveData(cachedThread),
        error: Option.none(),
        history: Option.match(cached, {
          onNone: () => EMPTY_THREAD_HISTORY_META,
          onSome: historyMetaFromCachedSnapshot,
        }),
        sequence: initialSequence,
      };
  const state = yield* SubscriptionRef.make(initialState);
  const canLoadHistory = Option.isSome(httpClient) && Option.isSome(historyController);
  const acceptsBoundedSocketSnapshots = yield* Ref.make(canLoadHistory);
  const lastSequence = yield* SubscriptionRef.make(initialSequence);
  const lastEventLogId = yield* Ref.make<string | undefined>(initialEventLogId);
  const replayTainted = yield* Ref.make(false);
  const resumedInSync = yield* Ref.make(false);
  const receivedSnapshotInSync = yield* Ref.make(false);
  let committed: ThreadResumeSnapshot = {
    state: initialState,
    sequence: initialSequence,
    ...(initialEventLogId !== undefined ? { eventLogId: initialEventLogId } : {}),
    persisted: retained?.persisted ?? Option.isSome(cached),
    acceptsBoundedSnapshots: canLoadHistory,
  };
  if (resumeCache?.owner === owner) resumeCache.snapshot = committed;
  const awaitingCompletion = yield* Ref.make(false);
  const applyLock = yield* Semaphore.make(1);
  // Save only completed data/cursor updates. A canceled scope must not cache
  // a cursor whose event has not reached the data yet.
  const announceRequests = makeThreadRequestsResolvedAnnouncer(environmentId, threadId);
  const remember = Effect.gen(function* () {
    const current = yield* SubscriptionRef.get(state);
    const sequence = yield* SubscriptionRef.get(lastSequence);
    const eventLogId = yield* Ref.get(lastEventLogId);
    const tainted = yield* Ref.get(replayTainted);
    // Only a synchronized projection from the scope that owns the thread is
    // authoritative: a cached one can predate a request the user already has
    // drafts for, and a superseded scope can lag its successor.
    const owns = resumeCache === undefined || resumeCache.owner === owner;
    if (owns && current.status === "deleted") announceRequests([]);
    else if (owns && current.status === "live" && Option.isSome(current.data))
      announceRequests(current.data.value.runtimeRequests);
    committed = {
      state: current,
      sequence,
      ...(eventLogId !== undefined ? { eventLogId } : {}),
      acceptsBoundedSnapshots: yield* Ref.get(acceptsBoundedSocketSnapshots),
      persisted:
        !tainted &&
        committed.persisted &&
        matchesThreadSnapshot(
          committed,
          Option.getOrNull(current.data),
          sequence,
          current.history,
          eventLogId,
        ),
    };
    if (resumeCache?.owner === owner) {
      resumeCache.snapshot = tainted ? undefined : committed;
    }
  });
  const persistence = yield* Queue.sliding<OrchestrationV2ThreadDetailSnapshot>(1);
  let queuedSnapshot = Option.getOrUndefined(cached);
  let savedSnapshot = queuedSnapshot;
  const queuePersist = Effect.fn("EnvironmentThreadState.queuePersist")(function* (
    snapshot: OrchestrationV2ThreadDetailSnapshot,
  ) {
    if (yield* Ref.get(replayTainted)) return;
    queuedSnapshot = snapshot;
    yield* Queue.offer(persistence, snapshot);
  });

  const persist = Effect.fn("EnvironmentThreadState.persist")(function* (
    snapshot: OrchestrationV2ThreadDetailSnapshot,
  ) {
    if (resumeCache !== undefined && resumeCache.owner !== owner) return;
    if (resumeCache?.deleted || committed.state.status === "deleted") return;
    if (yield* Ref.get(replayTainted)) return;
    if (snapshot.eventLogId !== (yield* Ref.get(lastEventLogId))) return;
    if (
      committed.persisted &&
      matchesThreadSnapshot(
        committed,
        snapshot.projection,
        snapshot.snapshotSequence,
        historyMetaFromCachedSnapshot(snapshot),
        snapshot.eventLogId,
      )
    )
      return;
    yield* cache.saveThread(environmentId, snapshot).pipe(
      Effect.tap(() =>
        Effect.gen(function* () {
          if (yield* Ref.get(replayTainted)) return;
          savedSnapshot = snapshot;
          if (
            !matchesThreadSnapshot(
              committed,
              snapshot.projection,
              snapshot.snapshotSequence,
              historyMetaFromCachedSnapshot(snapshot),
              snapshot.eventLogId,
            )
          )
            return;
          committed = { ...committed, persisted: true };
          if (resumeCache?.owner === owner) resumeCache.snapshot = committed;
        }),
      ),
      Effect.catch((error) =>
        Effect.logWarning("Could not persist the thread cache.").pipe(
          Effect.annotateLogs({
            environmentId,
            threadId,
            error: error.message,
          }),
        ),
      ),
    );
  });

  yield* Effect.addFinalizer(() =>
    Effect.gen(function* () {
      if (yield* Ref.get(replayTainted)) return;
      const { state: current, sequence: snapshotSequence, eventLogId } = committed;
      yield* Option.match(current.data, {
        onNone: () => Effect.void,
        onSome: (projection) =>
          !current.history.expanded
            ? persist(
                snapshotToPersist(
                  snapshotSequence,
                  projection,
                  current.history,
                  committed.acceptsBoundedSnapshots === true,
                  eventLogId,
                ),
              )
            : // The consumer may still be waiting out its delay; an expanded thread queues
              // only cache repairs, which must survive leaving the thread.
              queuedSnapshot !== undefined && queuedSnapshot !== savedSnapshot
              ? persist(queuedSnapshot)
              : Effect.void,
      });
    }),
  );

  yield* runCachePersistence(persistence, persist).pipe(Effect.forkScoped);

  const setConnecting = SubscriptionRef.update(state, (current) =>
    current.status === "deleted" || Option.isSome(current.error)
      ? current
      : {
          ...current,
          status: "synchronizing" as const,
          error: Option.none(),
        },
  );
  const setReady = SubscriptionRef.update(state, (current) =>
    current.status === "live" || current.status === "deleted" || Option.isSome(current.error)
      ? current
      : {
          ...current,
          status: "synchronizing" as const,
          error: Option.none(),
        },
  );
  const setDisconnected = Effect.gen(function* () {
    yield* Ref.set(awaitingCompletion, false);
    yield* SubscriptionRef.update(state, (current) => ({
      ...current,
      status: current.status === "deleted" ? current.status : statusWithoutLiveData(current.data),
    }));
  });
  const setStreamError = (message: string) =>
    Ref.set(awaitingCompletion, false).pipe(
      Effect.andThen(
        SubscriptionRef.update(state, (current) => ({
          ...current,
          status:
            current.status === "deleted" ? current.status : statusWithoutLiveData(current.data),
          error: Option.some(message),
        })),
      ),
    );

  const setThread = Effect.fn("EnvironmentThreadState.setThread")(function* (
    thread: OrchestrationV2ThreadProjection,
    options?: {
      readonly resetHistory?: boolean;
      readonly history?: ThreadHistoryMeta;
      readonly clearError?: boolean;
    },
  ) {
    const waiting = yield* Ref.get(awaitingCompletion);
    const sequence = yield* SubscriptionRef.get(lastSequence);
    // Atomic with concurrent history meta updates: never get-then-set the whole
    // state when only the projection changes. Bounded installs pass history so
    // projection + cursor persist together in one enqueue.
    const next = yield* SubscriptionRef.updateAndGet(state, (previous) => {
      const history =
        options?.history !== undefined
          ? options.history
          : options?.resetHistory === true
            ? EMPTY_THREAD_HISTORY_META
            : previous.history;
      const error = options?.clearError === true ? Option.none() : previous.error;
      return {
        ...previous,
        data: Option.some(thread),
        status: Option.isSome(error)
          ? ("cached" as const)
          : waiting
            ? ("synchronizing" as const)
            : ("live" as const),
        error,
        history,
        sequence,
      };
    });
    // Active projections can update many times per second and retain large tool
    // payloads. Persist once the run settles so cache encoding stays off the
    // streaming path. Progressive meta rides along when the window is incomplete.
    if (!(yield* Ref.get(replayTainted)) && shouldPersistThread(thread, next.history)) {
      const snapshotSequence = yield* SubscriptionRef.get(lastSequence);
      const eventLogId = yield* Ref.get(lastEventLogId);
      yield* queuePersist(
        snapshotToPersist(
          snapshotSequence,
          thread,
          next.history,
          yield* Ref.get(acceptsBoundedSocketSnapshots),
          eventLogId,
        ),
      );
    }
  });

  const patchHistoryMeta = (patch: (history: ThreadHistoryMeta) => ThreadHistoryMeta) =>
    SubscriptionRef.update(state, (current) => ({
      ...current,
      history: patch(current.history),
    }));

  const setDeleted = Effect.fn("EnvironmentThreadState.setDeleted")(function* (confirmed = true) {
    yield* Ref.set(awaitingCompletion, false);
    yield* SubscriptionRef.set(state, {
      data: Option.none(),
      status: "deleted",
      error: Option.none(),
      history: EMPTY_THREAD_HISTORY_META,
      sequence: yield* SubscriptionRef.get(lastSequence),
    });
    yield* remember;
    if (resumeCache !== undefined && resumeCache.owner !== owner) return;
    if (!confirmed) return;
    yield* cache.removeThread(environmentId, threadId).pipe(
      Effect.uninterruptible,
      Effect.catch((error) =>
        Effect.logWarning("Could not remove the cached thread.").pipe(
          Effect.annotateLogs({
            environmentId,
            threadId,
            error: error.message,
          }),
        ),
      ),
    );
    if (resumeCache?.owner === owner) resumeCache.onDelete?.();
  });

  type EventItem = Extract<OrchestrationV2ThreadStreamItem, { kind: "event" }>;
  type SequencedItem = Extract<
    OrchestrationV2ThreadStreamItem,
    { kind: "event" | "unknown-event" }
  >;
  // Per-batch streaming spans add trace volume without a useful timing boundary.
  const applyEventsLocked = Effect.fnUntraced(function* (items: ReadonlyArray<SequencedItem>) {
    const appliedSequence = yield* SubscriptionRef.get(lastSequence);
    let sequence = appliedSequence;
    let sawUnknownEvent = false;
    const fresh: EventItem[] = [];
    for (const item of items) {
      if (item.sequence <= sequence) continue;
      sequence = item.sequence;
      if (item.kind === "event") {
        fresh.push(item);
        continue;
      }
      sawUnknownEvent = true;
      yield* Effect.logDebug("Skipped a thread event type this client does not know.").pipe(
        Effect.annotateLogs({
          environmentId,
          threadId,
          eventType: item.eventType.slice(0, 64),
          sequence: item.sequence,
        }),
      );
    }
    if (sequence === appliedSequence) return;
    // Untagged older servers keep their forward-compatible cursor semantics.
    if (sawUnknownEvent && (yield* Ref.get(lastEventLogId)) !== undefined) {
      yield* Ref.set(replayTainted, true);
      forceSnapshot = true;
      queuedSnapshot = undefined;
      if (resumeCache?.owner === owner) resumeCache.snapshot = undefined;
    }
    if (fresh.length === 0) {
      yield* SubscriptionRef.set(lastSequence, sequence);
      return;
    }

    const waiting = yield* Ref.get(awaitingCompletion);
    // Apply against the latest projection/history in one update so a concurrent
    // loadEarlier merge (or history-meta patch) cannot be clobbered by a stale
    // get-then-set rebuild.
    type EventApplyResult =
      | { readonly _tag: "noop" }
      | { readonly _tag: "delete" }
      | {
          readonly _tag: "applied";
          readonly projection: OrchestrationV2ThreadProjection;
          readonly history: ThreadHistoryMeta;
        };

    const events = fresh.map((item) => item.event);
    const hasDelete = events.some((event) => event.type === "thread.deleted");
    const result = yield* SubscriptionRef.modify(
      state,
      (current): readonly [EventApplyResult, EnvironmentThreadState] => {
        if (current.status === "deleted") {
          return [{ _tag: "noop" }, current];
        }
        if (hasDelete) {
          return [{ _tag: "delete" }, { ...current, sequence }];
        }
        if (Option.isNone(current.data)) {
          return [{ _tag: "noop" }, current];
        }
        // Incomplete progressive windows only (hasMore or open cursor). Do not
        // use expanded: it remains true after the last page as a cache marker.
        const isPartial = current.history.hasMoreHistory || current.history.historyCursor !== null;
        let latestLocalTurnOrdinal = current.history.latestLocalTurnOrdinal;
        const next = applyOrchestrationV2ProjectionEvents(
          current.data.value,
          events,
          isPartial
            ? {
                partialTimeline: true,
                latestLocalTurnOrdinal,
                onLatestLocalTurnOrdinal: (ordinal) => {
                  latestLocalTurnOrdinal = ordinal;
                },
              }
            : undefined,
        );
        // A batch that changed nothing keeps its state object, so readers do not re-render.
        if (next === null || next === current.data.value) {
          return [{ _tag: "noop" }, current];
        }
        const history =
          isPartial && latestLocalTurnOrdinal !== current.history.latestLocalTurnOrdinal
            ? { ...current.history, latestLocalTurnOrdinal }
            : current.history;
        const updated: EnvironmentThreadState = {
          ...current,
          data: Option.some(next),
          status: waiting ? "synchronizing" : "live",
          error: Option.none(),
          history,
          sequence,
        };
        return [{ _tag: "applied", projection: next, history }, updated];
      },
    );

    yield* SubscriptionRef.set(lastSequence, sequence);
    if (result._tag === "delete") {
      yield* setDeleted();
      return;
    }
    if (
      result._tag === "applied" &&
      !(yield* Ref.get(replayTainted)) &&
      shouldPersistThread(result.projection, result.history)
    ) {
      const snapshotSequence = yield* SubscriptionRef.get(lastSequence);
      const eventLogId = yield* Ref.get(lastEventLogId);
      yield* queuePersist(
        snapshotToPersist(
          snapshotSequence,
          result.projection,
          result.history,
          yield* Ref.get(acceptsBoundedSocketSnapshots),
          eventLogId,
        ),
      );
    }
  });

  const applyItemLocked = Effect.fn("EnvironmentThreadState.applyItemLocked")(function* (
    item: OrchestrationV2ThreadStreamItem,
  ) {
    if (item.kind === "synchronized") {
      const currentSequence = yield* SubscriptionRef.get(lastSequence);
      const currentEventLogId = yield* Ref.get(lastEventLogId);
      const resumed = yield* Ref.get(resumedInSync);
      const receivedSnapshot = yield* Ref.get(receivedSnapshotInSync);
      const tainted = yield* Ref.get(replayTainted);
      const decision = reconcileReplaySynchronized({
        currentSequence,
        currentEventLogId,
        syncSequence: item.sequence,
        syncEventLogId: item.eventLogId,
        resumed,
        receivedSnapshot,
        tainted,
        allowTaintedLive: true,
      });
      if (decision.kind === "diverged") {
        yield* Ref.set(replayTainted, true);
        yield* Ref.set(lastEventLogId, undefined);
        forceSnapshot = true;
        queuedSnapshot = undefined;
        if (resumeCache?.owner === owner) resumeCache.snapshot = undefined;
        if (!resumed) {
          yield* backOffAfterDefect;
        }
        yield* Queue.offer(resubscribes, undefined);
        return;
      }
      const sequenceChanged = decision.sequence !== currentSequence;
      const eventLogChanged = decision.eventLogId !== normalizeEventLogId(currentEventLogId);
      if (sequenceChanged) yield* SubscriptionRef.set(lastSequence, decision.sequence);
      if (eventLogChanged) yield* Ref.set(lastEventLogId, decision.eventLogId);
      yield* Ref.set(awaitingCompletion, false);
      const updated = yield* SubscriptionRef.updateAndGet(state, (current) =>
        Option.isSome(current.data) && current.status !== "deleted"
          ? {
              ...current,
              status: "live" as const,
              error: Option.none(),
              sequence: decision.sequence,
            }
          : current,
      );
      if (
        (sequenceChanged || eventLogChanged) &&
        !tainted &&
        Option.isSome(updated.data) &&
        updated.status !== "deleted" &&
        shouldPersistThread(updated.data.value, updated.history)
      ) {
        yield* queuePersist(
          snapshotToPersist(
            decision.sequence,
            updated.data.value,
            updated.history,
            yield* Ref.get(acceptsBoundedSocketSnapshots),
            decision.eventLogId,
          ),
        );
      }
      return;
    }

    if (item.kind === "snapshot") {
      yield* SubscriptionRef.set(lastSequence, item.snapshotSequence);
      yield* Ref.set(lastEventLogId, normalizeEventLogId(item.eventLogId));
      yield* Ref.set(replayTainted, false);
      yield* Ref.set(receivedSnapshotInSync, true);
      forceSnapshot = false;
      const hasProgressiveHistory =
        item.historyCursor !== undefined ||
        item.hasMoreHistory !== undefined ||
        item.latestLocalTurnOrdinal !== undefined;
      yield* setThread(
        boundedSnapshotProjection(item),
        hasProgressiveHistory
          ? {
              clearError: true,
              history: {
                historyCursor: item.historyCursor ?? null,
                hasMoreHistory: item.hasMoreHistory ?? false,
                loading: false,
                error: null,
                expanded: false,
                latestLocalTurnOrdinal: item.latestLocalTurnOrdinal ?? null,
              },
            }
          : { clearError: true, resetHistory: true },
      );
      return;
    }

    yield* applyEventsLocked([item]);
  });

  // A queued dispatch commits run.created immediately before message.updated, but the socket
  // can split them across chunks. Keep the cursor before the pair until the message arrives.
  let pendingQueuedRun: EventItem | undefined;
  // Keep this per-batch streaming path untraced for the same reason as applyEventsLocked.
  const applyItems = Effect.fnUntraced(function* (
    items: ReadonlyArray<OrchestrationV2ThreadStreamItem>,
  ) {
    yield* applyLock.withPermits(1)(
      Effect.gen(function* () {
        let events: SequencedItem[] = [];
        for (const item of items) {
          if (pendingQueuedRun !== undefined) {
            const pending = pendingQueuedRun;
            if (item.kind === "event" && item.sequence <= pending.sequence) continue;
            pendingQueuedRun = undefined;
            if (
              pending.event.type === "run.created" &&
              item.kind === "event" &&
              item.event.type === "message.updated" &&
              item.event.payload.id === pending.event.payload.userMessageId &&
              item.event.payload.runId === pending.event.payload.id
            ) {
              events.push(pending);
            } else if (
              item.kind !== "snapshot" &&
              !(item.kind === "event" && item.event.type === "thread.deleted")
            ) {
              // An incomplete replay must not advance past the missing prompt.
              forceSnapshot = true;
              yield* Queue.offer(resubscribes, undefined);
              return;
            }
          }
          if (
            item.kind === "event" &&
            item.event.type === "run.created" &&
            item.event.payload.status === "queued"
          ) {
            if (item.sequence > (yield* SubscriptionRef.get(lastSequence))) pendingQueuedRun = item;
            continue;
          }
          if (
            item.kind === "unknown-event" ||
            (item.kind === "event" && item.event.type !== "thread.deleted")
          ) {
            events.push(item);
            continue;
          }
          yield* applyEventsLocked(events);
          events = [];
          yield* applyItemLocked(item);
        }
        yield* applyEventsLocked(events);
        yield* remember;
      }),
    );
  });

  const loadEarlier = Effect.fn("EnvironmentThreadState.loadEarlier")(function* (
    throughEntryId?: string,
    workAnchorId?: string,
    workPageCursor?: string,
    searchWindow?: ThreadHistoryController.SearchWindow,
  ): Effect.fn.Return<ThreadHistoryController.ThreadHistoryLoadEarlierResult> {
    const workCursor = (latest: EnvironmentThreadState) =>
      Option.getOrNull(latest.data)?.visibleTurnItems.find(
        (row) => row.sourceItemId === workAnchorId,
      )?.item.deferredWork?.cursor ?? null;
    const current = yield* SubscriptionRef.get(state);
    // A find window must not enter the live projection or its persistent resume
    // cache. The timeline owns the window only while the selection is active.
    if (searchWindow !== undefined) {
      const cursor = searchWindow.cursor ?? current.history.historyCursor;
      const prepared = yield* SubscriptionRef.get(supervisor.prepared);
      if (
        current.status === "deleted" ||
        Option.isNone(current.data) ||
        cursor === null ||
        Option.isNone(prepared) ||
        Option.isNone(httpClient)
      )
        return { _tag: "noop" };
      const page = yield* fetchEnvironmentThreadHistoryPage({
        prepared: prepared.value,
        threadId,
        cursor,
        throughEntryId,
        view: searchWindow.view,
        signer: dpopSigner,
        remoteAuthorization,
      }).pipe(Effect.provideService(HttpClient.HttpClient, httpClient.value), Effect.result);
      if (Result.isFailure(page))
        return { _tag: "error", message: formatHistoryError(page.failure) };
      if (page.success.newerCursor === undefined) return { _tag: "noop" };
      return { _tag: "loaded", window: page.success };
    }
    const initialCursor =
      workAnchorId === undefined ? current.history.historyCursor : workCursor(current);
    if (
      current.status === "deleted" ||
      Option.isNone(current.data) ||
      initialCursor === null ||
      (workPageCursor !== undefined &&
        (workAnchorId === undefined || initialCursor !== workPageCursor)) ||
      (workAnchorId === undefined && !current.history.hasMoreHistory)
    )
      return { _tag: "noop" };
    if (workAnchorId === undefined && current.history.loading) return { _tag: "busy" };
    let requestCursor = initialCursor;
    const isCurrent = (latest: EnvironmentThreadState) =>
      workAnchorId === undefined
        ? isActiveHistoryRequestCursor(requestCursor, latest.history)
        : workCursor(latest) === requestCursor;
    const staleResult = (
      latest: EnvironmentThreadState,
    ): ThreadHistoryController.ThreadHistoryLoadEarlierResult =>
      workAnchorId !== undefined && workCursor(latest) !== null
        ? { _tag: "error", message: WORK_HISTORY_CHANGED_ERROR }
        : { _tag: "noop" };
    if (workAnchorId === undefined)
      yield* patchHistoryMeta((history) =>
        isActiveHistoryRequestCursor(requestCursor, history)
          ? { ...history, loading: true, error: null }
          : history,
      );
    const failLoad = (message: string) =>
      SubscriptionRef.modify(
        state,
        (
          latest,
        ): readonly [
          ThreadHistoryController.ThreadHistoryLoadEarlierResult,
          EnvironmentThreadState,
        ] =>
          isCurrent(latest)
            ? [
                { _tag: "error", message },
                {
                  ...latest,
                  history:
                    workAnchorId === undefined
                      ? { ...latest.history, loading: false, error: message }
                      : latest.history,
                },
              ]
            : [staleResult(latest), latest],
      );

    const runLoad = Effect.gen(function* () {
      // A single turn may span thousands of tool calls. Advance toward a new turn start
      // under a safety cap, then keep the advanced cursor and tell the user why loading paused.
      let remainingItems = NORMAL_LOAD_EARLIER_MAX_ITEMS;
      let remainingPages = NORMAL_LOAD_EARLIER_MAX_PAGES;
      const seenCursors = new Set<string>([requestCursor]);
      while (true) {
        const preparedOption = yield* SubscriptionRef.get(supervisor.prepared);
        if (Option.isNone(preparedOption) || Option.isNone(httpClient))
          return yield* failLoad("Environment is not connected.");
        const views =
          workAnchorId !== undefined
            ? ["work" as const]
            : throughEntryId === undefined
              ? [undefined]
              : ["conversation" as const, undefined];
        let nextCursor: string | null = null;
        for (const view of views) {
          const pageResult = yield* fetchEnvironmentThreadHistoryPage({
            prepared: preparedOption.value,
            threadId,
            cursor: requestCursor,
            throughEntryId: workAnchorId ?? throughEntryId,
            view,
            signer: dpopSigner,
            remoteAuthorization,
          }).pipe(Effect.provideService(HttpClient.HttpClient, httpClient.value), Effect.result);
          if (Result.isFailure(pageResult))
            return yield* failLoad(formatHistoryError(pageResult.failure));
          const page = pageResult.success;
          const complete = view !== "conversation";
          const isNormalLoad = workAnchorId === undefined && throughEntryId === undefined;
          const cursorStuck =
            complete &&
            (workAnchorId !== undefined
              ? page.nextCursor !== null && seenCursors.has(page.nextCursor)
              : page.hasMoreHistory &&
                (page.nextCursor === null || seenCursors.has(page.nextCursor)));
          if (cursorStuck)
            return yield* failLoad(
              workAnchorId === undefined
                ? HISTORY_DID_NOT_ADVANCE_ERROR
                : WORK_HISTORY_DID_NOT_ADVANCE_ERROR,
            );
          if (complete) {
            remainingItems -= page.items.length;
            remainingPages -= 1;
          }
          const waiting = yield* Ref.get(awaitingCompletion);
          const outcome = yield* applyLock.withPermits(1)(
            SubscriptionRef.modify(
              state,
              (
                latest,
              ): readonly [
                {
                  readonly result: ThreadHistoryController.ThreadHistoryLoadEarlierResult;
                  readonly keepPaging: boolean;
                },
                EnvironmentThreadState,
              ] => {
                if (!isCurrent(latest))
                  return [{ result: staleResult(latest), keepPaging: false }, latest];
                if (Option.isNone(latest.data) || latest.status === "deleted")
                  return [
                    { result: { _tag: "noop" }, keepPaging: false },
                    { ...latest, history: EMPTY_THREAD_HISTORY_META },
                  ];
                const existingKeys =
                  isNormalLoad && complete
                    ? new Set(
                        latest.data.value.visibleTurnItems.map(
                          (row) => `${row.sourceThreadId}:${row.sourceItemId}`,
                        ),
                      )
                    : undefined;
                const merged = mergeOlderSubagentsIntoProjection(
                  mergeOlderHistoryIntoProjection(
                    latest.data.value,
                    page.items,
                    workAnchorId === undefined
                      ? undefined
                      : { anchorId: workAnchorId, nextCursor: page.nextCursor },
                  ),
                  page.subagents,
                );
                const foundNewTurnStart =
                  existingKeys !== undefined &&
                  merged.visibleTurnItems.some(
                    (row) =>
                      startsTurn(row.item) &&
                      !existingKeys.has(`${row.sourceThreadId}:${row.sourceItemId}`),
                  );
                const keepPaging =
                  complete &&
                  (workAnchorId !== undefined
                    ? page.nextCursor !== null
                    : isNormalLoad &&
                      page.hasMoreHistory &&
                      !foundNewTurnStart &&
                      remainingItems > 0 &&
                      remainingPages > 0);
                const hitSafetyCap =
                  isNormalLoad &&
                  complete &&
                  page.hasMoreHistory &&
                  !foundNewTurnStart &&
                  !keepPaging;
                return [
                  { result: { _tag: "loaded" }, keepPaging },
                  {
                    ...latest,
                    data: Option.some(merged),
                    status:
                      workAnchorId === undefined && complete && waiting
                        ? "synchronizing"
                        : latest.status,
                    history:
                      workAnchorId === undefined && complete
                        ? {
                            ...applyHistoryPageMeta(latest.history, page),
                            loading: keepPaging,
                            error: hitSafetyCap ? HISTORY_LONG_TURN_PAUSED_NOTICE : null,
                          }
                        : { ...latest.history, expanded: true },
                  },
                ];
              },
            ),
          );
          if (outcome.result._tag !== "loaded") return outcome.result;
          if (complete) yield* applyLock.withPermits(1)(remember);
          nextCursor = outcome.keepPaging ? page.nextCursor : null;
        }
        if (nextCursor === null || workPageCursor !== undefined) return { _tag: "loaded" } as const;
        seenCursors.add(nextCursor);
        requestCursor = nextCursor;
      }
    });
    return yield* runLoad.pipe(
      Effect.onInterrupt(() =>
        SubscriptionRef.update(state, (latest) => ({
          ...latest,
          history: clearActiveHistoryLoading(requestCursor, latest.history),
        })),
      ),
    );
  });

  // A cached item can stay running after the server finished it, and no event will ever
  // name it again: it can sit outside every bounded window, and a repeated Stop records
  // nothing new. Stop asks the server about each pending item instead of
  // inferring status from what a snapshot omits, and settles only those items.
  const reconcilePendingWork = Effect.fn("EnvironmentThreadState.reconcilePendingWork")(
    function* () {
      const current = yield* SubscriptionRef.get(state);
      if (current.status === "deleted" || Option.isNone(current.data)) return;
      const pending = pendingBackgroundTurnItems(current.data.value);
      if (pending.length === 0) return;
      const queried = new Set<string>(pending.map((item) => item.id));
      const fetched = yield* Effect.forEach(
        pending,
        (item) =>
          request(ORCHESTRATION_V2_WS_METHODS.getTurnItem, { threadId, itemId: item.id }).pipe(
            Effect.timeout("10 seconds"),
            Effect.map((result) => result.item),
            Effect.orElseSucceed(() => null),
          ),
        { concurrency: 4 },
      );
      const settled = new Map(
        fetched.flatMap((item) =>
          item === null || isOrchestrationV2WorkActive(item.status) ? [] : [[item.id, item]],
        ),
      );
      yield* applyLock.withPermits(1)(
        Effect.gen(function* () {
          const latest = yield* SubscriptionRef.get(state);
          if (latest.status === "deleted" || Option.isNone(latest.data)) return;
          const thread = settleTurnItems(threadId, latest.data.value, settled);
          if (thread !== latest.data.value) {
            yield* setThread(thread);
            yield* remember;
          }
          // An expanded timeline is never saved, so reload would bring the stale row back.
          // Repair the snapshot last handed to the cache instead, keeping its window and cursor.
          // A resumed state skipped the cache load, so read the saved snapshot then.
          if (shouldPersistThread(thread, latest.history)) return;
          // A terminal event that landed during the lookup is newer than any reply, and the
          // expanded live state never saves it, whatever the lookup returned.
          const latestItems = new Map(settled);
          for (const item of thread.turnItems) {
            if (queried.has(item.id) && !isOrchestrationV2WorkActive(item.status)) {
              latestItems.set(item.id, item);
            }
          }
          if (latestItems.size === 0) return;
          const saved =
            queuedSnapshot ??
            Option.getOrUndefined(
              yield* cache
                .loadThread(environmentId, threadId)
                .pipe(Effect.orElseSucceed(() => Option.none())),
            );
          if (saved === undefined || (yield* Ref.get(replayTainted))) return;
          const projection = settleTurnItems(threadId, saved.projection, latestItems);
          if (projection !== saved.projection) yield* queuePersist({ ...saved, projection });
        }),
      );
    },
  );

  if (Option.isSome(historyController)) {
    const scope = yield* Scope.Scope;
    const registration = yield* historyController.value.register(environmentId, threadId, {
      loadEarlier: (...args) =>
        loadEarlier(...args).pipe(Effect.forkIn(scope), Effect.flatMap(Fiber.join)),
      reconcilePendingWork: () =>
        reconcilePendingWork().pipe(
          Effect.provideService(EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
          Effect.forkIn(scope),
          Effect.flatMap(Fiber.join),
        ),
    });
    yield* Effect.addFinalizer(() => historyController.value.unregister(registration));
  }

  yield* SubscriptionRef.changes(supervisor.state).pipe(
    Stream.runForEach((connectionState) => {
      switch (connectionProjectionPhase(connectionState)) {
        case "synchronizing":
          return setConnecting;
        case "disconnected":
          return setDisconnected;
        case "ready":
          return setReady;
      }
    }),
    Effect.forkScoped,
  );

  const foregroundResubscriptions = Option.match(wakeups, {
    onNone: () => Stream.never,
    onSome: (service) =>
      service.changes.pipe(Stream.filter(ConnectionWakeups.shouldResubscribeAfterWakeup)),
  });

  // Only the first subscription after a warm live resume keeps the retained
  // status. A replacement session or foreground resubscribe on the same scope
  // may have missed events, so those show sync progress until confirmed.
  const resumingLive = yield* Ref.make(initialState.status === "live");
  // A cold open tries the socket snapshot once. Any later cold attempt, after a
  // failure or a dropped session, asks HTTP, which also tells a missing thread
  // apart from a failed load.
  const socketOpenTried = yield* Ref.make(false);
  const socketOnlyOpen = yield* Ref.make(false);
  const failedSocketOnlyOpen = Effect.gen(function* () {
    return (
      (yield* Ref.get(socketOnlyOpen)) && Option.isNone((yield* SubscriptionRef.get(state)).data)
    );
  });
  // A stream defect parks the subscription until something resubscribes it.
  const resubscribes = yield* Queue.sliding<void>(1);
  const manualRetries = yield* Queue.sliding<void>(1);
  const manualRetryWaiters = new Set<Deferred.Deferred<void>>();
  let manualRetryEpoch = 0;
  const markSynchronizing = Effect.gen(function* () {
    if (yield* Ref.get(resumingLive)) return;
    yield* SubscriptionRef.update(state, (current) =>
      current.status === "deleted" || Option.isSome(current.error)
        ? current
        : { ...current, status: "synchronizing" as const, error: Option.none() },
    );
  });

  yield* markSynchronizing;
  // A 404 can arrive before the thread exists, so a miss asks HTTP again while mounted.
  let httpMisses = 0;
  let defectRetries = 0;
  // A malformed delta replays forever at the same cursor. Keep the last good
  // projection visible but stop offering that cursor until a snapshot lands.
  let forceSnapshot = false;
  const sleepWithManualRetry = (delayMs: number, epoch: number) =>
    Effect.suspend(() => {
      if (manualRetryEpoch !== epoch) return Effect.void;
      return Effect.acquireUseRelease(
        Deferred.make<void>().pipe(
          Effect.tap((waiter) =>
            Effect.sync(() => {
              manualRetryWaiters.add(waiter);
            }),
          ),
        ),
        (waiter) =>
          manualRetryEpoch !== epoch
            ? Effect.void
            : Effect.raceFirst(Effect.sleep(Duration.millis(delayMs)), Deferred.await(waiter)).pipe(
                Effect.asVoid,
              ),
        (waiter) =>
          Effect.sync(() => {
            manualRetryWaiters.delete(waiter);
          }),
      );
    });
  const backOffAfterDefect = Effect.gen(function* () {
    const epoch = manualRetryEpoch;
    const retryDelayMs = threadDefectRetryDelayMs(defectRetries, yield* Random.next);
    defectRetries += 1;
    if (defectRetries >= 2) forceSnapshot = true;
    yield* setStreamError(THREAD_SYNC_ERROR);
    yield* sleepWithManualRetry(retryDelayMs, epoch);
  });
  const retryHandlerKey = threadKey({ environmentId, threadId });
  threadSyncRetryHandlers.set(retryHandlerKey, {
    owner,
    retry: () => {
      Queue.offerUnsafe(manualRetries, undefined);
    },
  });
  yield* Effect.addFinalizer(() =>
    Effect.sync(() => {
      if (threadSyncRetryHandlers.get(retryHandlerKey)?.owner === owner) {
        threadSyncRetryHandlers.delete(retryHandlerKey);
      }
      for (const waiter of manualRetryWaiters) {
        Deferred.doneUnsafe(waiter, Exit.void);
      }
      manualRetryWaiters.clear();
    }),
  );
  yield* Stream.fromQueue(manualRetries).pipe(
    Stream.runForEach(() =>
      Effect.gen(function* () {
        manualRetryEpoch += 1;
        defectRetries = 0;
        httpMisses = 0;
        yield* SubscriptionRef.update(state, (current) =>
          current.status === "deleted"
            ? current
            : { ...current, status: "synchronizing" as const, error: Option.none() },
        );
        const session = yield* SubscriptionRef.get(supervisor.session);
        if (Option.isNone(session)) {
          yield* supervisor.retryNow;
          return;
        }
        if (manualRetryWaiters.size > 0) {
          for (const waiter of manualRetryWaiters) {
            yield* Deferred.succeed(waiter, undefined);
          }
          manualRetryWaiters.clear();
          return;
        }
        yield* Queue.offer(resubscribes, undefined);
      }),
    ),
    Effect.forkScoped,
  );
  const followThread = (): Effect.Effect<
    void,
    never,
    EnvironmentSupervisor.EnvironmentSupervisor
  > =>
    subscribeDynamic(
      ORCHESTRATION_V2_WS_METHODS.subscribeThread,
      Effect.fn("EnvironmentThreadState.makeSubscribeInput")(function* (session) {
        pendingQueuedRun = undefined;
        let current = yield* SubscriptionRef.get(state);
        // A delete event already cleared this thread. Park without opening the socket.
        if (current.status === "deleted" && httpMisses === 0) {
          return yield* Effect.never;
        }

        const config = yield* Effect.option(session.initialConfig);
        yield* Ref.set(awaitingCompletion, true);
        yield* markSynchronizing;
        yield* Ref.set(resumingLive, false);

        // A server that pages snapshots sends the same bounded window over the
        // socket, so a cold open can skip the HTTP round trip.
        const socketOnly =
          Option.isNone(current.data) &&
          canLoadHistory &&
          Option.exists(config, (value) => value.threadSnapshotPagination === true) &&
          !(yield* Ref.getAndSet(socketOpenTried, true));
        yield* Ref.set(socketOnlyOpen, socketOnly);

        let loadedHttpSnapshot = false;
        if (Option.isNone(current.data) && !socketOnly) {
          const prepared = yield* SubscriptionRef.get(supervisor.prepared).pipe(
            Effect.flatMap(
              Option.match({
                onSome: Effect.succeed,
                onNone: () =>
                  SubscriptionRef.changes(supervisor.prepared).pipe(
                    Stream.filter(Option.isSome),
                    Stream.map((value) => value.value),
                    Stream.runHead,
                    Effect.map(Option.getOrThrow),
                  ),
              }),
            ),
          );
          const httpResult: ThreadSnapshotLoader.ThreadSnapshotLoadResult =
            yield* snapshotLoader.load(prepared, threadId);
          switch (httpResult._tag) {
            case "present": {
              httpMisses = 0;
              loadedHttpSnapshot = true;
              if (canLoadHistory && httpResult.history !== undefined) {
                yield* Ref.set(acceptsBoundedSocketSnapshots, true);
              }
              // Atomic projection + progressive meta so a settled bounded window
              // never persists as a complete full-timeline cache entry. Socket
              // snapshots still go through applyItem (resetHistory).
              yield* applyLock.withPermits(1)(
                Effect.gen(function* () {
                  yield* SubscriptionRef.set(lastSequence, httpResult.snapshot.snapshotSequence);
                  yield* Ref.set(
                    lastEventLogId,
                    normalizeEventLogId(httpResult.snapshot.eventLogId),
                  );
                  yield* Ref.set(replayTainted, false);
                  yield* Ref.set(receivedSnapshotInSync, true);
                  forceSnapshot = false;
                  const history: ThreadHistoryMeta =
                    httpResult.history !== undefined
                      ? {
                          historyCursor: httpResult.history.historyCursor,
                          hasMoreHistory: httpResult.history.hasMoreHistory,
                          loading: false,
                          error: null,
                          expanded: false,
                          latestLocalTurnOrdinal: httpResult.history.latestLocalTurnOrdinal ?? null,
                        }
                      : EMPTY_THREAD_HISTORY_META;
                  yield* setThread(httpResult.snapshot.projection, { history });
                  yield* remember;
                }),
              );
              current = yield* SubscriptionRef.get(state);
              break;
            }
            case "missing": {
              if (current.status !== "deleted") yield* setDeleted(false);
              // A 404 also means "not created yet". Only a delete event may outlive this mount.
              if (resumeCache?.owner === owner) resumeCache.snapshot = undefined;
              yield* Effect.sleep(
                subscriptionRetryDelay(THREAD_SUBSCRIPTION_RETRY_DELAY, httpMisses++),
              );
              yield* Queue.offer(resubscribes, undefined);
              return yield* Effect.never;
            }
            case "unavailable": {
              break;
            }
          }
        }

        const sequence = yield* SubscriptionRef.get(lastSequence);
        const eventLogId = yield* Ref.get(lastEventLogId);
        const tainted = yield* Ref.get(replayTainted);
        const resumeCursor = buildResumeCursor({
          canResume: !forceSnapshot && Option.isSome(current.data),
          tainted,
          sequence,
          eventLogId,
        });
        yield* Ref.set(resumedInSync, resumeCursor !== undefined);
        yield* Ref.set(receivedSnapshotInSync, loadedHttpSnapshot);
        const acceptBoundedSnapshot = yield* Ref.get(acceptsBoundedSocketSnapshots);

        return {
          threadId,
          ...resumeCursor,
          requestCompletionMarker: true as const,
          ...(acceptBoundedSnapshot
            ? {
                acceptBoundedSnapshot: true as const,
                acceptDeferredWork: true as const,
                acceptCompactTurnItems: true as const,
                acceptCompactIds: true as const,
              }
            : {}),
          acceptDedupedBodies: true as const,
        };
      }),
      {
        // A socket-only open that fails retries over HTTP, which tells a
        // missing thread apart from a failure, before showing an error.
        onDefect: Effect.fn("EnvironmentThreadState.onDefect")(function* (cause) {
          // Keep raw protocol diagnostics out of the localized banner and avoid
          // logging the same decode failure on every automatic subscription.
          if (defectRetries === 0) {
            yield* Effect.logWarning("Thread subscription failed.", {
              environmentId,
              threadId,
              reason: Cause.pretty(cause).slice(0, 512),
            });
          }
          if (yield* failedSocketOnlyOpen) {
            yield* Ref.set(socketOnlyOpen, false);
            return yield* Queue.offer(resubscribes, undefined);
          }
          if (!Cause.hasDies(cause)) {
            return yield* setStreamError(THREAD_SYNC_ERROR);
          }
          yield* backOffAfterDefect;
          yield* Queue.offer(resubscribes, undefined);
        }),
        onExpectedFailure: Effect.fn("EnvironmentThreadState.onExpectedFailure")(function* (cause) {
          const retryOverHttp = !isAuthorizationFailure(cause) && (yield* failedSocketOnlyOpen);
          if (!retryOverHttp) yield* setStreamError(formatThreadError(cause));
        }),
        retryExpectedFailureAfter: THREAD_SUBSCRIPTION_RETRY_DELAY,
        resubscribe: Stream.merge(foregroundResubscriptions, Stream.fromQueue(resubscribes)),
      },
    ).pipe(
      Stream.runForEachArray((items) =>
        applyItems(items).pipe(
          Effect.andThen(SubscriptionRef.get(state)),
          Effect.tap((current) =>
            Effect.sync(() => {
              if (!forceSnapshot && Option.isNone(current.error)) defectRetries = 0;
            }),
          ),
          Effect.asVoid,
        ),
      ),
      // A defect while applying items ends the stream; resubscribe for a fresh snapshot.
      Effect.catchCause((cause) =>
        Cause.hasInterrupts(cause)
          ? Effect.interrupt
          : Effect.logWarning("Thread subscription failed; resubscribing.", {
              cause: Cause.pretty(cause),
              environmentId,
              threadId,
            }).pipe(
              Effect.andThen(backOffAfterDefect),
              Effect.andThen(Effect.suspend(followThread)),
            ),
      ),
    );
  yield* Effect.forkScoped(followThread());

  return state;
});

function threadStateChanges(
  environmentId: EnvironmentIdType,
  threadId: ThreadIdType,
  resumeCache?: ThreadResumeCache,
) {
  return followStreamInEnvironment(
    environmentId,
    Stream.unwrap(
      makeEnvironmentThreadState(threadId, resumeCache).pipe(Effect.map(SubscriptionRef.changes)),
    ),
  );
}

export function createEnvironmentThreadStateAtoms<R, E>(
  runtime: Atom.AtomRuntime<
    | EnvironmentRegistry.EnvironmentRegistry
    | Persistence.EnvironmentCacheStore
    | ThreadSnapshotLoader.ThreadSnapshotLoader
    | R,
    E
  >,
  options?: {
    readonly maxBackgroundResumes?: number;
    readonly resumes?: ReturnType<typeof createThreadResumeIndex>;
  },
) {
  const resumes = options?.resumes ?? createThreadResumeIndex(options?.maxBackgroundResumes);
  // Cache definitions must outlive collectible live-atom definitions. The
  // registry retains these nodes without retaining environment or RPC scopes.
  const resumeFamily = Atom.family((key: string) =>
    Atom.make((get): ThreadResumeCache => {
      const { environmentId, threadId } = parseThreadKey(key);
      const cache: ThreadResumeCache = {
        snapshot: undefined,
        owner: undefined,
        active: false,
        onDelete: () => resumes.evictDeletedThreads(environmentId, [threadId]),
      };
      get.addFinalizer(() => {
        if (!cache.active) resumes.release(key, cache);
      });
      return cache;
    }).pipe(
      Atom.setIdleTTL(THREAD_SNAPSHOT_IDLE_TTL_MS),
      Atom.withLabel(`environment-thread-resume:${key}`),
    ),
  );
  const family = Atom.family((key: string) => {
    const { environmentId, threadId } = parseThreadKey(key);
    const resumeAtom = resumeFamily(key);
    return runtime
      .atom(
        (get) => {
          get.mount(resumeAtom);
          const resume = get.once(resumeAtom);
          if (resume.deleted) {
            return Stream.succeed({
              ...EMPTY_ENVIRONMENT_THREAD_STATE,
              status: "deleted" as const,
            });
          }
          const refresh = () => get.refreshSelf();
          resume.refresh = refresh;
          get.addFinalizer(() => {
            if (resume.refresh === refresh) {
              delete resume.refresh;
              resume.active = false;
            }
          });
          resume.active = true;
          resumes.touchResume(key, resume);
          const live = threadStateChanges(environmentId, threadId, resume);
          return resume.snapshot === undefined ||
            Option.exists(resume.snapshot.state.data, requiresFreshSnapshot)
            ? live
            : Stream.concat(Stream.succeed(cachedThreadState(resume.snapshot.state)), live);
        },
        {
          initialValue: EMPTY_ENVIRONMENT_THREAD_STATE,
        },
      )
      .pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-state:${key}`));
  });

  return {
    evictDeletedThreads: resumes.evictDeletedThreads,
    removeCachedThreads: createRuntimeCommand(runtime, {
      label: "remove-deleted-thread-caches",
      execute: Effect.fn("removeCachedThreads")(function* (input: {
        environmentId: EnvironmentIdType;
        threadIds: readonly ThreadIdType[];
      }) {
        const store = yield* Persistence.EnvironmentCacheStore;
        yield* Effect.forEach(
          input.threadIds,
          (id) =>
            store.removeThread(input.environmentId, id).pipe(
              Effect.catch((error) =>
                Effect.logWarning("Could not remove the cached thread.", {
                  error: error.message,
                }),
              ),
            ),
          { discard: true, concurrency: 4 },
        );
      }),
    }),
    stateAtom: (environmentId: EnvironmentIdType, threadId: ThreadIdType) =>
      family(threadKey({ environmentId, threadId })),
  };
}

export * from "./archivedThreads.ts";
export * from "./checkpointDiff.ts";
export * as BoundedThreadSnapshotLoader from "./boundedThreadSnapshotHttp.ts";
export * as ThreadHistoryController from "./threadHistoryController.ts";
export type { ThreadHistoryLoadEarlierResult } from "./threadHistoryController.ts";
export * from "./threadHistoryMerge.ts";
export * from "./threadSnapshotHttp.ts";
export * from "./composerPathSearch.ts";
export * from "./threadCommands.ts";
export * from "./threadFeedback.ts";
export * from "./threadDetail.ts";
export * from "./threadFamilies.ts";
export * from "./olderSettledThreads.ts";
export * from "./threadShell.ts";
export * from "./threadState.ts";
export * from "./threadTagFilter.ts";
export * from "./threadHistoryAutoLoad.ts";
