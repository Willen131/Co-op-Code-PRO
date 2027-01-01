import type {
  OrchestrationV2ConversationMessage,
  OrchestrationV2ThreadProjection,
  ScopedThreadRef,
} from "@coop-code/contracts";
import * as Option from "effect/Option";
import { AsyncResult, Atom } from "effect/reactivity";

import { sameData } from "./sameData.ts";

import {
  deriveThreadQueueWorkflowState,
  getUserQueuedThreadRuns,
  type ThreadQueueWorkflowState,
} from "./threadWorkflows.ts";
import { deriveThreadTurnSubagents, type ThreadTurnSubagents } from "./threadSubagents.ts";
import {
  deriveUsageLimitNoticeRows,
  presentRunStop,
  withoutUsageLimitNoticeRows,
  type RunStopPresentation,
  type UsageLimitNoticeRows,
} from "./threadExecution.ts";
import {
  deriveThreadCheckpointSummaries,
  type ThreadCheckpointSummary,
} from "./threadCheckpoints.ts";
import type {
  EnvironmentThread,
  EnvironmentThreadStructure,
  ThreadStructure,
  ThreadStructureThread,
  ThreadStructureTurnItem,
  ThreadStructureVisibleTurnItem,
} from "./models.ts";
import { EMPTY_ENVIRONMENT_THREAD_STATE, type EnvironmentThreadState } from "./threadState.ts";
import {
  createQuestionHistoryProjector,
  derivePendingThreadRequests,
  type PendingThreadRequests,
} from "./threadRequests.ts";
import { arrayElementsEqual, parseThreadKey, threadKey } from "./entities.ts";
import { getProjectionArrayReplacementIndex } from "./orchestrationV2Projection.ts";

const EMPTY_VISIBLE_TURN_ITEMS: OrchestrationV2ThreadProjection["visibleTurnItems"] = Object.freeze(
  [],
);
const EMPTY_THREAD_STRUCTURE_TURN_ITEMS: ReadonlyArray<ThreadStructureVisibleTurnItem> =
  Object.freeze([]);
const EMPTY_CHECKPOINT_SUMMARIES: ReadonlyArray<ThreadCheckpointSummary> = Object.freeze([]);

/**
 * Changes when the agent may have changed the workspace, so file views and host images refresh.
 * File tools are explicit; commands, MCP or dynamic tools and subagents are included because
 * they can mutate the workspace without reporting the paths they touched.
 */
export function deriveWorkspaceMutationId(
  visibleTurnItems: ReadonlyArray<ThreadStructureVisibleTurnItem>,
  latestCheckpointCompletedAt: string | null,
) {
  let itemId: string | null = null;
  for (let index = visibleTurnItems.length - 1; index >= 0; index -= 1) {
    const item = visibleTurnItems[index]?.item;
    if (!item) continue;
    if (
      item.type !== "command_execution" &&
      item.type !== "file_change" &&
      item.type !== "dynamic_tool" &&
      item.type !== "subagent"
    ) {
      continue;
    }
    if (item.status === "pending" || item.status === "running" || item.status === "waiting") {
      continue;
    }
    itemId = item.id;
    break;
  }
  return itemId === null && latestCheckpointCompletedAt === null
    ? null
    : JSON.stringify([itemId, latestCheckpointCompletedAt]);
}

type TurnItem = OrchestrationV2ThreadProjection["turnItems"][number];
type VisibleTurnItem = OrchestrationV2ThreadProjection["visibleTurnItems"][number];
type AppThread = OrchestrationV2ThreadProjection["thread"];

// Items are stripped once each: unchanged items keep their identity across
// structure changes, which the incremental timeline relies on.
const structureTurnItems = new WeakMap<TurnItem, ThreadStructureTurnItem>();
const structureVisibleTurnItems = new WeakMap<VisibleTurnItem, ThreadStructureVisibleTurnItem>();
const streamingToolStructureCache = new WeakMap<TurnItem, object>();

function isActiveToolStatus(status: TurnItem["status"]): boolean {
  return status === "pending" || status === "running" || status === "waiting";
}

function toStreamingToolStructure(item: TurnItem): object | null {
  if (
    (item.type === "command_execution" || item.type === "dynamic_tool") &&
    isActiveToolStatus(item.status)
  ) {
    let cached = streamingToolStructureCache.get(item);
    if (cached === undefined) {
      const { output: _output, updatedAt: _updatedAt, ...rest } = item;
      cached = rest;
      streamingToolStructureCache.set(item, cached);
    }
    return cached;
  }
  if (item.type === "proposed_plan" && item.streaming) {
    let cached = streamingToolStructureCache.get(item);
    if (cached === undefined) {
      const { markdown: _markdown, updatedAt: _updatedAt, ...rest } = item;
      cached = rest;
      streamingToolStructureCache.set(item, cached);
    }
    return cached;
  }
  if (item.type === "subagent" && isActiveToolStatus(item.status)) {
    let cached = streamingToolStructureCache.get(item);
    if (cached === undefined) {
      const { progress: _progress, updatedAt: _updatedAt, ...rest } = item;
      cached = rest;
      streamingToolStructureCache.set(item, cached);
    }
    return cached;
  }
  return null;
}

export interface ThreadOutlineItem {
  readonly id: TurnItem["id"];
  readonly sourceThreadId: VisibleTurnItem["sourceThreadId"];
  readonly sourceItemId: VisibleTurnItem["sourceItemId"];
  readonly type: TurnItem["type"];
  readonly status: TurnItem["status"];
  readonly runId: TurnItem["runId"];
  readonly ordinal: TurnItem["ordinal"];
  readonly title: TurnItem["title"];
}

export interface ThreadOutline {
  readonly environmentId: ScopedThreadRef["environmentId"];
  readonly threadId: ScopedThreadRef["threadId"];
  readonly title: ThreadStructureThread["title"];
  readonly worktreePath: ThreadStructureThread["worktreePath"];
  readonly items: ReadonlyArray<ThreadOutlineItem>;
}

function threadOutlineItemMatches(
  previous: ThreadOutlineItem | undefined,
  row: ThreadStructureVisibleTurnItem,
): boolean {
  return (
    previous !== undefined &&
    previous.id === row.item.id &&
    previous.sourceThreadId === row.sourceThreadId &&
    previous.sourceItemId === row.sourceItemId &&
    previous.type === row.item.type &&
    previous.status === row.item.status &&
    previous.runId === row.item.runId &&
    previous.ordinal === row.item.ordinal &&
    previous.title === row.item.title
  );
}

function deriveThreadOutline(
  thread: EnvironmentThreadStructure,
  previous?: ThreadOutline | null,
): ThreadOutline {
  const rows = thread.projection.visibleTurnItems;
  const previousItems = previous?.items;
  let items: ThreadOutlineItem[] | undefined =
    previousItems?.length === rows.length ? undefined : new Array<ThreadOutlineItem>(rows.length);
  for (let index = 0; index < rows.length; index += 1) {
    const row = rows[index]!;
    const prior = previousItems?.[index];
    if (threadOutlineItemMatches(prior, row)) {
      if (items) items[index] = prior!;
    } else {
      // Most projection changes do not change the outline. Copy only at the first mismatch.
      items ??= previousItems!.slice();
      items[index] = {
        id: row.item.id,
        sourceThreadId: row.sourceThreadId,
        sourceItemId: row.sourceItemId,
        type: row.item.type,
        status: row.item.status,
        runId: row.item.runId,
        ordinal: row.item.ordinal,
        title: row.item.title,
      };
    }
  }
  const { thread: threadMeta } = thread.projection;
  if (
    previous != null &&
    items === undefined &&
    previous.environmentId === thread.environmentId &&
    previous.threadId === threadMeta.id &&
    previous.title === threadMeta.title &&
    previous.worktreePath === threadMeta.worktreePath
  ) {
    return previous;
  }
  return {
    environmentId: thread.environmentId,
    threadId: threadMeta.id,
    title: threadMeta.title,
    worktreePath: threadMeta.worktreePath,
    items: items ?? previousItems!,
  };
}

// Queued text, attachments and attribution all come from the message, so its identity covers them.
function queueWorkflowStatesEqual(
  left: ThreadQueueWorkflowState,
  right: ThreadQueueWorkflowState,
): boolean {
  return (
    left.activeRun === right.activeRun &&
    left.isHeld === right.isHeld &&
    left.canSendNow === right.canSendNow &&
    left.canPromoteToSteer === right.canPromoteToSteer &&
    left.promoteSkipsCompaction === right.promoteSkipsCompaction &&
    left.queuedRuns.length === right.queuedRuns.length &&
    left.queuedRuns.every(
      (queued, index) =>
        queued.run === right.queuedRuns[index]!.run &&
        queued.message === right.queuedRuns[index]!.message,
    )
  );
}

function toThreadStructureTurnItem(item: TurnItem): ThreadStructureTurnItem {
  if (item.type !== "assistant_message" && item.type !== "reasoning") return item;
  let structure = structureTurnItems.get(item);
  if (structure === undefined) {
    const { text, updatedAt: _updatedAt, ...rest } = item;
    // Older pages can keep an assistant row without its message. Preserve evidence
    // once the row settles without invalidating the quiet projection on every delta.
    structure =
      rest.type === "assistant_message" && !rest.streaming && !isBlankText(text)
        ? { ...rest, hasAssistantText: true }
        : rest;
    structureTurnItems.set(item, structure);
  }
  return structure;
}

function toThreadStructureVisibleTurnItem(
  visibleItem: VisibleTurnItem,
): ThreadStructureVisibleTurnItem {
  const item = toThreadStructureTurnItem(visibleItem.item);
  if (item === visibleItem.item) return visibleItem;
  let structure = structureVisibleTurnItems.get(visibleItem);
  if (structure === undefined) {
    structure = { ...visibleItem, item };
    structureVisibleTurnItems.set(visibleItem, structure);
  }
  return structure;
}

/** Whether the structure kept every field of this row: true for all but streamed items. */
export function isCompleteTurnItemRow(row: ThreadStructureVisibleTurnItem): row is VisibleTurnItem {
  return row.item.type !== "assistant_message" && row.item.type !== "reasoning";
}

// The open thread is marked visited several times while a reply streams. Visit
// state is read from the shell, or from lastVisitedAtAtom while the thread is
// not in the shell index yet, so a mark is not structure.
function toThreadStructureThread(thread: AppThread): ThreadStructureThread {
  const { updatedAt: _updatedAt, lastVisitedAt: _lastVisitedAt, ...structure } = thread;
  return structure;
}

function toThreadStructure(projection: OrchestrationV2ThreadProjection): ThreadStructure {
  const { updatedAt: _updatedAt, ...structure } = projection;
  return {
    ...structure,
    thread: toThreadStructureThread(projection.thread),
    turnItems: projection.turnItems.map(toThreadStructureTurnItem),
    visibleTurnItems: projection.visibleTurnItems.map(toThreadStructureVisibleTurnItem),
  };
}

// Overlays previous's structure on next, so the fields the strip functions
// remove are exactly the ones ignored here.
function sameApartFromStripped<T extends object>(
  same: (left: T, right: T) => boolean,
  previous: T,
  previousStructure: object,
  next: T,
): boolean {
  return (
    Object.keys(previous).length === Object.keys(next).length &&
    same(Object.assign({}, next, previousStructure), next)
  );
}

function sameTurnItemStructure(previous: TurnItem, next: TurnItem): boolean {
  if (previous === next) return true;
  if (previous.id !== next.id || previous.type !== next.type) {
    return false;
  }
  const structure = toThreadStructureTurnItem(previous);
  if (structure !== previous) {
    if (previous.type === "assistant_message" && !previous.streaming) {
      return sameData(structure, toThreadStructureTurnItem(next));
    }
    return sameApartFromStripped(sameData, previous, structure, next);
  }
  const prevTool = toStreamingToolStructure(previous);
  if (prevTool === null) return false;
  const nextTool = toStreamingToolStructure(next);
  return nextTool !== null && sameData(prevTool, nextTool);
}

// A streaming reply's text also lands on its message; readers of that text read the live thread.
function sameMessageStructure(
  previous: OrchestrationV2ConversationMessage,
  next: OrchestrationV2ConversationMessage,
): boolean {
  if (previous === next) return true;
  if (!previous.streaming || !next.streaming || previous.id !== next.id) return false;
  const { text: _text, updatedAt: _updatedAt, ...structure } = previous;
  return sameApartFromStripped(sameData, previous, structure, next);
}

function sameProjectionArray<T>(
  previous: ReadonlyArray<T>,
  next: ReadonlyArray<T>,
  same: (previous: T, next: T) => boolean,
): boolean {
  if (previous === next) return true;
  if (previous.length !== next.length) return false;
  const replacedIndex = getProjectionArrayReplacementIndex(previous, next);
  if (replacedIndex !== undefined) return same(previous[replacedIndex]!, next[replacedIndex]!);
  return previous.every((item, index) => same(item, next[index]!));
}

function sameVisibleTurnItemStructure(before: VisibleTurnItem, after: VisibleTurnItem): boolean {
  return (
    before === after ||
    (before.position === after.position &&
      before.visibility === after.visibility &&
      before.sourceThreadId === after.sourceThreadId &&
      before.sourceItemId === after.sourceItemId &&
      sameTurnItemStructure(before.item, after.item))
  );
}

function isBlankText(text: string): boolean {
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index);
    if (code === 32 || (code >= 9 && code <= 13)) continue;
    if (code < 128 || !/\s/.test(text[index]!)) return false;
  }
  return true;
}

function isStreamingAssistantMessage(visibleItem: VisibleTurnItem): boolean {
  return visibleItem.item.type === "assistant_message" && visibleItem.item.streaming;
}

function sameApartFromStreamedAssistantText(
  before: VisibleTurnItem,
  after: VisibleTurnItem,
): boolean {
  return (
    before === after ||
    (isStreamingAssistantMessage(before) &&
      isStreamingAssistantMessage(after) &&
      sameVisibleTurnItemStructure(before, after))
  );
}

function sameApartFromStreamedTurnText(before: VisibleTurnItem, after: VisibleTurnItem): boolean {
  return (
    before === after ||
    ((before.item.type === "assistant_message" || before.item.type === "reasoning") &&
      before.item.streaming &&
      after.item.type === before.item.type &&
      after.item.streaming &&
      // An empty item stays absent or non-expandable until its first visible text.
      isBlankText(before.item.text) === isBlankText(after.item.text) &&
      sameVisibleTurnItemStructure(before, after))
  );
}

/**
 * Whether `previous` and `next` have the same ThreadStructure: they differ
 * only by text streamed into existing assistant and reasoning items or by a
 * visit mark. The same items exist, with the same status, and every other
 * field is unchanged.
 */
export function sameThreadStructure(
  previous: OrchestrationV2ThreadProjection,
  next: OrchestrationV2ThreadProjection,
): boolean {
  if (previous === next) return true;
  const isIgnoredKey = (key: keyof OrchestrationV2ThreadProjection) =>
    key === "thread" ||
    key === "messages" ||
    key === "turnItems" ||
    key === "visibleTurnItems" ||
    key === "updatedAt";
  for (const key of Object.keys(next) as Array<keyof OrchestrationV2ThreadProjection>) {
    if (isIgnoredKey(key)) continue;
    if (previous[key] !== next[key]) return false;
  }
  for (const key of Object.keys(previous) as Array<keyof OrchestrationV2ThreadProjection>) {
    if (isIgnoredKey(key)) continue;
    if (previous[key] !== next[key]) return false;
  }
  if (
    previous.thread !== next.thread &&
    !sameApartFromStripped(
      sameData,
      previous.thread,
      toThreadStructureThread(previous.thread),
      next.thread,
    )
  ) {
    return false;
  }
  return (
    sameProjectionArray(previous.messages, next.messages, sameMessageStructure) &&
    sameProjectionArray(previous.turnItems, next.turnItems, sameTurnItemStructure) &&
    sameProjectionArray(
      previous.visibleTurnItems,
      next.visibleTurnItems,
      sameVisibleTurnItemStructure,
    )
  );
}

export function createEnvironmentThreadDetailAtoms<E>(
  threadStateAtom: (
    environmentId: ScopedThreadRef["environmentId"],
    threadId: ScopedThreadRef["threadId"],
  ) => Atom.Atom<AsyncResult.AsyncResult<EnvironmentThreadState, E>>,
) {
  const threadStateValueAtomFamily = Atom.family((key: string) => {
    const ref = parseThreadKey(key);
    return Atom.make((get) =>
      AsyncResult.getOrElse(
        get(threadStateAtom(ref.environmentId, ref.threadId)),
        () => EMPTY_ENVIRONMENT_THREAD_STATE,
      ),
    ).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-state-value:${key}`));
  });

  const threadAtomFamily = Atom.family((key: string) => {
    const ref = parseThreadKey(key);
    let previousProjection: OrchestrationV2ThreadProjection | null = null;
    let previousValue: EnvironmentThread | null = null;
    return Atom.make((get) => {
      const projection = Option.getOrNull(get(threadStateValueAtomFamily(key)).data);
      if (projection === previousProjection) return previousValue;
      previousProjection = projection;
      previousValue = projection === null ? null : { environmentId: ref.environmentId, projection };
      return previousValue;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread:${key}`));
  });

  // Streamed assistant and reasoning text replaces an item several times a
  // second. Readers of the thread's structure (runs, requests, which items
  // exist and their status) keep the previous value through those updates.
  const quietThreadAtomFamily = Atom.family((key: string) => {
    let previousProjection: OrchestrationV2ThreadProjection | null = null;
    let previous: EnvironmentThreadStructure | null = null;
    return Atom.make((get) => {
      const next = get(threadAtomFamily(key));
      if (next === null) {
        previousProjection = null;
        previous = null;
      } else if (
        previousProjection === null ||
        !sameThreadStructure(previousProjection, next.projection)
      ) {
        previous = {
          environmentId: next.environmentId,
          projection: toThreadStructure(next.projection),
        };
      }
      // Comparing the latest projection lets consecutive replacements bypass history scans.
      previousProjection = next?.projection ?? null;
      return previous;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-quiet-thread:${key}`));
  });

  // Read from the structure so streamed text does not rescan runs and turn items.
  const usageLimitNoticeRowsAtomFamily = Atom.family((key: string) => {
    let previous: EnvironmentThreadStructure | null = null;
    let value: UsageLimitNoticeRows | null = null;
    return Atom.make((get) => {
      const thread = get(quietThreadAtomFamily(key));
      if (thread !== previous) {
        previous = thread;
        value = thread === null ? null : deriveUsageLimitNoticeRows(thread.projection);
      }
      return value;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-usage-limit-notice:${key}`));
  });

  // Presentation only: the projection keeps every row for other readers.
  const visibleTurnItemsAtomFamily = Atom.family((key: string) => {
    const projectQuestionHistory = createQuestionHistoryProjector();
    let previousRows: OrchestrationV2ThreadProjection["visibleTurnItems"] | null = null;
    let previousNotice: UsageLimitNoticeRows | null = null;
    let previous = EMPTY_VISIBLE_TURN_ITEMS;
    return Atom.make((get): OrchestrationV2ThreadProjection["visibleTurnItems"] => {
      const projection = Option.getOrNull(get(threadStateValueAtomFamily(key)).data);
      if (projection === null) return EMPTY_VISIBLE_TURN_ITEMS;
      const rows = projectQuestionHistory(projection);
      const notice = get(usageLimitNoticeRowsAtomFamily(key));
      if (rows !== previousRows || notice !== previousNotice) {
        previousRows = rows;
        previousNotice = notice;
        previous = withoutUsageLimitNoticeRows(rows, notice);
      }
      return previous;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-visible-turn-items:${key}`));
  });

  const quietVisibleTurnItemsAtomFamily = Atom.family((key: string) => {
    const projectQuestionHistory = createQuestionHistoryProjector<ThreadStructureVisibleTurnItem>();
    return Atom.make((get) => {
      const thread = get(quietThreadAtomFamily(key));
      return thread === null
        ? EMPTY_THREAD_STRUCTURE_TURN_ITEMS
        : projectQuestionHistory(thread.projection);
    }).pipe(
      Atom.setIdleTTL(0),
      Atom.withLabel(`environment-quiet-thread-visible-turn-items:${key}`),
    );
  });

  // Holds while only streamed assistant text moves, so the timeline re-renders on structure;
  // each streaming message reads its text through assistantMessageTextAtom.
  const timelineVisibleTurnItemsAtomFamily = Atom.family((key: string) => {
    let previousInput = EMPTY_VISIBLE_TURN_ITEMS;
    let previous = EMPTY_VISIBLE_TURN_ITEMS;
    return Atom.make((get) => {
      const next = get(visibleTurnItemsAtomFamily(key));
      // Hints link adjacent inputs, but equality is relative to the last published rows.
      const index = getProjectionArrayReplacementIndex(previousInput, next);
      const unchanged =
        index === undefined
          ? sameProjectionArray(previous, next, sameApartFromStreamedAssistantText)
          : sameApartFromStreamedAssistantText(previous[index]!, next[index]!);
      if (!unchanged) previous = next;
      previousInput = next;
      return previous;
    }).pipe(
      Atom.setIdleTTL(0),
      Atom.withLabel(`environment-thread-timeline-visible-turn-items:${key}`),
    );
  });

  // Holds while streamed assistant or reasoning text moves; each streaming row reads
  // assistantMessageTextAtom or reasoningTextAtom directly in O(1).
  const isolatedTimelineVisibleTurnItemsAtomFamily = Atom.family((key: string) => {
    let previousInput = EMPTY_VISIBLE_TURN_ITEMS;
    let previous = EMPTY_VISIBLE_TURN_ITEMS;
    return Atom.make((get) => {
      const next = get(visibleTurnItemsAtomFamily(key));
      const index = getProjectionArrayReplacementIndex(previousInput, next);
      const unchanged =
        index === undefined
          ? sameProjectionArray(previous, next, sameApartFromStreamedTurnText)
          : sameApartFromStreamedTurnText(previous[index]!, next[index]!);
      if (!unchanged) previous = next;
      previousInput = next;
      return previous;
    }).pipe(
      Atom.setIdleTTL(0),
      Atom.withLabel(`environment-thread-isolated-timeline-visible-turn-items:${key}`),
    );
  });

  const makeStreamedItemTextAtomFamily = (
    type: "assistant_message" | "reasoning",
    labelPrefix: string,
  ) =>
    Atom.family((key: string) => {
      const separator = key.lastIndexOf("\u0000");
      const thread = key.slice(0, separator);
      const itemId = key.slice(separator + 1);
      let index = -1;
      return Atom.make((get) => {
        const rows = get(visibleTurnItemsAtomFamily(thread));
        if (index < 0 || rows[index]?.item.id !== itemId) {
          index = rows.findIndex((visibleItem) => visibleItem.item.id === itemId);
        }
        const item = rows[index]?.item;
        return item?.type === type ? item.text : null;
      }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`${labelPrefix}:${key}`));
    });

  const assistantMessageTextAtomFamily = makeStreamedItemTextAtomFamily(
    "assistant_message",
    "environment-thread-assistant-message-text",
  );

  const reasoningTextAtomFamily = makeStreamedItemTextAtomFamily(
    "reasoning",
    "environment-thread-reasoning-text",
  );

  const queueWorkflowAtomFamily = Atom.family((key: string) => {
    let previous: Pick<
      OrchestrationV2ThreadProjection,
      "thread" | "runs" | "messages" | "providerThreads" | "providerSessions" | "providerTurns"
    > | null = null;
    let trackedMessageIds: ReadonlySet<OrchestrationV2ConversationMessage["id"]> = new Set();
    let value: ThreadQueueWorkflowState | null = null;
    return Atom.make((get) => {
      const projection = Option.getOrNull(get(threadStateValueAtomFamily(key)).data);
      if (projection === null) {
        previous = null;
        trackedMessageIds = new Set();
        value = null;
      } else if (
        previous === null ||
        projection.thread !== previous.thread ||
        projection.runs !== previous.runs ||
        projection.messages !== previous.messages ||
        projection.providerThreads !== previous.providerThreads ||
        projection.providerSessions !== previous.providerSessions ||
        projection.providerTurns !== previous.providerTurns
      ) {
        if (
          previous !== null &&
          projection.thread === previous.thread &&
          projection.runs === previous.runs &&
          projection.providerThreads === previous.providerThreads &&
          projection.providerSessions === previous.providerSessions &&
          projection.providerTurns === previous.providerTurns
        ) {
          if (trackedMessageIds.size === 0) {
            previous = { ...previous, messages: projection.messages };
            return value;
          }
          const replacedIndex = getProjectionArrayReplacementIndex(
            previous.messages,
            projection.messages,
          );
          if (replacedIndex !== undefined) {
            const prevMessage = previous.messages[replacedIndex];
            const nextMessage = projection.messages[replacedIndex];
            if (
              !(prevMessage !== undefined && trackedMessageIds.has(prevMessage.id)) &&
              !(nextMessage !== undefined && trackedMessageIds.has(nextMessage.id))
            ) {
              previous = { ...previous, messages: projection.messages };
              return value;
            }
          }
        }
        const next = deriveThreadQueueWorkflowState(projection);
        if (value === null || !queueWorkflowStatesEqual(value, next)) value = next;
        const nextTracked = new Set<OrchestrationV2ConversationMessage["id"]>();
        if (next.activeRun !== null) nextTracked.add(next.activeRun.userMessageId);
        for (const run of projection.runs) {
          if (run.status === "queued") nextTracked.add(run.userMessageId);
        }
        trackedMessageIds = nextTracked;
        const { thread, runs, messages, providerThreads, providerSessions, providerTurns } =
          projection;
        previous = { thread, runs, messages, providerThreads, providerSessions, providerTurns };
      }
      return value;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-queue:${key}`));
  });
  function isInterruptTurnItem(item: TurnItem | undefined): boolean {
    return item?.type === "run_interrupt_request" || item?.type === "run_interrupt_result";
  }

  function turnSubagentsEqual(
    left: ThreadTurnSubagents | null,
    right: ThreadTurnSubagents | null,
  ): boolean {
    if (left === right) return true;
    if (left === null || right === null) return false;
    return (
      left.runId === right.runId &&
      left.turnActive === right.turnActive &&
      left.latestTurn === right.latestTurn &&
      left.liveCount === right.liveCount &&
      left.settledCount === right.settledCount &&
      arrayElementsEqual(left.subagents, right.subagents)
    );
  }

  const runStopAtomFamily = Atom.family((key: string) => {
    let previous: Pick<OrchestrationV2ThreadProjection, "runs" | "turnItems"> | null = null;
    let stop: RunStopPresentation | null = null;
    return Atom.make((get) => {
      const projection = Option.getOrNull(get(threadStateValueAtomFamily(key)).data);
      if (projection === null) {
        previous = null;
        stop = null;
      } else if (
        projection.runs !== previous?.runs ||
        projection.turnItems !== previous?.turnItems
      ) {
        const { runs, turnItems } = projection;
        if (previous !== null && runs === previous.runs) {
          const replacedIndex = getProjectionArrayReplacementIndex(previous.turnItems, turnItems);
          if (
            replacedIndex !== undefined &&
            !isInterruptTurnItem(previous.turnItems[replacedIndex]) &&
            !isInterruptTurnItem(turnItems[replacedIndex])
          ) {
            previous = { runs, turnItems };
            return stop;
          }
        }
        previous = { runs, turnItems };
        const next = presentRunStop(previous);
        if (
          next?.state !== stop?.state ||
          next?.runId !== stop?.runId ||
          next?.requestedAt !== stop?.requestedAt ||
          next?.background !== stop?.background
        )
          stop = next;
      }
      return stop;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-run-stop:${key}`));
  });
  const queuedCountAtomFamily = Atom.family((key: string) => {
    let previous: Pick<OrchestrationV2ThreadProjection, "runs" | "messages"> | null = null;
    let queuedMessageIds: ReadonlySet<OrchestrationV2ConversationMessage["id"]> = new Set();
    let count = 0;
    return Atom.make((get) => {
      const projection = Option.getOrNull(get(threadStateValueAtomFamily(key)).data);
      if (projection === null) {
        previous = null;
        queuedMessageIds = new Set();
        count = 0;
      } else if (projection.runs !== previous?.runs || projection.messages !== previous?.messages) {
        const { runs, messages } = projection;
        if (previous !== null && runs === previous.runs) {
          if (queuedMessageIds.size === 0) {
            previous = { runs, messages };
            return count;
          }
          const replacedIndex = getProjectionArrayReplacementIndex(previous.messages, messages);
          if (replacedIndex !== undefined) {
            const prevMessage = previous.messages[replacedIndex];
            const nextMessage = messages[replacedIndex];
            if (
              !(prevMessage !== undefined && queuedMessageIds.has(prevMessage.id)) &&
              !(nextMessage !== undefined && queuedMessageIds.has(nextMessage.id))
            ) {
              previous = { runs, messages };
              return count;
            }
          }
        }
        const nextIds = new Set<OrchestrationV2ConversationMessage["id"]>();
        for (const run of runs) {
          if (run.status === "queued") nextIds.add(run.userMessageId);
        }
        queuedMessageIds = nextIds;
        previous = { runs, messages };
        count = getUserQueuedThreadRuns(previous).length;
      }
      return count;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-queue-count:${key}`));
  });

  const turnSubagentsAtomFamily = Atom.family((key: string) => {
    let previous: Pick<OrchestrationV2ThreadProjection, "runs" | "subagents"> | null = null;
    let value: ThreadTurnSubagents | null = null;
    return Atom.make((get) => {
      const projection = Option.getOrNull(get(threadStateValueAtomFamily(key)).data);
      if (projection === null) {
        previous = null;
        value = null;
      } else if (
        projection.runs !== previous?.runs ||
        projection.subagents !== previous?.subagents
      ) {
        const { runs, subagents } = projection;
        previous = { runs, subagents };
        const next = deriveThreadTurnSubagents(previous);
        if (!turnSubagentsEqual(value, next)) value = next;
      }
      return value;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-turn-subagents:${key}`));
  });

  const checkpointSummariesAtomFamily = Atom.family((key: string) => {
    let previous: Pick<
      OrchestrationV2ThreadProjection,
      "checkpoints" | "messages" | "runs"
    > | null = null;
    let value = EMPTY_CHECKPOINT_SUMMARIES;
    return Atom.make((get) => {
      const projection = Option.getOrNull(get(threadStateValueAtomFamily(key)).data);
      if (projection === null) {
        previous = null;
        value = EMPTY_CHECKPOINT_SUMMARIES;
      } else if (
        projection.checkpoints !== previous?.checkpoints ||
        projection.runs !== previous?.runs ||
        projection.messages !== previous?.messages
      ) {
        const { checkpoints, messages, runs } = projection;
        if (previous !== null && checkpoints === previous.checkpoints && runs === previous.runs) {
          if (checkpoints.length === 0) {
            previous = { checkpoints, messages, runs };
            return value;
          }
          const replacedIndex = getProjectionArrayReplacementIndex(previous.messages, messages);
          if (replacedIndex !== undefined) {
            const prevMessage = previous.messages[replacedIndex];
            const nextMessage = messages[replacedIndex];
            if (
              prevMessage !== undefined &&
              nextMessage !== undefined &&
              prevMessage.id === nextMessage.id &&
              prevMessage.role === nextMessage.role &&
              prevMessage.runId === nextMessage.runId
            ) {
              previous = { checkpoints, messages, runs };
              return value;
            }
          }
        }
        const next = deriveThreadCheckpointSummaries({ checkpoints, messages, runs });
        if (
          checkpoints !== previous?.checkpoints ||
          next.some(
            (summary, index) =>
              summary.status !== value[index]?.status ||
              summary.assistantMessageId !== value[index]?.assistantMessageId,
          )
        )
          value = next;
        previous = { checkpoints, messages, runs };
      }
      return value;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-checkpoint-summaries:${key}`));
  });

  const lastVisitedAtAtomFamily = Atom.family((key: string) =>
    Atom.make(
      (get) =>
        Option.getOrNull(get(threadStateValueAtomFamily(key)).data)?.thread.lastVisitedAt ?? null,
    ).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-last-visited:${key}`)),
  );
  const updatedAtAtomFamily = Atom.family((key: string) =>
    Atom.make(
      (get) => Option.getOrNull(get(threadStateValueAtomFamily(key)).data)?.updatedAt ?? null,
    ).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-updated-at:${key}`)),
  );
  const worktreePathAtomFamily = Atom.family((key: string) =>
    Atom.make(
      (get) =>
        Option.getOrNull(get(threadStateValueAtomFamily(key)).data)?.thread.worktreePath ?? null,
    ).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-worktree:${key}`)),
  );
  const pendingRequestsAtomFamily = Atom.family((key: string) => {
    let previous: Pick<OrchestrationV2ThreadProjection, "runtimeRequests" | "turnItems"> | null =
      null;
    let previousRawRequests: OrchestrationV2ThreadProjection["runtimeRequests"] | null = null;
    let previousRawTurnItems: OrchestrationV2ThreadProjection["turnItems"] | null = null;
    let previousPendingIds: ReadonlySet<string> = new Set();
    let value: PendingThreadRequests | null = null;
    const isTrackedRequestItem = (item: TurnItem | undefined, ids: ReadonlySet<string>) =>
      item !== undefined &&
      (item.type === "approval_request" || item.type === "user_input_request") &&
      ids.has(item.requestId);
    return Atom.make((get) => {
      const projection = Option.getOrNull(get(threadStateValueAtomFamily(key)).data);
      if (projection === null) {
        previous = null;
        previousRawRequests = null;
        previousRawTurnItems = null;
        previousPendingIds = new Set();
        value = null;
        return value;
      }
      if (previous !== null && projection.runtimeRequests === previousRawRequests) {
        if (previousPendingIds.size === 0 || projection.turnItems === previousRawTurnItems) {
          previousRawTurnItems = projection.turnItems;
          return value;
        }
        if (previousRawTurnItems !== null) {
          const replacedIndex = getProjectionArrayReplacementIndex(
            previousRawTurnItems,
            projection.turnItems,
          );
          if (
            replacedIndex !== undefined &&
            !isTrackedRequestItem(previousRawTurnItems[replacedIndex], previousPendingIds) &&
            !isTrackedRequestItem(projection.turnItems[replacedIndex], previousPendingIds)
          ) {
            previousRawTurnItems = projection.turnItems;
            return value;
          }
        }
      }
      const runtimeRequests = projection.runtimeRequests.filter(
        (request) => request.status === "pending",
      );
      const ids = new Set(runtimeRequests.map((request) => request.id));
      const turnItems =
        ids.size === 0
          ? []
          : projection.turnItems.filter((item) => isTrackedRequestItem(item, ids));
      previousRawRequests = projection.runtimeRequests;
      previousRawTurnItems = projection.turnItems;
      previousPendingIds = ids;
      if (
        previous === null ||
        !arrayElementsEqual(previous.runtimeRequests, runtimeRequests) ||
        !arrayElementsEqual(previous.turnItems, turnItems)
      ) {
        previous = { runtimeRequests, turnItems };
        value = derivePendingThreadRequests(previous);
      }
      return value;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-pending-requests:${key}`));
  });

  const statusAtomFamily = Atom.family((key: string) =>
    Atom.make((get) => get(threadStateValueAtomFamily(key)).status).pipe(
      Atom.setIdleTTL(0),
      Atom.withLabel(`environment-thread-status:${key}`),
    ),
  );
  const sequenceAtomFamily = Atom.family((key: string) =>
    Atom.make((get) => get(threadStateValueAtomFamily(key)).sequence).pipe(
      Atom.setIdleTTL(0),
      Atom.withLabel(`environment-thread-sequence:${key}`),
    ),
  );
  const errorAtomFamily = Atom.family((key: string) =>
    Atom.make((get) => Option.getOrNull(get(threadStateValueAtomFamily(key)).error)).pipe(
      Atom.setIdleTTL(0),
      Atom.withLabel(`environment-thread-error:${key}`),
    ),
  );
  const historyAtomFamily = Atom.family((key: string) =>
    Atom.make((get) => get(threadStateValueAtomFamily(key)).history).pipe(
      Atom.setIdleTTL(0),
      Atom.withLabel(`environment-thread-history:${key}`),
    ),
  );

  const threadOutlineAtomFamily = Atom.family((key: string) => {
    let previous: ThreadOutline | null = null;
    return Atom.make((get) => {
      const thread = get(quietThreadAtomFamily(key));
      if (thread === null) {
        previous = null;
        return null;
      }
      previous = deriveThreadOutline(thread, previous);
      return previous;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-outline:${key}`));
  });

  const workspaceMutationIdAtomFamily = Atom.family((key: string) =>
    Atom.make((get) =>
      deriveWorkspaceMutationId(
        get(quietVisibleTurnItemsAtomFamily(key)),
        get(checkpointSummariesAtomFamily(key)).at(-1)?.completedAt ?? null,
      ),
    ).pipe(Atom.setIdleTTL(0), Atom.withLabel(`environment-thread-workspace-mutation-id:${key}`)),
  );

  return {
    worktreePathAtom: (ref: ScopedThreadRef) => worktreePathAtomFamily(threadKey(ref)),
    workspaceMutationIdAtom: (ref: ScopedThreadRef) =>
      workspaceMutationIdAtomFamily(threadKey(ref)),
    updatedAtAtom: (ref: ScopedThreadRef) => updatedAtAtomFamily(threadKey(ref)),
    lastVisitedAtAtom: (ref: ScopedThreadRef) => lastVisitedAtAtomFamily(threadKey(ref)),
    pendingRequestsAtom: (ref: ScopedThreadRef) => pendingRequestsAtomFamily(threadKey(ref)),
    queueWorkflowAtom: (ref: ScopedThreadRef) => queueWorkflowAtomFamily(threadKey(ref)),
    queuedCountAtom: (ref: ScopedThreadRef) => queuedCountAtomFamily(threadKey(ref)),
    runStopAtom: (ref: ScopedThreadRef) => runStopAtomFamily(threadKey(ref)),
    turnSubagentsAtom: (ref: ScopedThreadRef) => turnSubagentsAtomFamily(threadKey(ref)),
    checkpointSummariesAtom: (ref: ScopedThreadRef) =>
      checkpointSummariesAtomFamily(threadKey(ref)),
    stateAtom: (ref: ScopedThreadRef) => threadStateValueAtomFamily(threadKey(ref)),
    threadAtom: (ref: ScopedThreadRef) => threadAtomFamily(threadKey(ref)),
    quietThreadAtom: (ref: ScopedThreadRef) => quietThreadAtomFamily(threadKey(ref)),
    threadOutlineAtom: (ref: ScopedThreadRef) => threadOutlineAtomFamily(threadKey(ref)),
    visibleTurnItemsAtom: (ref: ScopedThreadRef) => visibleTurnItemsAtomFamily(threadKey(ref)),
    quietVisibleTurnItemsAtom: (ref: ScopedThreadRef) =>
      quietVisibleTurnItemsAtomFamily(threadKey(ref)),
    timelineVisibleTurnItemsAtom: (ref: ScopedThreadRef) =>
      timelineVisibleTurnItemsAtomFamily(threadKey(ref)),
    isolatedTimelineVisibleTurnItemsAtom: (ref: ScopedThreadRef) =>
      isolatedTimelineVisibleTurnItemsAtomFamily(threadKey(ref)),
    assistantMessageTextAtom: (ref: ScopedThreadRef, itemId: string) =>
      assistantMessageTextAtomFamily(`${threadKey(ref)}\u0000${itemId}`),
    reasoningTextAtom: (ref: ScopedThreadRef, itemId: string) =>
      reasoningTextAtomFamily(`${threadKey(ref)}\u0000${itemId}`),
    statusAtom: (ref: ScopedThreadRef) => statusAtomFamily(threadKey(ref)),
    sequenceAtom: (ref: ScopedThreadRef) => sequenceAtomFamily(threadKey(ref)),
    errorAtom: (ref: ScopedThreadRef) => errorAtomFamily(threadKey(ref)),
    historyAtom: (ref: ScopedThreadRef) => historyAtomFamily(threadKey(ref)),
  };
}
