import type {
  OrchestrationV2Checkpoint,
  OrchestrationV2ConversationMessage,
  OrchestrationV2ProjectedTurnItem,
  OrchestrationV2Subagent,
  OrchestrationV2ThreadProjection,
  RunId,
} from "@coop-code/contracts";

export type ThreadHistoryMeta = {
  readonly historyCursor: string | null;
  readonly hasMoreHistory: boolean;
  readonly loading: boolean;
  readonly error: string | null;
  readonly expanded: boolean;
  readonly latestLocalTurnOrdinal: number | null;
};

export const EMPTY_THREAD_HISTORY_META: ThreadHistoryMeta = {
  historyCursor: null,
  hasMoreHistory: false,
  loading: false,
  error: null,
  expanded: false,
  latestLocalTurnOrdinal: null,
};

export function isActiveHistoryRequestCursor(
  requestCursor: string,
  history: { readonly historyCursor: string | null },
): boolean {
  return history.historyCursor === requestCursor;
}

export function clearActiveHistoryLoading(
  requestCursor: string,
  history: ThreadHistoryMeta,
): ThreadHistoryMeta {
  if (!isActiveHistoryRequestCursor(requestCursor, history) || !history.loading) {
    return history;
  }
  return { ...history, loading: false };
}

function projectedItemKey(row: OrchestrationV2ProjectedTurnItem): string {
  return `${row.sourceThreadId}:${row.sourceItemId}`;
}

function renumberVisible(
  rows: ReadonlyArray<OrchestrationV2ProjectedTurnItem>,
): OrchestrationV2ProjectedTurnItem[] {
  let firstMismatch = -1;
  for (let i = 0; i < rows.length; i += 1) {
    if (rows[i]!.position !== i) {
      firstMismatch = i;
      break;
    }
  }
  if (firstMismatch === -1) return rows as OrchestrationV2ProjectedTurnItem[];
  const next = rows.slice();
  for (let i = firstMismatch; i < next.length; i += 1) {
    const row = next[i]!;
    if (row.position !== i) next[i] = { ...row, position: i };
  }
  return next;
}

// A page is a contiguous history range, so current rows before its first
// visible row are older than the page start and new page rows sit just
// before the next row both lists share.
function interleavePage(
  current: ReadonlyArray<OrchestrationV2ProjectedTurnItem>,
  page: ReadonlyArray<OrchestrationV2ProjectedTurnItem>,
  pageKeys: ReadonlySet<string>,
): OrchestrationV2ProjectedTurnItem[] {
  const currentKeys = new Array<string>(current.length);
  const currentIndex = new Map<string, number>();
  for (let i = 0; i < current.length; i += 1) {
    const key = projectedItemKey(current[i]!);
    currentKeys[i] = key;
    currentIndex.set(key, i);
  }
  const merged: OrchestrationV2ProjectedTurnItem[] = [];
  let pending: OrchestrationV2ProjectedTurnItem[] = [];
  let next = 0;
  const emitCurrentThrough = (end: number) => {
    for (; next < end; next += 1) {
      if (!pageKeys.has(currentKeys[next]!)) merged.push(current[next]!);
    }
  };
  for (let i = 0; i < page.length; i += 1) {
    const row = page[i]!;
    const index = currentIndex.get(projectedItemKey(row));
    if (index === undefined) {
      pending.push(row);
      continue;
    }
    emitCurrentThrough(index + 1);
    for (let p = 0; p < pending.length; p += 1) merged.push(pending[p]!);
    merged.push(row);
    pending = [];
  }
  for (let p = 0; p < pending.length; p += 1) merged.push(pending[p]!);
  emitCurrentThrough(current.length);
  return merged;
}

// History pages carry message bodies on turn items only. Keep the existing
// message records (including live edits) and insert gaps in visible order.
function mergeHistoryMessages(
  projection: OrchestrationV2ThreadProjection,
  visible: readonly OrchestrationV2ProjectedTurnItem[],
  pageKeys: ReadonlySet<string>,
) {
  const { messages } = projection;
  const held = new Map(messages.map((message, index) => [message.id, index]));
  const merged: OrchestrationV2ConversationMessage[] = [];
  let next = 0;
  let added = false;
  for (const row of visible) {
    const { item } = row;
    if (
      row.visibility !== "local" ||
      row.sourceThreadId !== projection.thread.id ||
      (item.type !== "assistant_message" && item.type !== "user_message")
    )
      continue;
    const index = held.get(item.messageId);
    if (index !== undefined) {
      while (next <= index) merged.push(messages[next++]!);
      continue;
    }
    if (!pageKeys.has(projectedItemKey(row)) || item.textOmitted) continue;
    held.set(item.messageId, -1);
    added = true;
    merged.push({
      id: item.messageId,
      threadId: item.threadId,
      runId: item.runId,
      nodeId: item.nodeId,
      text: item.text,
      attachments: item.attachments ?? [],
      createdAt: item.startedAt ?? item.updatedAt,
      updatedAt: item.updatedAt,
      ...(item.type === "assistant_message"
        ? {
            role: "assistant" as const,
            createdBy: "agent" as const,
            creationSource: "provider" as const,
            streaming: item.streaming,
          }
        : {
            role: "user" as const,
            createdBy: item.createdBy,
            creationSource: item.creationSource,
            streaming: false,
            context: item.context,
            scheduledTaskId: item.scheduledTaskId,
            senderThreadId: item.senderThreadId,
            linkedSender: item.linkedSender,
            idleCompaction: item.idleCompaction,
            workflowScript: item.workflowScript,
          }),
    });
  }
  if (!added) return messages;
  while (next < messages.length) merged.push(messages[next++]!);
  return merged;
}

export function mergeOlderHistoryIntoProjection(
  projection: OrchestrationV2ThreadProjection,
  olderItems: ReadonlyArray<OrchestrationV2ProjectedTurnItem>,
  work?: { readonly anchorId: string; readonly nextCursor: string | null },
): OrchestrationV2ThreadProjection {
  if (olderItems.length === 0 && work === undefined) {
    return projection;
  }

  const start =
    work === undefined
      ? -1
      : projection.visibleTurnItems.findIndex((row) => row.sourceItemId === work.anchorId);
  const anchor = projection.visibleTurnItems[start];
  const deferred = anchor?.item.deferredWork;
  if (work !== undefined && deferred === undefined) return projection;
  const currentByKey = new Map<string, OrchestrationV2ProjectedTurnItem>();
  for (let i = 0; i < projection.visibleTurnItems.length; i += 1) {
    const row = projection.visibleTurnItems[i]!;
    currentByKey.set(projectedItemKey(row), row);
  }
  const turnItemById = new Map<string, OrchestrationV2ProjectedTurnItem["item"]>();
  for (let i = 0; i < projection.turnItems.length; i += 1) {
    const item = projection.turnItems[i]!;
    turnItemById.set(String(item.id), item);
  }
  const pageKeys = new Set<string>();
  const page: OrchestrationV2ProjectedTurnItem[] = [];
  let rolledBack: Set<RunId> | undefined;
  let checkpoints: Map<OrchestrationV2Checkpoint["id"], OrchestrationV2Checkpoint> | undefined;
  for (const pageRow of olderItems) {
    if (
      work &&
      anchor &&
      deferred &&
      (pageRow.sourceThreadId !== anchor.sourceThreadId ||
        pageRow.item.ordinal < anchor.item.ordinal ||
        pageRow.item.ordinal > deferred.lastOrdinal)
    )
      continue;
    const key = projectedItemKey(pageRow);
    if (pageKeys.has(key)) continue;
    let row = currentByKey.get(key) ?? pageRow;
    if (
      !currentByKey.has(key) &&
      (row.visibility === "local" || row.sourceThreadId === projection.thread.id)
    ) {
      const currentItem = turnItemById.get(String(row.sourceItemId));
      // Hidden live items stay hidden. Snapshots also retain interrupt requests and
      // pending request cards outside the visible window; their history page shows them.
      if (currentItem !== undefined) {
        if (
          currentItem.type !== "run_interrupt_request" &&
          currentItem.type !== "approval_request" &&
          currentItem.type !== "user_input_request"
        )
          continue;
        row = { ...row, item: currentItem };
      }
      // A rollback can finish while a request for previously unloaded rows is in flight.
      rolledBack ??= new Set(
        projection.runs.filter((run) => run.status === "rolled_back").map((run) => run.id),
      );
      if (row.item.runId !== null && rolledBack.has(row.item.runId)) continue;
      if (row.item.type === "checkpoint") {
        checkpoints ??= new Map(projection.checkpoints.map((cp) => [cp.id, cp]));
        const cp = checkpoints.get(row.item.checkpointId);
        if (cp !== undefined) {
          if (cp.status === "stale" || (cp.runId !== null && rolledBack.has(cp.runId))) continue;
          const { filesTotal: _total, filesOmitted: _omitted, ...item } = row.item;
          row = {
            ...row,
            item: {
              ...item,
              files: cp.files,
              ...(cp.filesTotal === undefined ? {} : { filesTotal: cp.filesTotal }),
            },
          };
        }
      }
    }
    pageKeys.add(key);
    page.push(row);
    if (
      (row.visibility === "local" || row.sourceThreadId === projection.thread.id) &&
      !turnItemById.has(String(row.sourceItemId))
    )
      turnItemById.set(String(row.sourceItemId), row.item);
  }
  if (page.length === 0 && work === undefined) return projection;
  let visible: OrchestrationV2ProjectedTurnItem[];
  if (work && anchor && deferred) {
    let end = start + 1;
    while (end < projection.visibleTurnItems.length) {
      const row = projection.visibleTurnItems[end]!;
      if (
        row.sourceThreadId !== anchor.sourceThreadId ||
        row.visibility === "synthetic" ||
        row.item.ordinal > deferred.lastOrdinal
      )
        break;
      end += 1;
    }
    const item = { ...anchor.item };
    if (work.nextCursor === null) delete item.deferredWork;
    else item.deferredWork = { ...deferred, cursor: work.nextCursor };
    const updated = { ...anchor, item };
    const section = [
      ...page,
      ...projection.visibleTurnItems
        .slice(start, end)
        .filter((row) => !pageKeys.has(projectedItemKey(row))),
    ];
    const ordered = section
      .map((row) => (row.sourceItemId === anchor.sourceItemId ? updated : row))
      .sort((left, right) => left.item.ordinal - right.item.ordinal);
    visible = [
      ...projection.visibleTurnItems.slice(0, start),
      ...ordered,
      ...projection.visibleTurnItems.slice(end),
    ];
    if (anchor.visibility === "local") turnItemById.set(String(updated.item.id), updated.item);
  } else {
    visible = interleavePage(projection.visibleTurnItems, page, pageKeys);
  }
  const messages = page.some(
    ({ item }) => item.type === "assistant_message" || item.type === "user_message",
  )
    ? mergeHistoryMessages(projection, visible, pageKeys)
    : projection.messages;
  if (
    visible.length === projection.visibleTurnItems.length &&
    visible.every((row, index) => row === projection.visibleTurnItems[index])
  )
    return messages === projection.messages ? projection : { ...projection, messages };
  return {
    ...projection,
    messages,
    turnItems: [...turnItemById.values()],
    visibleTurnItems: renumberVisible(visible),
  };
}

/** Adds the records of older subagents; a record already held is newer and stays. */
export function mergeOlderSubagentsIntoProjection(
  projection: OrchestrationV2ThreadProjection,
  olderSubagents: ReadonlyArray<OrchestrationV2Subagent> | undefined,
): OrchestrationV2ThreadProjection {
  const held = new Set(projection.subagents.map((agent) => agent.id));
  const added = olderSubagents?.filter((agent) => !held.has(agent.id)) ?? [];
  if (added.length === 0) return projection;
  return { ...projection, subagents: [...added, ...projection.subagents] };
}

export function applyHistoryPageMeta(
  current: ThreadHistoryMeta,
  page: {
    readonly nextCursor: string | null;
    readonly hasMoreHistory: boolean;
  },
): ThreadHistoryMeta {
  return {
    historyCursor: page.nextCursor,
    hasMoreHistory: page.hasMoreHistory,
    loading: false,
    error: null,
    expanded: true,
    latestLocalTurnOrdinal: current.latestLocalTurnOrdinal,
  };
}

export function shouldShowLoadEarlierControl(history: ThreadHistoryMeta): boolean {
  return history.hasMoreHistory || history.error !== null;
}
