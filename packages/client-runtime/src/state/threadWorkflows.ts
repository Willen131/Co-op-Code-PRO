import {
  type ChatAttachment,
  isCompactionCommandMessage,
  type OrchestrationV2ProjectedTurnItem,
  type OrchestrationV2ProviderCapabilities,
} from "@coop-code/contracts";
import { copySorted } from "@coop-code/shared/Array";
import { mFallback, msg } from "gt-i18n";
import type { MFunctionType } from "gt-i18n/types";

import { asyncAnswerRequestId, resolveAsyncAnswer, type AsyncAnswer } from "../userMessage.ts";
import type { ThreadStructure } from "./models.ts";

type Projection = ThreadStructure;
type Run = Projection["runs"][number];
type Message = Projection["messages"][number];
type ProviderSession = Projection["providerSessions"][number];

const ACTIVE_RUN_STATUSES = new Set<Run["status"]>(["preparing", "starting", "running", "waiting"]);
const MERGE_BACK_RUN_STATUSES = new Set<Run["status"]>(["waiting", "completed"]);
const MERGE_BACK_BLOCKING_RUN_STATUSES = new Set<Run["status"]>([
  "preparing",
  "starting",
  "running",
]);

const READ_ONLY_THREAD_TAGS = new Set(["coop:read-only", "read-only"]);

export function isAutomaticQueuedMessage(
  message: Pick<Message, "delegatedCompletion" | "notification"> | undefined,
): boolean {
  return message?.delegatedCompletion !== undefined || message?.notification !== undefined;
}

function isThreadQueueMutable(
  thread: Pick<Projection["thread"], "archivedAt" | "deletedAt" | "tags">,
): boolean {
  return (
    thread.archivedAt == null &&
    thread.deletedAt == null &&
    !thread.tags?.some((tag) => READ_ONLY_THREAD_TAGS.has(tag))
  );
}

function hasValidQueuedRunLinks(
  threadId: Projection["thread"]["id"],
  run: Run,
  message: Message | undefined,
): boolean {
  if (
    run.status !== "queued" ||
    run.activeAttemptId != null ||
    run.rootNodeId != null ||
    (run.threadId !== undefined && run.threadId !== threadId)
  ) {
    return false;
  }
  if (message === undefined) return false;
  return (
    (message.threadId === undefined || message.threadId === threadId) &&
    (message.runId === undefined || message.runId === run.id) &&
    (message.role === undefined || message.role === "user") &&
    message.nodeId == null
  );
}

export interface QueuedThreadRun {
  readonly run: Run;
  readonly text: string;
  readonly attachments: ReadonlyArray<ChatAttachment>;
  readonly messageId: Message["id"];
  readonly context?: Message["context"];
  /** Carries the attribution a sent message shows: automation, agent sender, or guest. */
  readonly message?: Message;
  readonly canCancel: boolean;
  readonly asyncAnswer?: AsyncAnswer;
  readonly canEdit: boolean;
  readonly canReorder: boolean;
}

export interface ThreadQueueWorkflowState {
  readonly activeRun: Run | null;
  readonly queuedRuns: ReadonlyArray<QueuedThreadRun>;
  readonly isHeld: boolean;
  readonly canMutateQueue: boolean;
  readonly canPromoteToSteer: boolean;
  /** The active run is a compaction, so promoting a queued message stops it instead of steering. */
  readonly promoteSkipsCompaction: boolean;
  readonly canSendNow: boolean;
}

export function resolveActiveThreadRun(projection: Pick<Projection, "runs">): Run | null {
  return projection.runs.findLast((run) => ACTIVE_RUN_STATUSES.has(run.status)) ?? null;
}

/**
 * A successfully finished provider turn remains in `waiting` while its
 * checkpoint is captured. Keep that newest turn available for merge-back
 * instead of falling through to an older fully checkpointed run.
 */
export function resolveLatestMergeBackRun(projection: Projection): Run | null {
  const latestProviderFinishedRun = projection.runs.reduce<Run | null>(
    (latest, run) =>
      MERGE_BACK_RUN_STATUSES.has(run.status) && (latest === null || run.ordinal > latest.ordinal)
        ? run
        : latest,
    null,
  );
  if (latestProviderFinishedRun === null) return null;

  const hasNewerActiveRun = projection.runs.some(
    (run) =>
      run.ordinal > latestProviderFinishedRun.ordinal &&
      MERGE_BACK_BLOCKING_RUN_STATUSES.has(run.status),
  );
  return hasNewerActiveRun ? null : latestProviderFinishedRun;
}

function resolveThreadProviderSession(projection: Projection): ProviderSession | null {
  const activeRun = resolveActiveThreadRun(projection);
  const providerThreadId = activeRun?.providerThreadId ?? projection.thread.activeProviderThreadId;
  const activeProviderThread =
    providerThreadId === null
      ? null
      : (projection.providerThreads.find((thread) => thread.id === providerThreadId) ?? null);
  const attachedProviderThread =
    activeProviderThread ??
    projection.providerThreads.find(
      (thread) => thread.appThreadId === projection.thread.id && thread.providerSessionId !== null,
    ) ??
    null;
  const sessionId = attachedProviderThread?.providerSessionId ?? null;
  if (sessionId !== null) {
    return projection.providerSessions.find((session) => session.id === sessionId) ?? null;
  }
  return (
    projection.providerSessions.findLast(
      (session) => session.status !== "stopped" && session.status !== "error",
    ) ?? null
  );
}

export function threadSteersDuringCompaction(projection: Projection | null | undefined): boolean {
  if (projection == null) return false;
  return (
    resolveThreadProviderSession(projection)?.capabilities.turns.activeSteeringDuringCompaction ===
    true
  );
}

export function threadSupportsProviderHandoff(projection: Projection | null | undefined): boolean {
  if (projection == null) return false;
  const session = resolveThreadProviderSession(projection);
  if (session !== null) {
    return session.capabilities.sessions.supportsProviderSwitchingViaHandoff;
  }
  if (resolveActiveThreadRun(projection) !== null) return false;
  if (projection.thread.historyOrigin === "v1_import" || projection.runs.length === 0) return true;

  // Detaching a stopped session removes it from the projection. The server still
  // hands off from saved app history, which needs the source provider thread but
  // not its native ref.
  return projection.providerThreads.some(
    (thread) =>
      thread.id === projection.thread.activeProviderThreadId &&
      thread.appThreadId === projection.thread.id &&
      thread.providerInstanceId === projection.thread.modelSelection.instanceId,
  );
}

function indexQueuedRuns(projection: Pick<Projection, "runs" | "messages">) {
  const queued = projection.runs.filter((run) => run.status === "queued");
  if (queued.length === 0) return { runs: queued, messages: undefined };
  const messages = new Map<Message["id"], Message | undefined>();
  for (const run of queued) messages.set(run.userMessageId, undefined);
  for (const message of projection.messages) {
    if (messages.has(message.id)) messages.set(message.id, message);
  }
  return {
    runs: queued.filter((run) => !isAutomaticQueuedMessage(messages.get(run.userMessageId))),
    messages,
  };
}

export function getUserQueuedThreadRuns(
  projection: Pick<Projection, "runs" | "messages">,
): ReadonlyArray<Run> {
  return indexQueuedRuns(projection).runs;
}

export function deriveThreadQueueWorkflowState(
  projection: Projection,
  resolve: MFunctionType = mFallback,
): ThreadQueueWorkflowState {
  const activeRun = resolveActiveThreadRun(projection);
  const session = resolveThreadProviderSession(projection);
  const capabilities = session?.capabilities.turns;
  const activeMessage = projection.messages.find(
    (message) => message.id === activeRun?.userMessageId,
  );
  const promoteSkipsCompaction =
    activeMessage !== undefined && isCompactionCommandMessage(activeMessage);
  const hasSteerableProviderTurn =
    activeRun?.status === "running" &&
    activeRun.activeAttemptId !== null &&
    projection.providerTurns.some(
      (turn) => turn.runAttemptId === activeRun.activeAttemptId && turn.status === "running",
    );
  const canMutateQueue = isThreadQueueMutable(projection.thread);
  const queue = indexQueuedRuns(projection);
  const questions = new Map<
    string,
    Extract<Projection["turnItems"][number], { type: "user_input_request" }>
  >();
  if (queue.runs.some((run) => asyncAnswerRequestId(run.userMessageId))) {
    for (const item of projection.turnItems) {
      if (
        item.type === "user_input_request" &&
        item.questionAnswer &&
        item.threadId === projection.thread.id
      ) {
        questions.set(item.requestId, item);
      }
    }
  }
  const queuedRuns = copySorted(
    queue.runs,
    (left, right) =>
      (left.queuePosition ?? left.ordinal) - (right.queuePosition ?? right.ordinal) ||
      left.ordinal - right.ordinal,
  ).map((run) => {
    const message = queue.messages?.get(run.userMessageId);
    const requestId = asyncAnswerRequestId(run.userMessageId);
    const asyncAnswer =
      requestId && message
        ? resolveAsyncAnswer(message.id, message.text, questions.get(requestId))
        : undefined;
    const canMutateEntry =
      canMutateQueue && hasValidQueuedRunLinks(projection.thread.id, run, message);
    return {
      run,
      // Display the user's words, retaining the full provider prompt on message.
      text:
        message?.context?.guest?.text ??
        asyncAnswer?.text ??
        message?.text ??
        resolve(msg("Queued message")),
      attachments: message?.attachments ?? [],
      messageId: run.userMessageId,
      ...(message?.context ? { context: message.context } : {}),
      ...(message ? { message } : {}),
      canCancel: canMutateEntry,
      ...(asyncAnswer ? { asyncAnswer } : {}),
      canEdit: canMutateEntry && !requestId && message?.context?.guest === undefined,
      canReorder: canMutateEntry,
    };
  });

  return {
    activeRun,
    queuedRuns,
    isHeld: projection.runs.some((run) => run.status === "queued" && run.queueHeld === true),
    canMutateQueue,
    canSendNow: activeRun === null && canMutateQueue,
    canPromoteToSteer:
      canMutateQueue &&
      (promoteSkipsCompaction ||
        ((activeRun?.status === "preparing" || activeRun?.status === "starting") &&
          (capabilities === undefined ||
            capabilities.supportsActiveSteering ||
            capabilities.supportsSteeringByInterruptRestart)) ||
        (hasSteerableProviderTurn &&
          (capabilities?.supportsActiveSteering === true ||
            capabilities?.supportsSteeringByInterruptRestart === true))),
    promoteSkipsCompaction,
  };
}

export function canForkProjectedAssistantItem(input: {
  readonly projectedItem: OrchestrationV2ProjectedTurnItem;
  readonly capabilities?: OrchestrationV2ProviderCapabilities | undefined;
}): boolean {
  const item = input.projectedItem.item;
  if (item.type !== "assistant_message" || item.runId === null || item.status !== "completed") {
    return false;
  }
  if (input.capabilities === undefined) {
    // Historical and inherited rows may outlive their provider-session record.
    // Keep the portable server-side fallback available when capability evidence
    // is absent; a known incapable provider is rejected below.
    return true;
  }
  const capabilities = input.capabilities;
  const canForkNatively =
    capabilities.threads.canForkThread &&
    capabilities.threads.canForkFromTurn &&
    capabilities.identity.nativeThreadIds === "strong";
  return canForkNatively || capabilities.context.supportsFullThreadHandoff;
}

export function canDetachThreadProviderSession(projection: Projection): boolean {
  const session = resolveThreadProviderSession(projection);
  return session !== null && session.status !== "stopped" && session.status !== "error";
}
