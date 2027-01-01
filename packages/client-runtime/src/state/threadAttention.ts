import type {
  NodeId,
  OrchestrationV2ExecutionNode,
  OrchestrationV2PendingRuntimeRequestSummary,
  OrchestrationV2Run,
  OrchestrationV2RuntimeRequest,
  RunId,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";

import type { PendingSubagentRequest, ThreadStructure } from "./models.ts";

export type RuntimeRequestKind = OrchestrationV2RuntimeRequest["kind"];

const TERMINAL_RUNTIME_STATUSES: ReadonlySet<string> = new Set([
  "completed",
  "interrupted",
  "failed",
  "cancelled",
  "rolled_back",
]);

const ACTIVE_DIRECT_NODE_STATUSES: ReadonlySet<string> = new Set([
  "preparing",
  "starting",
  "running",
  "waiting",
  "compacting",
  "pending",
]);

function isIgnoredRuntimeRequestKind(
  kind: RuntimeRequestKind | string | null | undefined,
): boolean {
  return kind === "auth_refresh" || kind === "dynamic_tool_call";
}

export function isActionableRuntimeRequestKind(
  kind: RuntimeRequestKind | null | undefined,
): kind is Exclude<RuntimeRequestKind, "auth_refresh" | "dynamic_tool_call"> {
  return kind != null && !isIgnoredRuntimeRequestKind(kind);
}

export function isApprovalRuntimeRequestKind(
  kind: RuntimeRequestKind | null | undefined,
): kind is Exclude<RuntimeRequestKind, "auth_refresh" | "dynamic_tool_call" | "user_input"> {
  return isActionableRuntimeRequestKind(kind) && kind !== "user_input";
}

export function isUserInputRuntimeRequestKind(
  kind: RuntimeRequestKind | null | undefined,
): kind is "user_input" {
  return kind === "user_input";
}

export function classifyPendingRuntimeRequest(
  request: Pick<OrchestrationV2PendingRuntimeRequestSummary, "kind"> | null | undefined,
): PendingSubagentRequest | null {
  if (request == null || !isActionableRuntimeRequestKind(request.kind)) return null;
  return request.kind === "user_input" ? "user_input" : "approval";
}

export function hasActionablePendingRuntimeRequest(request: unknown): boolean {
  if (request == null) return false;
  if (typeof request !== "object") return true;
  if ("kind" in request && typeof request.kind === "string") {
    return !isIgnoredRuntimeRequestKind(request.kind);
  }
  return true;
}

function isTerminalRuntimeStatus(status: string): boolean {
  return TERMINAL_RUNTIME_STATUSES.has(status);
}

export interface PendingRuntimeRequestLivenessContext {
  readonly nodesById?: ReadonlyMap<
    NodeId,
    Pick<OrchestrationV2ExecutionNode, "id" | "runId" | "status">
  >;
  readonly runsById?: ReadonlyMap<RunId, Pick<OrchestrationV2Run, "id" | "status">>;
  readonly hasNodes: boolean;
  readonly hasRuns: boolean;
  readonly thread?:
    | Pick<ThreadStructure["thread"], "archivedAt" | "deletedAt" | "modelSelection">
    | undefined;
}

export function buildPendingRuntimeRequestLivenessContext(
  projection: Partial<Pick<ThreadStructure, "nodes" | "runs" | "thread">>,
): PendingRuntimeRequestLivenessContext {
  const nodes = projection.nodes;
  const runs = projection.runs;
  return {
    ...(nodes !== undefined && nodes.length > 0
      ? { nodesById: new Map(nodes.map((node) => [node.id, node] as const)) }
      : {}),
    ...(runs !== undefined && runs.length > 0
      ? { runsById: new Map(runs.map((run) => [run.id, run] as const)) }
      : {}),
    hasNodes: nodes !== undefined,
    hasRuns: runs !== undefined,
    thread: projection.thread,
  };
}

function isActiveGeminiDirectThread(
  thread: PendingRuntimeRequestLivenessContext["thread"],
): boolean {
  if (thread === undefined) return true;
  return (
    thread.archivedAt === null &&
    thread.deletedAt === null &&
    thread.modelSelection.model === "gemini-direct"
  );
}

export function isPendingRuntimeRequestLive(
  request: Pick<
    OrchestrationV2RuntimeRequest,
    "id" | "nodeId" | "kind" | "status" | "responseCapability"
  >,
  context?: PendingRuntimeRequestLivenessContext,
  fallbackRunId?: RunId | null,
): boolean {
  if (request.status !== "pending" || !isActionableRuntimeRequestKind(request.kind)) {
    return false;
  }
  const capability = request.responseCapability.type;
  if (capability === "not_resumable") return true;

  const node = context?.nodesById?.get(request.nodeId);
  const runId = node?.runId ?? fallbackRunId ?? null;
  const run = runId !== null ? context?.runsById?.get(runId) : undefined;

  if (capability === "message") {
    return run?.status !== "rolled_back" && node?.status !== "rolled_back";
  }

  // Ephemeral `live` and `local_approval` requests end once their owning run or node is terminal.
  if (run !== undefined) {
    return !isTerminalRuntimeStatus(run.status);
  }
  if (node !== undefined) {
    if (node.runId !== null) {
      return context?.hasRuns ? false : !isTerminalRuntimeStatus(node.status);
    }
    if (isTerminalRuntimeStatus(node.status)) return false;
    return (
      node.id.startsWith("direct-node:") &&
      ACTIVE_DIRECT_NODE_STATUSES.has(node.status) &&
      isActiveGeminiDirectThread(context?.thread)
    );
  }
  if (context?.hasNodes && context.nodesById !== undefined && context.nodesById.size > 0) {
    return (
      request.id.startsWith("direct-approval:") &&
      (context.thread === undefined ||
        (context.thread.archivedAt === null && context.thread.deletedAt === null))
    );
  }
  return true;
}

function pendingRuntimeRequestPriorityTier(
  request: Pick<OrchestrationV2RuntimeRequest, "kind" | "parentReview">,
): number {
  if (request.kind === "user_input") return 2;
  return request.parentReview?.status === "reviewing" ? 1 : 0;
}

export function comparePendingRuntimeRequests(
  left: Pick<OrchestrationV2RuntimeRequest, "id" | "kind" | "createdAt" | "parentReview">,
  right: Pick<OrchestrationV2RuntimeRequest, "id" | "kind" | "createdAt" | "parentReview">,
): number {
  const tierDiff =
    pendingRuntimeRequestPriorityTier(left) - pendingRuntimeRequestPriorityTier(right);
  if (tierDiff !== 0) return tierDiff;
  const leftMs = DateTime.toEpochMillis(left.createdAt);
  const rightMs = DateTime.toEpochMillis(right.createdAt);
  if (leftMs !== rightMs) return rightMs - leftMs;
  if (left.id === right.id) return 0;
  return left.id > right.id ? -1 : 1;
}

export function selectPendingRuntimeRequest(
  projection: Pick<ThreadStructure, "runtimeRequests"> &
    Partial<Pick<ThreadStructure, "nodes" | "runs" | "thread" | "turnItems">>,
): OrchestrationV2RuntimeRequest | null {
  let context: PendingRuntimeRequestLivenessContext | undefined;
  let winner: OrchestrationV2RuntimeRequest | null = null;
  for (const request of projection.runtimeRequests) {
    if (request.status !== "pending" || !isActionableRuntimeRequestKind(request.kind)) continue;
    context ??= buildPendingRuntimeRequestLivenessContext(projection);
    if (!isPendingRuntimeRequestLive(request, context)) continue;
    if (winner === null || comparePendingRuntimeRequests(request, winner) < 0) {
      winner = request;
    }
  }
  return winner;
}

export function derivePendingRuntimeRequestSummary(
  projection: Pick<ThreadStructure, "runtimeRequests"> &
    Partial<Pick<ThreadStructure, "nodes" | "runs" | "thread" | "turnItems">>,
): OrchestrationV2PendingRuntimeRequestSummary | null {
  const request = selectPendingRuntimeRequest(projection);
  if (request === null) return null;
  let questionPreview: string | undefined;
  if (request.kind === "user_input" && projection.turnItems !== undefined) {
    for (let index = projection.turnItems.length - 1; index >= 0; index--) {
      const item = projection.turnItems[index];
      if (item?.type === "user_input_request" && item.requestId === request.id) {
        const preview = item.questions[0]?.question?.trim();
        if (preview) questionPreview = preview;
        break;
      }
    }
  }
  return {
    id: request.id,
    kind: request.kind,
    createdAt: request.createdAt,
    ...(request.parentReview?.status !== undefined && {
      parentReviewStatus: request.parentReview.status,
    }),
    ...(questionPreview !== undefined && { questionPreview }),
    blocking: request.responseCapability.type !== "message",
  };
}
