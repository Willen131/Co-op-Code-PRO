import type {
  EnvironmentId,
  ScopedThreadRef,
  ThreadId,
  OrchestrationV2ThreadProjection,
  OrchestrationV2RuntimeRequest,
  OrchestrationV2RuntimeRequestParentReview,
  OrchestrationV2RuntimeRequestResolvedBy,
  OrchestrationV2UserInputQuestion,
  ProviderApprovalFullAccessOverride,
  ProviderApprovalOption,
  ProviderApprovalDecision,
  ProviderRequestKind,
  RuntimeRequestId,
} from "@coop-code/contracts";
import { Atom } from "effect/reactivity";
import { parseThreadKey, threadKey } from "./entities.ts";
import {
  canCombinePendingUserInputAnswers,
  initialCustomValues,
  normalizeSelectedOptionValues,
} from "./pendingUserInput.ts";
import {
  getProjectionArrayReplacementIndex,
  recordProjectionArrayReplacement,
} from "./orchestrationV2Projection.ts";
import type { EnvironmentThreadShell } from "./models.ts";
import * as DateTime from "effect/DateTime";
import type { AtomCommandResult } from "./runtime.ts";
import type { ThreadStructure, ThreadStructureVisibleTurnItem } from "./models.ts";
import {
  buildPendingRuntimeRequestLivenessContext,
  isActionableRuntimeRequestKind,
  isApprovalRuntimeRequestKind,
  isPendingRuntimeRequestLive,
  isUserInputRuntimeRequestKind,
  type PendingRuntimeRequestLivenessContext,
} from "./threadAttention.ts";
import { mFallback, msg } from "gt-i18n";
import type { MFunctionType } from "gt-i18n/types";

export type ApprovalResponder = (
  requestId: RuntimeRequestId,
  decision: ProviderApprovalDecision,
  feedback?: string,
) => Promise<AtomCommandResult<unknown, unknown> | undefined>;

/** Feedback belongs to the displayed request, which may be a native child's tool call. */
export async function sendApprovalFeedback(
  approval: ThreadPendingApproval,
  feedback: string,
  respond: ApprovalResponder,
): Promise<boolean> {
  if (!approval.supportsFeedback || approval.responseCapability !== "live" || !feedback.trim())
    return false;
  return (await respond(approval.requestId, "decline", feedback.trim()))?._tag === "Success";
}

/** Declines every approval a redirect replaces; any one still pending would block the agent. */
export async function declinePendingApprovals(
  approvals: ReadonlyArray<ThreadPendingApproval>,
  respond: ApprovalResponder,
): Promise<boolean> {
  for (const approval of approvals) {
    // A request the provider can no longer answer has nothing to decline.
    if (approval.responseCapability !== "live") continue;
    if ((await respond(approval.requestId, "decline"))?._tag !== "Success") return false;
  }
  return true;
}

export interface ThreadPendingApproval {
  readonly parentReview?: OrchestrationV2RuntimeRequestParentReview;
  readonly requestId: RuntimeRequestId;
  readonly requestKind: ProviderRequestKind;
  readonly createdAt: string;
  readonly detail?: string;
  readonly reason?: string;
  readonly fullAccessOverride?: ProviderApprovalFullAccessOverride;
  readonly appName?: string;
  readonly options?: ReadonlyArray<ProviderApprovalOption>;
  readonly responseCapability: "live" | "not_resumable";
  readonly supportsFeedback?: boolean;
}

export const FULL_ACCESS_OVERRIDE_QUESTION = msg("Why am I being asked this?");

export function fullAccessOverrideExplanation(
  override: ProviderApprovalFullAccessOverride,
  resolve: MFunctionType = mFallback,
): string {
  return override === "ask_rule"
    ? resolve(
        msg(
          "Full access skips approvals, but an ask rule in the agent's own settings matches this action, so it still asks. Remove or narrow that rule to stop these prompts.",
        ),
      )
    : resolve(
        msg(
          "Full access skips approvals, but the agent still stops for a few safety checks of its own that no setting can skip, such as a delete whose path it can't verify. Co-op Code can't turn these off, so check the request and approve it if it's what you expect.",
        ),
      );
}

export interface ThreadUserInputQuestion extends Omit<
  OrchestrationV2UserInputQuestion,
  "multiSelect"
> {
  readonly multiSelect: boolean;
}

export interface ThreadPendingUserInput {
  readonly requestId: RuntimeRequestId;
  readonly createdAt: string;
  readonly questions: ReadonlyArray<ThreadUserInputQuestion>;
  readonly responseCapability: OrchestrationV2RuntimeRequest["responseCapability"]["type"];
  readonly responseMode?: "message";
  readonly dismissible: boolean;
}

// Wire-standard English fallback labels; UI layers match and translate these by decision + raw label.
const LOCAL_APPROVAL_FALLBACK_RAW_LABELS = {
  cancel: "Cancel",
  decline: "Decline",
  accept: "Allow once",
} as const;

const LOCAL_APPROVAL_FALLBACK_OPTIONS: ReadonlyArray<ProviderApprovalOption> = [
  { decision: "cancel", label: LOCAL_APPROVAL_FALLBACK_RAW_LABELS.cancel },
  { decision: "decline", label: LOCAL_APPROVAL_FALLBACK_RAW_LABELS.decline },
  { decision: "accept", label: LOCAL_APPROVAL_FALLBACK_RAW_LABELS.accept },
];

export interface PendingThreadRequests {
  readonly approvals: ReadonlyArray<ThreadPendingApproval>;
  readonly userInputs: ReadonlyArray<ThreadPendingUserInput>;
}

type SeededUserInputDraft = {
  customAnswer?: string;
  selectedOptionValues?: ReadonlyArray<string>;
};

export function seedUserInputDraftAnswers<
  Draft extends {
    readonly customAnswer?: string;
    readonly selectedOptionValues?: ReadonlyArray<string>;
  },
>(
  questions: ReadonlyArray<
    Pick<
      OrchestrationV2UserInputQuestion,
      | "id"
      | "allowCustomAnswer"
      | "allowCustomAnswerWithOptions"
      | "initialAnswer"
      | "initialAnswers"
      | "multiSelect"
    > & {
      readonly options?: OrchestrationV2UserInputQuestion["options"];
    }
  >,
  drafts: Record<string, Draft>,
): Record<string, Draft | SeededUserInputDraft> {
  // Entries, not assignment, so an id such as `__proto__` becomes an own draft.
  const seeds: Array<readonly [string, SeededUserInputDraft]> = [];
  for (const question of questions) {
    if (Object.hasOwn(drafts, question.id)) continue;
    const options = question.options ?? [];
    if (question.multiSelect === true && question.initialAnswers !== undefined) {
      const choice = { ...question, options };
      const selectedOptionValues = normalizeSelectedOptionValues(choice, question.initialAnswers);
      const acceptText =
        canCombinePendingUserInputAnswers(choice) ||
        (selectedOptionValues.length === 0 && question.allowCustomAnswer !== false);
      const custom = acceptText ? initialCustomValues(choice) : [];
      if (selectedOptionValues.length > 0 || custom.length > 0) {
        seeds.push([
          question.id,
          {
            ...(selectedOptionValues.length > 0 && { selectedOptionValues }),
            ...(custom.length > 0 && { customAnswer: custom.join("\n") }),
          },
        ]);
      }
      continue;
    }
    if (question.initialAnswer === undefined) continue;
    if (options.length > 0) {
      const selectedOptionValues = normalizeSelectedOptionValues({ ...question, options }, [
        question.initialAnswer,
      ]);
      if (selectedOptionValues.length > 0) {
        seeds.push([question.id, { selectedOptionValues }]);
        continue;
      }
      if (
        options.some(
          (option) => option.isOther && (option.value ?? option.label) === question.initialAnswer,
        )
      )
        continue;
    }
    if (question.allowCustomAnswer !== false) {
      seeds.push([question.id, { customAnswer: question.initialAnswer }]);
    }
  }
  return seeds.length === 0 ? drafts : { ...drafts, ...Object.fromEntries(seeds) };
}

/** Keys a user-input draft by thread so a thread's resolved requests can be pruned together. */
export function userInputDraftKey(
  environmentId: string,
  threadId: string | null,
  requestId: string | undefined,
): string {
  return JSON.stringify([environmentId, threadId, requestId]);
}

/**
 * Drops the thread's drafts for requests outside `pendingRequestIds`, leaving
 * other threads alone. Returns the input itself when nothing is dropped.
 */
export function pruneResolvedUserInputDrafts<T>(
  draftsByRequestKey: Record<string, T>,
  environmentId: string,
  threadId: string,
  pendingRequestIds: ReadonlyArray<string>,
): Record<string, T> {
  const threadPrefix = `${JSON.stringify([environmentId, threadId]).slice(0, -1)},`;
  const pendingKeys = new Set(
    pendingRequestIds.map((requestId) => userInputDraftKey(environmentId, threadId, requestId)),
  );
  const retained = Object.entries(draftsByRequestKey).filter(
    ([key]) => !key.startsWith(threadPrefix) || pendingKeys.has(key),
  );
  return retained.length === Object.keys(draftsByRequestKey).length
    ? draftsByRequestKey
    : Object.fromEntries(retained);
}

/**
 * Question attachment drafts are keyed `<thread prefix><encoded [requestId, questionId]>`.
 * Returns the keys under `threadPrefix` whose request is outside `pendingRequestIds`.
 */
export function resolvedQuestionDraftKeys(
  keys: Iterable<string>,
  threadPrefix: string,
  pendingRequestIds: ReadonlyArray<string>,
): string[] {
  const pending = new Set(pendingRequestIds);
  const tuplePrefix = encodeURIComponent('["');
  const resolved: string[] = [];
  for (const key of keys) {
    if (!key.startsWith(threadPrefix)) continue;
    const suffix = key.slice(threadPrefix.length);
    if (!suffix.startsWith(tuplePrefix)) continue;
    try {
      const parsed: unknown = JSON.parse(decodeURIComponent(suffix));
      if (
        Array.isArray(parsed) &&
        parsed.length === 2 &&
        typeof parsed[0] === "string" &&
        typeof parsed[1] === "string" &&
        !pending.has(parsed[0])
      ) {
        resolved.push(key);
      }
    } catch {
      // Unrelated keys that happen to share `threadPrefix` are left intact.
    }
  }
  return resolved;
}

export interface ThreadRequestsResolved {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  /** Every request the thread still waits on; drafts for any other request are stale. */
  readonly pendingRequestIds: ReadonlyArray<RuntimeRequestId>;
  /** Requests that closed without an answer (cancelled or expired), so typed drafts were never sent. */
  readonly unansweredRequestIds: ReadonlyArray<RuntimeRequestId>;
}

const threadRequestsResolvedListeners = new Set<(event: ThreadRequestsResolved) => void>();

/**
 * Clients register draft pruners once at module level. Thread state announces
 * when its synchronized projection first lands and whenever a request leaves
 * pending, wherever the resolution came from (another device, interrupt, turn end).
 */
export function onThreadRequestsResolved(
  listener: (event: ThreadRequestsResolved) => void,
): () => void {
  threadRequestsResolvedListeners.add(listener);
  return () => threadRequestsResolvedListeners.delete(listener);
}

function notifyThreadRequestsResolved(event: ThreadRequestsResolved): void {
  for (const listener of threadRequestsResolvedListeners) {
    try {
      listener(event);
    } catch (error) {
      // A failing pruner must neither stop the others nor break thread sync.
      queueMicrotask(() => {
        throw error;
      });
    }
  }
}

/**
 * Tracks one thread's announced pending requests. Feed it the runtime requests
 * of each authoritative projection; it notifies on the first one and whenever an
 * announced request is no longer pending. New requests alone stay quiet.
 */
export function makeThreadRequestsResolvedAnnouncer(
  environmentId: EnvironmentId,
  threadId: ThreadId,
) {
  let announced: ReadonlySet<RuntimeRequestId> | null = null;
  return (
    runtimeRequests: ReadonlyArray<
      Pick<OrchestrationV2ThreadProjection["runtimeRequests"][number], "id" | "status">
    >,
  ) => {
    const pendingRequestIds = runtimeRequests.flatMap((request) =>
      request.status === "pending" ? [request.id] : [],
    );
    const pending = new Set(pendingRequestIds);
    const resolvedSome = announced === null || [...announced].some((id) => !pending.has(id));
    announced = pending;
    if (!resolvedSome) return;
    const unansweredRequestIds = runtimeRequests.flatMap((request) =>
      request.status === "cancelled" || request.status === "expired" ? [request.id] : [],
    );
    notifyThreadRequestsResolved({
      environmentId,
      threadId,
      pendingRequestIds,
      unansweredRequestIds,
    });
  };
}

export function derivePendingThreadRequests(
  projection: Pick<ThreadStructure, "runtimeRequests" | "turnItems"> &
    Partial<Pick<ThreadStructure, "nodes" | "runs" | "thread">>,
): PendingThreadRequests {
  type UserInputTurnItem = Extract<
    ThreadStructure["turnItems"][number],
    { readonly type: "user_input_request" }
  >;
  type ApprovalTurnItem = Extract<
    ThreadStructure["turnItems"][number],
    { readonly type: "approval_request" }
  >;

  let livenessContext: PendingRuntimeRequestLivenessContext | undefined;
  let pendingRequests: OrchestrationV2RuntimeRequest[] | undefined;
  let neededUserInputIds: Set<RuntimeRequestId> | undefined;
  let neededApprovalIds: Set<RuntimeRequestId> | undefined;

  for (const request of projection.runtimeRequests) {
    if (request.status !== "pending" || !isActionableRuntimeRequestKind(request.kind)) {
      continue;
    }
    livenessContext ??= buildPendingRuntimeRequestLivenessContext(projection);
    if (!isPendingRuntimeRequestLive(request, livenessContext)) {
      continue;
    }
    (pendingRequests ??= []).push(request);
    if (isUserInputRuntimeRequestKind(request.kind)) {
      (neededUserInputIds ??= new Set()).add(request.id);
    } else {
      (neededApprovalIds ??= new Set()).add(request.id);
    }
  }

  // Fast path: skip scanning turnItems entirely when there are no actionable pending requests.
  if (pendingRequests === undefined) {
    return { approvals: [], userInputs: [] };
  }

  const userInputItems =
    neededUserInputIds !== undefined ? new Map<RuntimeRequestId, UserInputTurnItem>() : undefined;
  const approvalItems =
    neededApprovalIds !== undefined ? new Map<RuntimeRequestId, ApprovalTurnItem>() : undefined;
  let remaining = (neededUserInputIds?.size ?? 0) + (neededApprovalIds?.size ?? 0);

  for (let index = projection.turnItems.length - 1; index >= 0 && remaining > 0; index--) {
    const candidate = projection.turnItems[index]!;
    if (
      candidate.type === "user_input_request" &&
      neededUserInputIds?.has(candidate.requestId) &&
      !userInputItems!.has(candidate.requestId)
    ) {
      userInputItems!.set(candidate.requestId, candidate);
      remaining--;
    } else if (
      candidate.type === "approval_request" &&
      neededApprovalIds?.has(candidate.requestId) &&
      !approvalItems!.has(candidate.requestId)
    ) {
      approvalItems!.set(candidate.requestId, candidate);
      remaining--;
    }
  }

  const approvals: ThreadPendingApproval[] = [];
  const userInputs: ThreadPendingUserInput[] = [];

  for (const request of pendingRequests) {
    const responseCapability = request.responseCapability.type;
    if (isUserInputRuntimeRequestKind(request.kind)) {
      const item = userInputItems?.get(request.id);
      if (item === undefined) continue;
      if (!isPendingRuntimeRequestLive(request, livenessContext, item.runId)) continue;
      userInputs.push({
        requestId: request.id,
        createdAt: DateTime.formatIso(request.createdAt),
        questions: item.questions.map((question) => ({
          ...question,
          multiSelect: question.multiSelect ?? false,
        })),
        responseCapability,
        dismissible:
          item.responseMode === "message" ||
          responseCapability === "message" ||
          responseCapability === "live",
        ...(item.responseMode === "message" || responseCapability === "message"
          ? { responseMode: "message" as const }
          : {}),
      });
      continue;
    }

    if (!isApprovalRuntimeRequestKind(request.kind)) continue;
    const item = approvalItems?.get(request.id);
    if (item !== undefined && !isPendingRuntimeRequestLive(request, livenessContext, item.runId)) {
      continue;
    }
    const options =
      item?.options !== undefined
        ? item.options
        : responseCapability === "local_approval"
          ? LOCAL_APPROVAL_FALLBACK_OPTIONS
          : undefined;
    approvals.push({
      ...(request.parentReview !== undefined && { parentReview: request.parentReview }),
      requestId: request.id,
      requestKind: request.kind,
      createdAt: DateTime.formatIso(request.createdAt),
      ...(item?.prompt ? { detail: item.prompt } : {}),
      ...(item?.reason ? { reason: item.reason } : {}),
      ...(item?.fullAccessOverride ? { fullAccessOverride: item.fullAccessOverride } : {}),
      ...(item?.appName ? { appName: item.appName } : {}),
      ...(options !== undefined ? { options } : {}),
      responseCapability:
        responseCapability === "live" || responseCapability === "local_approval"
          ? "live"
          : "not_resumable",
      ...(request.responseCapability.type === "live" && request.responseCapability.supportsFeedback
        ? { supportsFeedback: true }
        : {}),
    });
  }

  return { approvals, userInputs };
}

export interface ResolvedApprovalAudit {
  readonly decision?: ProviderApprovalDecision;
  readonly feedback?: string;
  readonly resolvedBy?: OrchestrationV2RuntimeRequestResolvedBy;
  readonly resolutionReason?: string;
  readonly resolvedAt: string | null;
}

export function deriveResolvedApprovalAudits(
  runtimeRequests: ReadonlyArray<OrchestrationV2RuntimeRequest>,
): ReadonlyMap<RuntimeRequestId, ResolvedApprovalAudit> {
  const audits = new Map<RuntimeRequestId, ResolvedApprovalAudit>();
  for (const request of runtimeRequests) {
    if (request.status !== "resolved" || !isApprovalRuntimeRequestKind(request.kind)) {
      continue;
    }
    const { decision, feedback, resolvedBy, resolutionReason, resolvedAt } = request;
    audits.set(request.id, {
      ...(decision !== undefined && { decision }),
      ...(feedback !== undefined && { feedback }),
      ...(resolvedBy !== undefined && { resolvedBy }),
      ...(resolutionReason !== undefined && { resolutionReason }),
      resolvedAt: resolvedAt === null ? null : DateTime.formatIso(resolvedAt),
    });
  }
  return audits;
}

export function createQuestionHistoryProjector<
  Row extends ThreadStructureVisibleTurnItem =
    OrchestrationV2ThreadProjection["visibleTurnItems"][number],
>() {
  type Rows = ReadonlyArray<Row>;
  type Requests = OrchestrationV2ThreadProjection["runtimeRequests"];
  let previousRows: Rows | undefined;
  let previousRequests: Requests | undefined;
  let previousResult: Rows | undefined;
  let overlayCount = 0;
  let byId = new Map<RuntimeRequestId, Requests[number]>();
  const cache = new WeakMap<Row, { request: Requests[number]; row: Row }>();
  const projectRow = (row: Row): Row => {
    const item = row.item;
    if (item.type !== "user_input_request" || item.questionAnswer) return row;
    const request = byId.get(item.requestId);
    if (request?.status !== "resolved" || request.answers === undefined) return row;
    const cached = cache.get(row);
    const next: Row =
      cached?.request === request
        ? cached.row
        : {
            ...row,
            item: {
              ...item,
              questionAnswer: {
                requestId: request.id,
                answers: request.answers,
                attachmentsByQuestionId: {},
                questionTextById: Object.fromEntries(
                  item.questions.map((question) => [question.id, question.question]),
                ),
              },
            },
          };
    cache.set(row, { request, row: next });
    return next;
  };
  const projectRows = (rows: Rows): Rows => {
    overlayCount = 0;
    let result: Row[] | undefined;
    for (const [index, row] of rows.entries()) {
      const next = projectRow(row);
      if (next !== row) {
        overlayCount++;
        result ??= rows.slice(0, index);
      }
      result?.push(next);
    }
    return result ?? rows;
  };
  return (projection: {
    readonly visibleTurnItems: Rows;
    readonly runtimeRequests: Requests;
  }): Rows => {
    const { visibleTurnItems: rows, runtimeRequests: requests } = projection;
    const sameRequests = requests === previousRequests;
    if (rows === previousRows && sameRequests && previousResult) return previousResult;
    if (!sameRequests) byId = new Map(requests.map((request) => [request.id, request]));
    const replacedIndex =
      sameRequests && previousRows !== undefined
        ? getProjectionArrayReplacementIndex(previousRows, rows)
        : undefined;
    if (replacedIndex !== undefined && previousRows && previousResult) {
      const row = rows[replacedIndex]!;
      const next = projectRow(row);
      if (previousResult[replacedIndex] !== previousRows[replacedIndex]) overlayCount--;
      if (next !== row) overlayCount++;
      if (overlayCount === 0) {
        if (previousResult !== previousRows) {
          recordProjectionArrayReplacement(previousResult, rows, replacedIndex);
        }
        previousResult = rows;
      } else {
        const result = previousResult.slice();
        result[replacedIndex] = next;
        recordProjectionArrayReplacement(previousResult, result, replacedIndex);
        previousResult = result;
      }
    } else {
      previousResult = projectRows(rows);
    }
    previousRows = rows;
    previousRequests = requests;
    return previousResult;
  };
}

export interface ChildThreadApproval {
  readonly thread: ScopedThreadRef;
  readonly title: string;
  readonly approval: ThreadPendingApproval;
}

export function createChildThreadApprovalsAtom(input: {
  readonly childThreadInputsAtom: (
    ref: ScopedThreadRef,
  ) => Atom.Atom<ReadonlyArray<EnvironmentThreadShell>>;
  readonly pendingRequestsAtom: (ref: ScopedThreadRef) => Atom.Atom<PendingThreadRequests | null>;
}) {
  const family = Atom.family((key: string) => {
    let previous: ReadonlyArray<ChildThreadApproval> = [];
    return Atom.make((get) => {
      const next = get(input.childThreadInputsAtom(parseThreadKey(key))).flatMap((child) => {
        if (!child.hasPendingApprovals) return [];
        const thread = { environmentId: child.environmentId, threadId: child.id };
        // Only children asking for approval need a detail subscription.
        return (get(input.pendingRequestsAtom(thread))?.approvals ?? []).map((approval) => ({
          thread,
          title: child.title,
          approval,
        }));
      });
      if (
        next.length === previous.length &&
        next.every((entry, index) => {
          const old = previous[index]!;
          return (
            old.approval === entry.approval &&
            old.title === entry.title &&
            threadKey(old.thread) === threadKey(entry.thread)
          );
        })
      )
        return previous;
      previous = next;
      return next;
    });
  });
  const empty = Atom.make<ReadonlyArray<ChildThreadApproval>>([]);
  return (ref: ScopedThreadRef | null) => (ref === null ? empty : family(threadKey(ref)));
}
