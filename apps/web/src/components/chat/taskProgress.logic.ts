import {
  hasQuotaFallbackThreadTag,
  isOrchestrationV2WorkActive,
  parseQuotaFallbackModelThreadTag,
  parseRelayIndexThreadTag,
  parseRelayRootThreadTag,
  type EnvironmentId,
  type MessageId,
  type NodeId,
  type OrchestrationV2LaunchPhase,
  type OrchestrationV2PlanStep,
  type OrchestrationV2RunStatus,
  type OrchestrationV2Subagent,
  type OrchestrationV2TurnItemStatus,
  type RunId,
  type ThreadId,
} from "@coop-code/contracts";
import type { ToolCallVisibility } from "@coop-code/contracts/settings";
import { unwrapCoopGatewayToolCall } from "@coop-code/shared/mcpToolPrewarm";
import {
  extractPlanPayload,
  formatPlanToolSummary,
  mergePlanInputPayloads,
  normalizeOptionalPlanStepStatus,
  normalizePlanStepStatus,
  normalizePlanToolName,
  parsePlanRecord,
  stripPlanToolActionPrefix,
  toOrchestrationPlanStepStatus,
  type CanonicalPlanToolName,
} from "@coop-code/shared/planToolNormalizer";
import { commandIndicatesFailure } from "@coop-code/shared/toolOutput";
import { useCallback, useMemo } from "react";
import type { TaskProgressDeferredWork } from "./useTaskProgressWorkHistory";
import * as DateTime from "effect/DateTime";
import type { ThreadPendingApproval } from "@coop-code/client-runtime/state/thread-requests";
import type {
  ThreadStructure,
  ThreadStructureTurnItem,
} from "@coop-code/client-runtime/state/models";
import { workEntryHiddenByToolCallVisibility } from "@coop-code/client-runtime/work-log/presentation";
import type { TaskPlanItem, TaskPlanState, TaskStepStatus } from "./taskPlan.types";

export type { TaskPlanItem, TaskPlanState, TaskStepStatus } from "./taskPlan.types";

const SUMMARY_TAIL_STEP_RE =
  /(汇报|总结|汇总|结论|报告|分析结果|整理结果|输出结果|回复|回答|复盘|说明|反馈)|\b(summar(?:y|ize|ise)|report|conclud(?:e|ing)|conclusion|present|respond|response|answer|final(?:ize|ise)?|analysis\s+results?|wrap[\s-]?up)\b/i;

function normalizeTaskPlanTool(toolName: string | null | undefined): CanonicalPlanToolName | null {
  if (!toolName) return null;
  const stripped = stripPlanToolActionPrefix(toolName).toLowerCase();
  if (!stripped) return null;
  // Reject non-namespaced single identifiers like "my_task_plan" while preserving mcp_* and coop-code variants.
  if (
    !stripped.includes("/") &&
    !stripped.includes(":") &&
    !stripped.includes(".") &&
    !stripped.includes("__") &&
    !stripped.startsWith("mcp_") &&
    !stripped.startsWith("coop-code") &&
    !stripped.startsWith("coop_code") &&
    stripped !== "task_plan" &&
    /(?:_|-)task_plan$/.test(stripped)
  ) {
    return null;
  }
  return normalizePlanToolName(toolName);
}

export function isPlanManagementTool(toolName: string | null | undefined): boolean {
  return normalizeTaskPlanTool(toolName) !== null;
}

function isDelegateFallbackTool(toolName: string | null | undefined): boolean {
  if (!toolName) return false;
  const canonical = stripPlanToolActionPrefix(toolName)
    .toLowerCase()
    .split(/[/:.]|__/)
    .at(-1);
  return canonical === "api_delegate" || canonical === "expert_api_activity";
}

function asRecord(value: unknown): Record<string, unknown> | null {
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed.startsWith("{")) return null;
    try {
      const parsed: unknown = JSON.parse(trimmed);
      return typeof parsed === "object" && parsed !== null && !Array.isArray(parsed)
        ? (parsed as Record<string, unknown>)
        : null;
    } catch {
      return null;
    }
  }
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function readString(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

function readId(value: unknown): string | undefined {
  if (typeof value === "number" && Number.isFinite(value)) return String(value);
  return readString(value);
}

function hasSidechainMetadata(value: unknown): boolean {
  const record = asRecord(value);
  if (!record) return false;
  if (
    readString(record.parent_tool_use_id) !== undefined ||
    readString(record.parentToolUseId) !== undefined ||
    record.isSidechain === true ||
    record.is_sidechain === true
  ) {
    return true;
  }
  const meta = asRecord(record.metadata) ?? asRecord(record._meta);
  if (!meta) return false;
  return (
    readString(meta.parent_tool_use_id) !== undefined ||
    readString(meta.parentToolUseId) !== undefined ||
    meta.isSidechain === true ||
    meta.is_sidechain === true
  );
}

function isSidechainPlanItem(item: ThreadStructureTurnItem): boolean {
  if (item.parentItemId !== null && item.parentItemId !== undefined) return true;
  if (hasSidechainMetadata(item)) return true;
  if (item.type === "dynamic_tool") {
    if (hasSidechainMetadata(item.input)) return true;
    const parsedInput = parsePlanRecord(item.input);
    if (parsedInput && hasSidechainMetadata(parsedInput)) return true;
  }
  return false;
}

function applySequentialCompensation(
  steps: TaskPlanItem[],
  previousStatuses: ReadonlyMap<string, TaskStepStatus>,
  explicitInProgressCount: number,
): void {
  if (explicitInProgressCount !== 1) return;
  let newlyActiveIndex = -1;
  for (let i = 0; i < steps.length; i++) {
    const step = steps[i]!;
    if (step.status === "in_progress" && previousStatuses.get(step.id) !== "in_progress") {
      newlyActiveIndex = i;
    }
  }
  if (newlyActiveIndex <= 0) return;
  for (let i = 0; i < newlyActiveIndex; i++) {
    const prev = steps[i]!;
    if (prev.status === "in_progress") {
      steps[i] = { ...prev, status: "completed" };
    }
  }
}

function applyCompletionCloseout(
  steps: TaskPlanItem[],
  runStatus: TaskProgressStatus | null | undefined,
  isStreaming: boolean,
  hasFinalAssistantText: boolean,
): TaskPlanItem[] {
  if (runStatus !== "completed" || isStreaming || steps.length === 0) return steps;
  const closed = steps.map((step) =>
    step.status === "in_progress" ? { ...step, status: "completed" as const } : step,
  );
  if (!hasFinalAssistantText) return closed;
  let pendingCount = 0;
  let pendingIndex = -1;
  for (let i = 0; i < closed.length; i++) {
    if (closed[i]!.status === "pending") {
      pendingCount++;
      pendingIndex = i;
    }
  }
  if (pendingCount === 1 && pendingIndex === closed.length - 1) {
    const tail = closed[pendingIndex]!;
    if (SUMMARY_TAIL_STEP_RE.test(tail.title)) {
      closed[pendingIndex] = { ...tail, status: "completed" };
    }
  }
  return closed;
}

function planStepsFromOrchestration(steps: readonly OrchestrationV2PlanStep[]): TaskPlanItem[] {
  return steps.map((step) => ({
    id: step.id,
    title: step.text,
    status: normalizePlanStepStatus(step.status),
  }));
}

function applyOrchestrationPlanSteps(
  existing: readonly TaskPlanItem[],
  steps: readonly OrchestrationV2PlanStep[],
): TaskPlanItem[] {
  const byId = new Map(existing.map((step) => [step.id, step]));
  return steps.map((step) => {
    const prev = byId.get(step.id);
    const keepMeta = prev !== undefined && prev.title === step.text;
    return {
      id: step.id,
      title: step.text,
      status: normalizePlanStepStatus(step.status),
      ...(keepMeta && prev.detail ? { detail: prev.detail } : {}),
      ...(keepMeta && prev.activeForm ? { activeForm: prev.activeForm } : {}),
    };
  });
}

function planStatusRank(status: TaskStepStatus): number {
  if (status === "completed") return 3;
  if (status === "failed" || status === "stopped") return 2;
  if (status === "in_progress") return 1;
  return 0;
}

function isMoreCompletePlan(
  candidate: readonly TaskPlanItem[],
  current: readonly TaskPlanItem[],
): boolean {
  if (candidate.length === 0) return false;
  if (current.length === 0) return true;
  const candidateDone = candidate.filter((step) => step.status === "completed").length;
  const currentDone = current.filter((step) => step.status === "completed").length;
  if (candidateDone !== currentDone) return candidateDone > currentDone;
  if (candidate.length !== current.length) return candidate.length > current.length;
  const candidateRank = candidate.reduce((sum, step) => sum + planStatusRank(step.status), 0);
  const currentRank = current.reduce((sum, step) => sum + planStatusRank(step.status), 0);
  return candidateRank > currentRank;
}

function planItemsToOrchestrationSteps(steps: readonly TaskPlanItem[]): OrchestrationV2PlanStep[] {
  return steps.map((step) => ({
    id: step.id,
    text: step.title,
    status: toOrchestrationPlanStepStatus(step.status),
  }));
}

type DynamicToolTurnItem = Extract<ThreadStructureTurnItem, { type: "dynamic_tool" }>;

type PlanDynamicToolInput = Pick<DynamicToolTurnItem, "toolName" | "title"> & {
  readonly input?: unknown;
  readonly output?: unknown;
};

interface PlanDynamicToolView {
  readonly toolName: string | null;
  readonly title: string | null;
  readonly input?: unknown;
  readonly output?: unknown;
}

function unwrapPlanDynamicToolItem(item: PlanDynamicToolInput): PlanDynamicToolView {
  const toolCandidate = item.toolName ? stripPlanToolActionPrefix(item.toolName) : undefined;
  const titleCandidate =
    item.title && item.title !== item.toolName ? stripPlanToolActionPrefix(item.title) : undefined;
  const unwrapped =
    unwrapCoopGatewayToolCall(toolCandidate, item.input) ??
    unwrapCoopGatewayToolCall(titleCandidate, item.input);
  if (!unwrapped || unwrapped.isHelp) return item;
  if (normalizeTaskPlanTool(unwrapped.tool) === null) return item;
  return {
    toolName: unwrapped.tool,
    title: unwrapped.tool,
    input: unwrapped.args ?? item.input,
    output: item.output,
  };
}

function resolvePlanToolName(item: PlanDynamicToolInput): CanonicalPlanToolName | null {
  const resolved = unwrapPlanDynamicToolItem(item);
  return normalizeTaskPlanTool(resolved.toolName) ?? normalizeTaskPlanTool(resolved.title);
}

function isPlanManagementDynamicToolItem(item: PlanDynamicToolInput): boolean {
  return resolvePlanToolName(item) !== null;
}

export function extractTaskPlanToolSummary(
  item: Pick<DynamicToolTurnItem, "toolName" | "title" | "input" | "output">,
): string | null {
  const resolved = unwrapPlanDynamicToolItem(item);
  const canonical =
    normalizeTaskPlanTool(resolved.toolName) ?? normalizeTaskPlanTool(resolved.title);
  if (!canonical) return null;
  const payload = extractPlanPayload({
    toolName: resolved.toolName,
    title: resolved.title,
    input: resolved.input,
    output: resolved.output,
  });
  if (payload) return payload.toolSummary;
  const record = mergePlanInputPayloads(resolved.input, resolved.output);
  const explicit =
    readString(record?.toolSummary) ??
    readString(record?.summary) ??
    readString(record?.explanation);
  return explicit ?? formatPlanToolSummary([]);
}

function normalizeStepTitleKey(title: string): string {
  return title.trim().replace(/\s+/g, " ").toLowerCase();
}

function mergeTaskPlanSteps(
  existing: readonly TaskPlanItem[],
  entries: readonly unknown[],
): { steps: TaskPlanItem[]; explicitInProgress: number } {
  const steps = [...existing];
  const indexById = new Map<string, number>();
  const indexByTitle = new Map<string, number>();
  const rebuildIndexes = () => {
    indexById.clear();
    indexByTitle.clear();
    for (let i = 0; i < steps.length; i++) {
      const step = steps[i]!;
      if (!indexById.has(step.id)) indexById.set(step.id, i);
      const key = normalizeStepTitleKey(step.title);
      if (!indexByTitle.has(key)) indexByTitle.set(key, i);
    }
  };
  rebuildIndexes();
  let explicitInProgress = 0;
  let nextAutoId = steps.length + 1;
  const allocateUniqueId = (preferred: string): string => {
    if (!indexById.has(preferred)) return preferred;
    while (indexById.has(String(nextAutoId))) nextAutoId++;
    const allocated = String(nextAutoId);
    nextAutoId++;
    return allocated;
  };
  for (let idx = 0; idx < entries.length; idx++) {
    const obj = asRecord(entries[idx]);
    if (!obj) continue;
    const explicitId = readId(obj.id);
    const title =
      readString(obj.title) ??
      readString(obj.text) ??
      readString(obj.content) ??
      readString(obj.step);
    const detail = readString(obj.detail) ?? readString(obj.description);
    const activeForm = readString(obj.activeForm);
    const rawStatus = readString(obj.status)?.toLowerCase();
    const titleKey = title ? normalizeStepTitleKey(title) : undefined;
    const existingIndex =
      explicitId !== undefined
        ? (indexById.get(explicitId) ?? -1)
        : titleKey !== undefined
          ? (indexByTitle.get(titleKey) ?? -1)
          : (indexById.get(String(idx + 1)) ?? -1);
    if (rawStatus === "skipped") {
      if (existingIndex >= 0) {
        steps.splice(existingIndex, 1);
        rebuildIndexes();
      }
      continue;
    }
    const status = normalizeOptionalPlanStepStatus(obj.status);
    if (status === "in_progress") explicitInProgress++;
    if (existingIndex >= 0) {
      const current = steps[existingIndex]!;
      const titleChanged = title !== undefined && title !== current.title;
      steps[existingIndex] = {
        ...current,
        ...(title ? { title } : {}),
        ...(detail ? { detail } : {}),
        ...(activeForm ? { activeForm } : {}),
        ...(status ? { status } : {}),
      };
      if (titleChanged) rebuildIndexes();
    } else if (title) {
      const id = explicitId ?? allocateUniqueId(String(idx + 1));
      const nextIndex = steps.length;
      steps.push({
        id,
        title,
        status: status ?? "pending",
        ...(detail ? { detail } : {}),
        ...(activeForm ? { activeForm } : {}),
      });
      if (!indexById.has(id)) indexById.set(id, nextIndex);
      if (titleKey !== undefined && !indexByTitle.has(titleKey)) {
        indexByTitle.set(titleKey, nextIndex);
      }
    }
  }
  return { steps, explicitInProgress };
}

function delegateFallbackSteps(items: readonly DynamicToolTurnItem[]): TaskPlanItem[] {
  return items.map((item, idx) => {
    const record = asRecord(item.input);
    const title =
      readString(record?.display_title) ??
      readString(record?.displayTitle) ??
      readString(item.expertTitle) ??
      readString(record?.title) ??
      readString(item.title) ??
      item.toolName ??
      `Step ${idx + 1}`;
    const status = isTaskInProgress(item.status)
      ? "in_progress"
      : normalizePlanStepStatus(item.status);
    return { id: item.id, title, status };
  });
}

function snapshotStepStatuses(steps: readonly TaskPlanItem[]): Map<string, TaskStepStatus> {
  const map = new Map<string, TaskStepStatus>();
  for (const step of steps) map.set(step.id, step.status);
  return map;
}

function applyPlanToolItem(
  item: DynamicToolTurnItem,
  state: { steps: TaskPlanItem[]; nextTaskCreateId: number },
  preResolved?: {
    readonly resolved: PlanDynamicToolView;
    readonly canonical: CanonicalPlanToolName;
  },
): boolean {
  const resolved = preResolved ? preResolved.resolved : unwrapPlanDynamicToolItem(item);
  const canonical = preResolved
    ? preResolved.canonical
    : (normalizeTaskPlanTool(resolved.toolName) ?? normalizeTaskPlanTool(resolved.title));
  if (!canonical) return false;
  if (canonical === "task_plan") {
    const record = mergePlanInputPayloads(resolved.input, resolved.output);
    const rawEntries = record
      ? Array.isArray(record.steps)
        ? record.steps
        : Array.isArray(record.todos)
          ? record.todos
          : Array.isArray(record.plan)
            ? record.plan
            : null
      : null;
    if (
      rawEntries &&
      readString(record?.mode)?.toLowerCase() === "merge" &&
      state.steps.length > 0
    ) {
      const parsed = mergeTaskPlanSteps(state.steps, rawEntries);
      if (parsed.explicitInProgress === 1) {
        const prevStatuses = snapshotStepStatuses(state.steps);
        state.steps = parsed.steps;
        applySequentialCompensation(state.steps, prevStatuses, 1);
      } else {
        state.steps = parsed.steps;
      }
      return true;
    }
  }
  if (
    canonical === "task_plan" ||
    canonical === "todowrite" ||
    canonical === "update_plan" ||
    canonical === "update_steps"
  ) {
    const payload = extractPlanPayload({
      toolName: resolved.toolName,
      title: resolved.title,
      input: resolved.input,
      output: resolved.output,
    });
    if (!payload) return false;
    if (payload.steps.length === 0) {
      if (payload.hadSkipped && state.steps.length > 0) {
        state.steps = [];
        return true;
      }
      return false;
    }
    const prevStatuses =
      payload.explicitInProgress === 1 ? snapshotStepStatuses(state.steps) : undefined;
    state.steps = [...payload.steps];
    if (prevStatuses) applySequentialCompensation(state.steps, prevStatuses, 1);
    return true;
  }
  const record = mergePlanInputPayloads(resolved.input);
  if (!record) return false;
  if (canonical === "taskcreate") {
    const title =
      readString(record.subject) ??
      readString(record.title) ??
      readString(record.content) ??
      readString(record.description);
    if (!title) return false;
    const outputRecord = mergePlanInputPayloads(resolved.output);
    const explicitId =
      readId(record.id) ??
      readId(record.taskId) ??
      readId(outputRecord?.id) ??
      readId(outputRecord?.taskId);
    const id = explicitId ?? String(state.nextTaskCreateId++);
    const rawDetail = readString(record.description) ?? readString(record.detail);
    const detail = rawDetail && rawDetail !== title ? rawDetail : undefined;
    const activeForm = readString(record.activeForm);
    const status = normalizePlanStepStatus(record.status);
    const prevStatuses = status === "in_progress" ? snapshotStepStatuses(state.steps) : undefined;
    state.steps.push({
      id,
      title,
      status,
      ...(detail ? { detail } : {}),
      ...(activeForm ? { activeForm } : {}),
    });
    if (prevStatuses) applySequentialCompensation(state.steps, prevStatuses, 1);
    return true;
  }
  if (canonical === "taskupdate") {
    const rawId = readId(record.taskId) ?? readId(record.id);
    if (!rawId) return false;
    const normalizedId = rawId.startsWith("#") ? rawId.slice(1) : rawId;
    const index = state.steps.findIndex((step) => step.id === rawId || step.id === normalizedId);
    const rawTaskStatus = readString(record.status)?.toLowerCase();
    if (rawTaskStatus === "deleted" || rawTaskStatus === "skipped") {
      if (index >= 0) state.steps.splice(index, 1);
      return true;
    }
    if (index < 0) return false;
    const explicitStatus = normalizeOptionalPlanStepStatus(record.status);
    const title = readString(record.subject) ?? readString(record.title);
    const detail = readString(record.description) ?? readString(record.detail);
    const activeForm = readString(record.activeForm);
    const prevStatuses =
      explicitStatus === "in_progress" ? snapshotStepStatuses(state.steps) : undefined;
    const step = state.steps[index]!;
    state.steps[index] = {
      ...step,
      ...(title ? { title } : {}),
      ...(detail ? { detail } : {}),
      ...(activeForm ? { activeForm } : {}),
      ...(explicitStatus ? { status: explicitStatus } : {}),
    };
    if (prevStatuses) applySequentialCompensation(state.steps, prevStatuses, 1);
    return true;
  }
  return false;
}

export interface DeriveTaskPlanStateInput {
  readonly baseSteps?: readonly TaskPlanItem[];
  readonly turnItems?: readonly ThreadStructureTurnItem[];
  readonly planSteps?: readonly OrchestrationV2PlanStep[];
  readonly runStatus?: TaskProgressStatus | null;
  readonly isStreaming?: boolean;
  readonly hasFinalAssistantText?: boolean;
  readonly updatedAt?: number;
}

function turnItemTimestamp(item: ThreadStructureTurnItem): number {
  if (
    (item.type === "todo_list" || item.type === "dynamic_tool") &&
    "updatedAt" in item &&
    item.updatedAt
  ) {
    return DateTime.toEpochMillis(item.updatedAt);
  }
  if (item.startedAt) return DateTime.toEpochMillis(item.startedAt);
  if ("updatedAt" in item && item.updatedAt) return DateTime.toEpochMillis(item.updatedAt);
  return 0;
}

function assistantItemHasFinalText(
  item: Extract<ThreadStructureTurnItem, { type: "assistant_message" }>,
): boolean {
  if (item.streaming) return false;
  if ("text" in item && typeof item.text === "string") {
    return item.text.trim().length > 0 || item.textOmitted === true;
  }
  return item.textOmitted === true || item.hasAssistantText === true;
}

function orderTurnItemsByTimestamp(items: readonly ThreadStructureTurnItem[] | undefined): {
  readonly items: readonly ThreadStructureTurnItem[];
  readonly times: readonly number[];
} {
  if (!items || items.length === 0) return { items: [], times: [] };
  const n = items.length;
  if (n === 1) return { items, times: [turnItemTimestamp(items[0]!)] };
  const times = new Array<number>(n);
  let sorted = true;
  let prevTime = -Infinity;
  let prevOrdinal = -Infinity;
  for (let i = 0; i < n; i++) {
    const item = items[i]!;
    const time = turnItemTimestamp(item);
    times[i] = time;
    if (sorted && (time < prevTime || (time === prevTime && item.ordinal < prevOrdinal))) {
      sorted = false;
    }
    prevTime = time;
    prevOrdinal = item.ordinal;
  }
  if (sorted) return { items, times };
  if (n <= 16) {
    const sortedItems = items.slice();
    for (let i = 1; i < n; i++) {
      const curItem = sortedItems[i]!;
      const curTime = times[i]!;
      let j = i - 1;
      while (j >= 0) {
        const jTime = times[j]!;
        if (jTime < curTime || (jTime === curTime && sortedItems[j]!.ordinal <= curItem.ordinal)) {
          break;
        }
        sortedItems[j + 1] = sortedItems[j]!;
        times[j + 1] = jTime;
        j -= 1;
      }
      sortedItems[j + 1] = curItem;
      times[j + 1] = curTime;
    }
    return { items: sortedItems, times };
  }
  const order = new Array<number>(n);
  for (let i = 0; i < n; i++) order[i] = i;
  order.sort((a, b) => times[a]! - times[b]! || items[a]!.ordinal - items[b]!.ordinal);
  const sortedItems = new Array<ThreadStructureTurnItem>(n);
  const sortedTimes = new Array<number>(n);
  for (let i = 0; i < n; i++) {
    const idx = order[i]!;
    sortedItems[i] = items[idx]!;
    sortedTimes[i] = times[idx]!;
  }
  return { items: sortedItems, times: sortedTimes };
}

export function deriveTaskPlanState(input: DeriveTaskPlanStateInput): TaskPlanState {
  const { items: sortedItems, times: sortedTimes } = orderTurnItemsByTimestamp(input.turnItems);
  const state = {
    steps: input.baseSteps ? [...input.baseSteps] : ([] as TaskPlanItem[]),
    nextTaskCreateId: 1,
  };
  let hasExplicitPlan = state.steps.length > 0;
  let latestPlanItemAt = -Infinity;
  let latestUpdatedAt = input.updatedAt;
  let inferredStreaming = false;
  let inferredAssistantText = false;
  const delegateItems: DynamicToolTurnItem[] = [];

  for (let i = 0; i < sortedItems.length; i++) {
    const item = sortedItems[i]!;
    if (item.type === "assistant_message") {
      if (item.streaming) inferredStreaming = true;
      else if (assistantItemHasFinalText(item)) {
        inferredAssistantText = true;
      }
      continue;
    }
    if (item.type === "reasoning" || item.type === "proposed_plan") {
      if (item.streaming) inferredStreaming = true;
      continue;
    }
    if (item.type === "todo_list") {
      if (isSidechainPlanItem(item)) continue;
      if (item.steps.length > 0) {
        state.steps = applyOrchestrationPlanSteps(state.steps, item.steps);
        hasExplicitPlan = true;
        const itemAt = sortedTimes[i]!;
        latestPlanItemAt = Math.max(latestPlanItemAt, itemAt);
        latestUpdatedAt = Math.max(latestUpdatedAt ?? -Infinity, itemAt);
      }
      continue;
    }
    if (item.type === "dynamic_tool") {
      if (isSidechainPlanItem(item)) continue;
      const resolved = unwrapPlanDynamicToolItem(item);
      const canonical =
        normalizeTaskPlanTool(resolved.toolName) ?? normalizeTaskPlanTool(resolved.title);
      if (canonical !== null) {
        if (applyPlanToolItem(item, state, { resolved, canonical })) {
          hasExplicitPlan = true;
          const itemAt = sortedTimes[i]!;
          latestPlanItemAt = Math.max(latestPlanItemAt, itemAt);
          latestUpdatedAt = Math.max(latestUpdatedAt ?? -Infinity, itemAt);
        }
        continue;
      }
      if (isDelegateFallbackTool(item.toolName)) {
        delegateItems.push(item);
      }
    }
  }

  if (input.planSteps && input.planSteps.length > 0) {
    if (!hasExplicitPlan) {
      state.steps = planStepsFromOrchestration(input.planSteps);
      hasExplicitPlan = true;
    } else {
      const inputAt =
        input.updatedAt !== undefined && Number.isFinite(input.updatedAt)
          ? input.updatedAt
          : undefined;
      if (inputAt !== undefined && inputAt > latestPlanItemAt) {
        state.steps = applyOrchestrationPlanSteps(state.steps, input.planSteps);
        latestUpdatedAt = Math.max(latestUpdatedAt ?? -Infinity, inputAt);
      } else if (
        (inputAt === undefined || inputAt === latestPlanItemAt) &&
        state.steps.length > 0
      ) {
        const candidate = applyOrchestrationPlanSteps(state.steps, input.planSteps);
        if (isMoreCompletePlan(candidate, state.steps)) {
          state.steps = candidate;
        }
      }
    }
  }
  if (!hasExplicitPlan && delegateItems.length >= 2) {
    state.steps = delegateFallbackSteps(delegateItems);
    for (const item of delegateItems) {
      latestUpdatedAt = Math.max(
        latestUpdatedAt ?? -Infinity,
        DateTime.toEpochMillis(item.updatedAt),
      );
    }
  }

  const finalSteps = applyCompletionCloseout(
    state.steps,
    input.runStatus,
    input.isStreaming ?? inferredStreaming,
    input.hasFinalAssistantText ?? inferredAssistantText,
  );
  return {
    steps: finalSteps,
    ...(latestUpdatedAt !== undefined && Number.isFinite(latestUpdatedAt)
      ? { updatedAt: latestUpdatedAt }
      : {}),
  };
}

export type TaskProgressStatus = OrchestrationV2RunStatus | OrchestrationV2TurnItemStatus;

export function isTaskInProgress(status: TaskProgressStatus): boolean {
  return (
    status === "preparing" ||
    status === "starting" ||
    status === "queued" ||
    isOrchestrationV2WorkActive(status)
  );
}

export function isSubagentInProgress(
  child: Pick<OrchestrationV2Subagent, "status" | "completedAt">,
): boolean {
  return child.completedAt === null && isTaskInProgress(child.status);
}

export type Activity = Extract<
  ThreadStructureTurnItem,
  {
    type:
      | "command_execution"
      | "file_change"
      | "file_search"
      | "web_search"
      | "dynamic_tool"
      | "subagent"
      | "compaction";
  }
>;

export function taskActivityStatus(item: Activity, stepStatus?: TaskProgressStatus) {
  if (
    stepStatus !== undefined &&
    stepStatus !== "running" &&
    stepStatus !== "waiting" &&
    isTaskInProgress(item.status)
  ) {
    // A step can finish before its tool reports an outcome.
    return null;
  }
  return item.type === "command_execution" &&
    item.status === "completed" &&
    commandIndicatesFailure(item)
    ? "failed"
    : item.status;
}

export interface TaskProgress {
  readonly deferredWork?: TaskProgressDeferredWork;
  readonly previousPlan?: boolean;
  readonly phase?: "reasoning" | "assistant_message" | "waiting";
  readonly launchPhase?: OrchestrationV2LaunchPhase;
  readonly activity: Activity | null;
  readonly approvalDetail: string | null;
  readonly status: TaskProgressStatus | null;
  readonly waitingForApproval: boolean;
  readonly steps: readonly OrchestrationV2PlanStep[];
  readonly plan?: TaskPlanState;
  readonly planSteps?: readonly TaskPlanItem[];
  readonly stepActivities: ReadonlyMap<string, readonly Activity[]>;
  readonly subagents: readonly OrchestrationV2Subagent[];
  readonly experts: ReadonlyArray<{
    readonly id: string;
    readonly title: string | null;
    readonly model?: string;
    readonly status: OrchestrationV2TurnItemStatus;
    readonly activity: string | null;
  }>;
}

type Todo = Extract<ThreadStructureTurnItem, { type: "todo_list" }>;
type Plan = Extract<ThreadStructure["plans"][number], { kind: "todo_list" }>;
type Node = ThreadStructure["nodes"][number];
type Run = Pick<
  ThreadStructure["runs"][number],
  | "id"
  | "userMessageId"
  | "status"
  | "launchPhase"
  | "completedAt"
  | "manualContinuationOfRunId"
  | "usageLimitContinuationOfRunId"
  | "restartContinuationOfRunId"
  | "delegatedCompletion"
  | "freshContext"
>;
type TaskProgressMessageInput = Pick<
  ThreadStructure["messages"][number],
  "id" | "role" | "runId" | "streaming" | "text"
> & {
  readonly delegatedCompletion?: { readonly parentRunId: RunId } | undefined;
};

interface TaskProgressMessageSummary {
  readonly finalAssistantRunIds: readonly RunId[];
  readonly wakeParents: readonly (readonly [MessageId, RunId])[];
}

const EMPTY_MESSAGE_SUMMARY: TaskProgressMessageSummary = {
  finalAssistantRunIds: [],
  wakeParents: [],
};

const NON_WHITESPACE_RE = /\S/;

function summarizeTaskProgressMessages(
  messages: readonly TaskProgressMessageInput[] | undefined,
): TaskProgressMessageSummary {
  if (!messages || messages.length === 0) return EMPTY_MESSAGE_SUMMARY;
  const seenRuns = new Set<RunId>();
  const finalAssistantRunIds: RunId[] = [];
  const wakeParents: (readonly [MessageId, RunId])[] = [];
  for (const message of messages) {
    if (message.delegatedCompletion) {
      wakeParents.push([message.id, message.delegatedCompletion.parentRunId]);
    }
    if (
      message.role === "assistant" &&
      message.runId &&
      !message.streaming &&
      !seenRuns.has(message.runId) &&
      NON_WHITESPACE_RE.test(message.text)
    ) {
      seenRuns.add(message.runId);
      finalAssistantRunIds.push(message.runId);
    }
  }
  if (finalAssistantRunIds.length === 0 && wakeParents.length === 0) {
    return EMPTY_MESSAGE_SUMMARY;
  }
  return { finalAssistantRunIds, wakeParents };
}

export function serializeTaskProgressMessageSummary(
  messages: readonly TaskProgressMessageInput[] | undefined,
): string {
  const summary = summarizeTaskProgressMessages(messages);
  if (summary === EMPTY_MESSAGE_SUMMARY) return "";
  return JSON.stringify([summary.finalAssistantRunIds, summary.wakeParents]);
}

function parseTaskProgressMessageSummary(key: string): TaskProgressMessageSummary {
  if (!key) return EMPTY_MESSAGE_SUMMARY;
  const [finalAssistantRunIds, wakeParents] = JSON.parse(key) as [
    readonly RunId[],
    readonly (readonly [MessageId, RunId])[],
  ];
  return { finalAssistantRunIds, wakeParents };
}

type ProgressSource = Pick<ThreadStructure, "plans" | "turnItems" | "nodes" | "subagents"> & {
  readonly runs: readonly Run[];
  readonly messages?: readonly TaskProgressMessageInput[] | undefined;
  readonly messageSummary?: TaskProgressMessageSummary | undefined;
};
interface RunWork {
  deferredWork?: { threadId: ThreadId; anchors: { id: string; cursor: string; ordinal: number }[] };
  phase?: "reasoning" | "assistant_message";
  streaming: boolean;
  hasFinalAssistantText: boolean;
  readonly plans: Plan[];
  readonly snapshots: Todo[];
  readonly planToolItems: DynamicToolTurnItem[];
  readonly delegateItems: DynamicToolTurnItem[];
  readonly activities: Activity[];
  readonly experts: TaskProgress["experts"][number][];
  readonly subagents: OrchestrationV2Subagent[];
}

function isActivity(item: ThreadStructureTurnItem): item is Activity {
  return (
    !item.toolNonExecutionKind &&
    item.status !== "idle" &&
    (item.type === "command_execution" ||
      item.type === "file_change" ||
      item.type === "file_search" ||
      item.type === "web_search" ||
      item.type === "dynamic_tool" ||
      item.type === "subagent" ||
      item.type === "compaction")
  );
}

function visibleActivity(item: Activity, visibility: ToolCallVisibility) {
  if (visibility === "zen") return false;
  if (visibility === "showAll") return true;
  return !workEntryHiddenByToolCallVisibility(
    {
      id: item.id,
      createdAt: "",
      tone: "tool",
      label: item.title ?? "",
      itemType: item.type,
      structuredPayload: item,
      ...(item.status === "completed" ? { toolLifecycleStatus: "completed" } : {}),
    },
    visibility,
  );
}

function currentRunActivity(items: readonly Activity[]) {
  let latest: Activity | null = null;
  let highestPriority = -1;
  let latestUpdatedAt = -Infinity;
  for (const item of items) {
    const priority = item.status === "running" ? 2 : isTaskInProgress(item.status) ? 1 : 0;
    if (priority < highestPriority) continue;
    const updatedAt = DateTime.toEpochMillis(item.updatedAt);
    if (latest && priority === highestPriority && updatedAt < latestUpdatedAt) continue;
    latest = item;
    highestPriority = priority;
    latestUpdatedAt = updatedAt;
  }
  return latest;
}

interface Snapshot {
  readonly planId: Plan["id"];
  readonly superseded: boolean;
  readonly row?: Todo;
  readonly plan?: Plan;
  readonly nodeId: NodeId | null;
  readonly steps: readonly OrchestrationV2PlanStep[];
  readonly at: number;
}

function planSnapshots(work: RunWork) {
  const plans = work.plans.length > 0 ? new Map(work.plans.map((plan) => [plan.id, plan])) : null;
  const rawSnapshots = work.snapshots;
  const count = rawSnapshots.length;
  let rows: readonly Todo[] = rawSnapshots;
  const ats = new Array<number>(count);
  let sorted = true;
  let prevAt = -Infinity;
  let prevOrdinal = -Infinity;
  for (let i = 0; i < count; i++) {
    const row = rawSnapshots[i]!;
    const at = DateTime.toEpochMillis(row.updatedAt);
    ats[i] = at;
    if (sorted && (at < prevAt || (at === prevAt && row.ordinal < prevOrdinal))) {
      sorted = false;
    }
    prevAt = at;
    prevOrdinal = row.ordinal;
  }
  let sortedAts: number[] = ats;
  if (!sorted) {
    if (count <= 16) {
      const orderedRows = rawSnapshots.slice();
      for (let i = 1; i < count; i++) {
        const curRow = orderedRows[i]!;
        const curAt = ats[i]!;
        let j = i - 1;
        while (j >= 0) {
          const jAt = ats[j]!;
          if (jAt < curAt || (jAt === curAt && orderedRows[j]!.ordinal <= curRow.ordinal)) {
            break;
          }
          orderedRows[j + 1] = orderedRows[j]!;
          ats[j + 1] = jAt;
          j -= 1;
        }
        orderedRows[j + 1] = curRow;
        ats[j + 1] = curAt;
      }
      rows = orderedRows;
    } else {
      const order = new Array<number>(count);
      for (let i = 0; i < count; i++) order[i] = i;
      order.sort(
        (a, b) => ats[a]! - ats[b]! || rawSnapshots[a]!.ordinal - rawSnapshots[b]!.ordinal,
      );
      const orderedRows = new Array<Todo>(count);
      sortedAts = new Array<number>(count);
      for (let i = 0; i < count; i++) {
        const idx = order[i]!;
        orderedRows[i] = rawSnapshots[idx]!;
        sortedAts[i] = ats[idx]!;
      }
      rows = orderedRows;
    }
  }
  const latestRowIndex = plans !== null ? new Map<Plan["id"], number>() : null;
  if (latestRowIndex !== null) {
    for (let i = 0; i < count; i++) {
      latestRowIndex.set(rows[i]!.planId, i);
    }
  }
  const snapshots = new Array<Snapshot>(count);
  for (let i = 0; i < count; i++) {
    const row = rows[i]!;
    const at = sortedAts[i]!;
    const plan = plans?.get(row.planId);
    const matches =
      plan !== undefined &&
      latestRowIndex!.get(row.planId) === i &&
      plan.nodeId === row.nodeId &&
      plan.steps.length === row.steps.length &&
      plan.steps.every(
        (step, stepIdx) =>
          step.id === row.steps[stepIdx]?.id &&
          step.status === row.steps[stepIdx]?.status &&
          step.text === row.steps[stepIdx]?.text,
      );
    if (matches) plans!.delete(plan.id);
    snapshots[i] = {
      planId: row.planId,
      superseded: plan?.status === "superseded",
      row,
      ...(matches ? { plan } : {}),
      steps: matches ? plan.steps : row.steps,
      nodeId: row.nodeId,
      at,
    };
  }
  if (!plans || !plans.size) return snapshots;
  for (const plan of plans.values()) {
    // A newer plan event may arrive before its turn item. Only explicit anchors date those steps.
    const previousIdx = latestRowIndex!.get(plan.id);
    let at = previousIdx !== undefined ? sortedAts[previousIdx]! : -Infinity;
    for (const step of plan.steps) {
      if (step.status !== "pending" && step.durationAnchorAt) {
        at = Math.max(at, Date.parse(step.durationAnchorAt) + (step.durationMs ?? 0));
      }
    }
    snapshots.push({
      plan,
      planId: plan.id,
      superseded: plan.status === "superseded",
      steps: plan.steps,
      nodeId: plan.nodeId,
      at,
    });
  }
  return snapshots.sort((a, b) => (a.at === b.at ? 0 : a.at - b.at));
}

function executionScope(
  nodeId: NodeId | null,
  nodes: ReadonlyMap<NodeId, Node>,
  runId: RunId | null,
  historyScope?: NodeId,
) {
  if (nodeId === null) return null;
  const node = nodes.get(nodeId);
  if (!node) return historyScope ?? nodeId;
  if (node.runId !== runId) return null;
  return node.kind === "todo_list" || node.kind === "tool_call"
    ? (node.parentNodeId ?? nodeId)
    : nodeId;
}

type ProviderOrigin = {
  readonly providerTurnId?: Node["providerTurnId"] | undefined;
  readonly providerThreadId?: Node["providerThreadId"] | undefined;
};

function compatibleOrigins(a?: ProviderOrigin, b?: ProviderOrigin) {
  return (
    !(a?.providerTurnId && b?.providerTurnId && a.providerTurnId !== b.providerTurnId) &&
    !(a?.providerThreadId && b?.providerThreadId && a.providerThreadId !== b.providerThreadId)
  );
}

function verifiedOrigin(item?: ProviderOrigin, node?: Node): ProviderOrigin | null {
  if (!compatibleOrigins(item, node)) return null;
  return {
    providerTurnId: item?.providerTurnId ?? node?.providerTurnId,
    providerThreadId: item?.providerThreadId ?? node?.providerThreadId,
  };
}

interface StepWindow {
  readonly snapshot: Snapshot;
  readonly origin: ProviderOrigin;
  readonly stepId: string | null;
}

function stepRecords(
  work: RunWork,
  snapshots: readonly Snapshot[],
  current: Snapshot,
  nodes: ReadonlyMap<NodeId, Node>,
  runId: RunId | null,
  runEnd: number | null,
) {
  const records = new Map<string, Activity[]>();
  const scopeFor = (s: Snapshot) =>
    executionScope(s.nodeId, nodes, runId, s.row?.historyExecutionScopeId);
  const scope = scopeFor(current);
  const nodeFor = (id: NodeId | null) => (id === null ? undefined : nodes.get(id));
  const currentOrigin = verifiedOrigin(current.row, nodeFor(current.nodeId));
  if (!currentOrigin) return records;
  const steps = new Map(current.steps.map((step) => [step.id, step.text]));
  const snapshotByRow = new Map<Todo["id"], Snapshot>();
  const planByNode = new Map<NodeId, Plan["id"] | null>();
  const nextByPlan = new Map<Plan["id"], Snapshot>();
  const edges: { at: number; opens: boolean; window: StepWindow }[] = [];
  for (let i = snapshots.length - 1; i >= 0; i--) {
    const snapshot = snapshots[i]!;
    const { planId, nodeId, row } = snapshot;
    if (row) snapshotByRow.set(row.id, snapshot);
    if (nodeId) {
      const held = planByNode.get(nodeId);
      planByNode.set(nodeId, held === undefined || held === planId ? planId : null);
    }
    if (scope === null ? current.planId !== planId : scopeFor(snapshot) !== scope) continue;
    const origin = verifiedOrigin(row, nodeFor(nodeId));
    if (!origin || !compatibleOrigins(currentOrigin, origin)) continue;
    const next = nextByPlan.get(planId);
    nextByPlan.set(planId, snapshot);
    const until = Math.min(next?.at ?? Infinity, runEnd ?? Infinity);
    for (const step of snapshot.steps) {
      const anchor = step.durationAnchorAt ? Date.parse(step.durationAnchorAt) : undefined;
      let start: number;
      let end: number;
      let known = true;
      if (step.status === "completed" && anchor !== undefined) {
        start = anchor;
        end = Math.min(anchor + (step.durationMs ?? 0), until);
      } else if (step.status === "running" && snapshot.plan?.status !== "completed") {
        start = anchor ?? (row ? snapshot.at : -Infinity);
        end = until;
        // A missing start or terminal boundary can exclude a competing plan but cannot identify its work.
        known =
          Number.isFinite(start) &&
          (next !== undefined || (!snapshot.superseded && runEnd !== null));
      } else continue;
      if (end < start) continue;
      const window = {
        snapshot,
        origin,
        stepId: known && steps.get(step.id) === step.text ? step.id : null,
      };
      edges.push({ at: start, opens: true, window }, { at: end, opens: false, window });
    }
  }
  if (!edges.length) return records;
  edges.sort((a, b) => a.at - b.at);
  const activities: Array<{ readonly item: Activity; readonly at: number }> = [];
  for (const item of work.activities) {
    if (item.startedAt) {
      activities.push({ item, at: DateTime.toEpochMillis(item.startedAt) });
    }
  }
  activities.sort((a, b) => a.at - b.at || a.item.ordinal - b.item.ordinal);
  const active = new Map<string | null, Set<StepWindow>>();
  let competing = 0;
  let edgeIndex = 0;
  let boundary = -Infinity;
  let planBoundary = -Infinity;
  for (const { item, at } of activities) {
    while (edgeIndex < edges.length && edges[edgeIndex]!.at <= at) {
      const edge = edges[edgeIndex++]!;
      boundary = edge.at;
      const { snapshot, stepId } = edge.window;
      if (snapshot.planId !== current.planId) {
        competing += edge.opens ? 1 : -1;
      } else {
        planBoundary = edge.at;
        const group = active.get(stepId);
        if (edge.opens) {
          if (group) group.add(edge.window);
          else active.set(stepId, new Set([edge.window]));
        } else if (group) {
          group.delete(edge.window);
          if (!group.size) active.delete(stepId);
        }
      }
    }
    if (active.size !== 1 || active.has(null) || at === planBoundary) continue;
    const parent = item.parentItemId && snapshotByRow.get(item.parentItemId);
    const nodePlan = item.nodeId && planByNode.get(item.nodeId);
    if ((parent && parent.planId !== current.planId) || (nodePlan && nodePlan !== current.planId))
      continue;
    if (!parent && !nodePlan && (competing > 0 || at === boundary)) continue;
    const group = active.values().next().value!;
    const { snapshot, stepId, origin } = group.values().next().value!;
    const itemNode = nodeFor(item.nodeId);
    const itemOrigin = verifiedOrigin(item, itemNode);
    if (
      !itemOrigin ||
      !compatibleOrigins(origin, itemOrigin) ||
      !compatibleOrigins(currentOrigin, itemOrigin)
    )
      continue;
    if (item.parentItemId && !parent && item.parentItemId !== snapshot.row?.parentItemId) continue;
    const directChild = parent && (!itemNode || itemNode.parentNodeId === parent.nodeId);
    if (
      !directChild &&
      item.nodeId !== snapshot.nodeId &&
      (scope === null ||
        executionScope(item.nodeId, nodes, runId, item.historyExecutionScopeId) !== scope)
    )
      continue;
    if (!directChild && item.nodeId === null) continue;
    const entries = records.get(stepId!);
    if (entries) entries.push(item);
    else records.set(stepId!, [item]);
  }
  return records;
}

function isMergeOnlyPlanToolItem(item: DynamicToolTurnItem): boolean {
  const resolved = unwrapPlanDynamicToolItem(item);
  const canonical =
    normalizeTaskPlanTool(resolved.toolName) ?? normalizeTaskPlanTool(resolved.title);
  if (canonical === "taskupdate") return true;
  if (canonical !== "task_plan") return false;
  const record = mergePlanInputPayloads(resolved.input, resolved.output);
  return readString(record?.mode)?.toLowerCase() === "merge";
}

function hasAuthoritativePlanInWork(work: RunWork): boolean {
  if (work.plans.length > 0 || work.snapshots.length > 0) return true;
  return work.planToolItems.some((item) => !isMergeOnlyPlanToolItem(item));
}

function hasUnfinishedPlanSteps(steps: readonly OrchestrationV2PlanStep[]): boolean {
  return steps.some((step) => step.status !== "completed");
}

function planAnchorTimestamp(plan: Plan): number {
  let at = -Infinity;
  for (const step of plan.steps) {
    if (step.status !== "pending" && step.durationAnchorAt) {
      at = Math.max(at, Date.parse(step.durationAnchorAt) + (step.durationMs ?? 0));
    }
  }
  return at;
}

function orderPlansPreservingUndated(plans: readonly Plan[]): readonly Plan[] {
  if (plans.length <= 1) return plans;
  const effectiveAt = new Array<number>(plans.length);
  let runningMax = -Infinity;
  for (let i = 0; i < plans.length; i++) {
    const raw = planAnchorTimestamp(plans[i]!);
    if (Number.isFinite(raw)) {
      effectiveAt[i] = raw;
      runningMax = Math.max(runningMax, raw);
    } else {
      effectiveAt[i] = runningMax;
    }
  }
  return plans
    .map((plan, index) => ({ plan, index, at: effectiveAt[index]! }))
    .toSorted((a, b) => (a.at === b.at ? a.index - b.index : a.at - b.at))
    .map((entry) => entry.plan);
}

function hasPlanToolReplacementOrClear(work: RunWork): boolean {
  return work.planToolItems.some((item) => !isMergeOnlyPlanToolItem(item));
}

function isUnfinishedTaskStep(step: TaskPlanItem): boolean {
  return step.status !== "completed" && step.status !== "stopped";
}

function selectCurrentPlanSnapshot(
  snapshots: readonly Snapshot[],
  work: RunWork,
  historical: boolean,
): Snapshot | undefined {
  const active = snapshots.findLast((s) => !s.superseded);
  if (active) return active;
  if (snapshots.length === 0 || hasPlanToolReplacementOrClear(work)) return undefined;
  let last: Snapshot | undefined;
  if (work.snapshots.length === 0 && work.plans.length > 0) {
    const lastPlan = orderPlansPreservingUndated(work.plans).at(-1);
    if (!lastPlan || lastPlan.steps.length === 0) return undefined;
    last = snapshots.findLast((s) => s.planId === lastPlan.id);
  } else {
    if (
      work.plans.length > 0 &&
      orderPlansPreservingUndated(work.plans).at(-1)?.steps.length === 0
    ) {
      return undefined;
    }
    last = snapshots.at(-1);
  }
  if (!last || last.steps.length === 0) return undefined;
  if (historical) return last;
  return hasUnfinishedPlanSteps(last.steps) ? last : undefined;
}

function recoverTrimmedPlanRun(
  plans: readonly ThreadStructure["plans"][number][],
  runs: ReadonlyMap<RunId, Run>,
): RunId | undefined {
  const trimmed: Plan[] = [];
  for (const plan of plans) {
    if (plan.kind === "todo_list" && plan.runId !== null && !runs.has(plan.runId)) {
      trimmed.push(plan);
    }
  }
  if (trimmed.length === 0) return undefined;
  const ordered = orderPlansPreservingUndated(trimmed);
  if (ordered.at(-1)?.steps.length === 0) return undefined;
  const nonSuperseded = ordered.filter((plan) => plan.status !== "superseded");
  if (nonSuperseded.length > 0) {
    const last = nonSuperseded.at(-1);
    return last && last.status === "active" && hasUnfinishedPlanSteps(last.steps)
      ? last.runId!
      : undefined;
  }
  const last = ordered.at(-1);
  return last && hasUnfinishedPlanSteps(last.steps) ? last.runId! : undefined;
}

function snapshotHasUnfinishedWork(snapshot: Snapshot | undefined, work: RunWork, run: Run) {
  if (!snapshot?.steps.length) return false;
  // A terminal run can precede its final message during recovery. In that gap, keep
  // the provider's checklist available for a continuation instead of guessing it ended.
  if (run.status !== "completed" || work.streaming || !work.hasFinalAssistantText) {
    return snapshot.steps.some((step) => step.status !== "completed");
  }
  return applyCompletionCloseout(
    planStepsFromOrchestration(snapshot.steps),
    run.status,
    work.streaming,
    work.hasFinalAssistantText,
  ).some((step) => step.status !== "completed");
}

export function indexTaskProgress(
  source: ProgressSource,
  visibility: ToolCallVisibility,
  nativeChild = false,
  childThread = nativeChild,
) {
  type Owner = RunId | Node;
  const byRun = new Map<Owner, RunWork>();
  const runs = new Map(source.runs.map((run) => [run.id, run]));
  const ownersByPrompt = new Map<MessageId, Owner | null>(
    source.runs.map((run) => [run.userMessageId, run.id]),
  );
  const nodes = new Map(source.nodes.map((node) => [node.id, node]));
  const nativeRoots = nativeChild
    ? source.nodes.filter((node) => node.runId === null && node.kind === "root_turn")
    : [];
  const rootsByTurn = new Map(
    nativeRoots.flatMap((node) =>
      node.providerTurnId ? [[node.providerTurnId, node] as const] : [],
    ),
  );
  const latestRoot = nativeRoots.at(-1);
  function ownerOf(runId: RunId | null, nodeId: NodeId | null, origin?: ProviderOrigin) {
    if (runId) return runId;
    if (!nativeChild) return undefined;
    const node = nodeId === null ? undefined : nodes.get(nodeId);
    const root = node
      ? nodes.get(node.rootNodeId)
      : origin?.providerTurnId && rootsByTurn.get(origin.providerTurnId);
    if (
      !root?.providerTurnId ||
      root.kind !== "root_turn" ||
      root.runId !== null ||
      (node && node.runId !== null) ||
      !compatibleOrigins(root, node) ||
      !compatibleOrigins(root, origin) ||
      !compatibleOrigins(node, origin)
    )
      return undefined;
    return root;
  }
  const workFor = (id: Owner) => {
    let work = byRun.get(id);
    if (!work) {
      work = {
        streaming: false,
        hasFinalAssistantText: false,
        plans: [],
        snapshots: [],
        planToolItems: [],
        delegateItems: [],
        activities: [],
        subagents: [],
        experts: [],
      };
      byRun.set(id, work);
    }
    return work;
  };
  for (const plan of source.plans) {
    const owner = ownerOf(plan.runId, plan.nodeId);
    if (plan.kind === "todo_list" && owner) workFor(owner).plans.push(plan);
  }
  for (const item of source.turnItems) {
    const owner = ownerOf(item.runId, item.nodeId, item);
    if (!owner) continue;
    if (item.deferredWork?.cursor && visibility !== "hideAll" && visibility !== "zen") {
      const work = workFor(owner);
      (work.deferredWork ??= { threadId: item.threadId, anchors: [] }).anchors.push({
        id: item.id,
        cursor: item.deferredWork.cursor,
        ordinal: item.ordinal,
      });
    }
    if (
      item.type === "user_message" &&
      (item.inputIntent === "turn_start" || item.inputIntent === "queued_turn")
    ) {
      // Earlier history pages can restore a turn's prompt without its run record.
      const held = ownersByPrompt.get(item.messageId);
      ownersByPrompt.set(item.messageId, held === undefined || held === owner ? owner : null);
    } else if (item.type === "assistant_message") {
      if (item.streaming) {
        const work = workFor(owner);
        work.streaming = true;
        if (childThread) work.phase = item.type;
      } else if (assistantItemHasFinalText(item)) {
        workFor(owner).hasFinalAssistantText = true;
      }
    } else if (item.type === "reasoning") {
      if (item.streaming) {
        const work = workFor(owner);
        work.streaming = true;
        if (childThread) work.phase = item.type;
      }
    } else if (item.type === "proposed_plan") {
      if (item.streaming) workFor(owner).streaming = true;
    } else if (item.type === "todo_list") {
      if (!isSidechainPlanItem(item)) workFor(owner).snapshots.push(item);
    } else if (item.type === "dynamic_tool" && isPlanManagementDynamicToolItem(item)) {
      if (!isSidechainPlanItem(item)) workFor(owner).planToolItems.push(item);
    } else {
      if (
        item.type === "dynamic_tool" &&
        !isSidechainPlanItem(item) &&
        isDelegateFallbackTool(item.toolName)
      ) {
        workFor(owner).delegateItems.push(item);
      }
      if (isActivity(item) && visibleActivity(item, visibility)) {
        const work = workFor(owner);
        if (item.type === "dynamic_tool" && item.toolName === "expert_context_preview") continue;
        if (item.type === "dynamic_tool" && item.toolName === "expert_api_activity") {
          work.experts.push({
            id: item.id,
            title: item.expertTitle ?? item.title,
            status: item.status,
            ...(item.expertModel ? { model: item.expertModel } : {}),
            activity:
              item.input === "tool_activity" &&
              isOrchestrationV2WorkActive(item.status) &&
              typeof item.output === "string"
                ? item.output
                : null,
          });
          if (item.input !== "tool_activity") continue;
        }
        work.activities.push(item);
      }
    }
  }
  const messageSummary = source.messageSummary ?? summarizeTaskProgressMessages(source.messages);
  for (const finalRunId of messageSummary.finalAssistantRunIds) {
    workFor(finalRunId).hasFinalAssistantText = true;
  }
  for (const child of source.subagents) {
    const owner = ownerOf(child.runId, child.parentNodeId);
    if (owner) workFor(owner).subagents.push(child);
  }
  const wakeParents = new Map(messageSummary.wakeParents);
  const parentRun = new Map<RunId, RunId>();
  const mergeBaseRun = new Map<RunId, RunId>();
  const indexedRuns = new Set<RunId>();
  const continuedRuns = new Set<RunId>();
  const planContext = new Map<RunId, RunId>();
  const snapshotsCache = new Map<RunWork, Snapshot[]>();
  const cachedPlanSnapshots = (work: RunWork) => {
    let cached = snapshotsCache.get(work);
    if (!cached) {
      cached = planSnapshots(work);
      snapshotsCache.set(work, cached);
    }
    return cached;
  };
  const authoritativeCache = new Map<RunWork, boolean>();
  const cachedHasAuthoritativePlan = (work: RunWork) => {
    let cached = authoritativeCache.get(work);
    if (cached === undefined) {
      cached = hasAuthoritativePlanInWork(work);
      authoritativeCache.set(work, cached);
    }
    return cached;
  };
  const mergeStepsAfterRunCache = new Map<RunId, readonly TaskPlanItem[] | undefined>();
  const resolveBaseStepsForMergeRun = (startOwner: Owner): readonly TaskPlanItem[] | undefined => {
    let cursor =
      typeof startOwner === "string"
        ? (parentRun.get(startOwner) ?? mergeBaseRun.get(startOwner))
        : undefined;
    if (cursor === undefined) return undefined;
    if (mergeStepsAfterRunCache.has(cursor)) return mergeStepsAfterRunCache.get(cursor);
    const visited: Array<{ readonly runId: RunId; readonly mergeItems?: DynamicToolTurnItem[] }> =
      [];
    const seenRuns = new Set<RunId>();
    let baseSteps: readonly TaskPlanItem[] | undefined;
    while (cursor !== undefined) {
      if (seenRuns.has(cursor)) break;
      seenRuns.add(cursor);
      if (mergeStepsAfterRunCache.has(cursor)) {
        baseSteps = mergeStepsAfterRunCache.get(cursor);
        break;
      }
      const candidateRun = runs.get(cursor);
      if (candidateRun?.status === "rolled_back") {
        mergeStepsAfterRunCache.set(cursor, undefined);
        break;
      }
      const member = byRun.get(cursor);
      if (
        member &&
        (member.plans.length || member.snapshots.length || member.planToolItems.length)
      ) {
        if (cachedHasAuthoritativePlan(member)) {
          const snap = selectCurrentPlanSnapshot(cachedPlanSnapshots(member), member, false);
          const seedSteps =
            snap?.steps.length &&
            member.snapshots.length === 0 &&
            member.planToolItems.length > 0 &&
            member.planToolItems.every(isMergeOnlyPlanToolItem)
              ? planStepsFromOrchestration(snap.steps)
              : undefined;
          const derived = deriveTaskPlanState({
            ...(seedSteps ? { baseSteps: seedSteps } : {}),
            turnItems: [...member.snapshots, ...member.planToolItems],
            ...(snap?.steps ? { planSteps: snap.steps } : {}),
            runStatus: candidateRun?.status ?? null,
            isStreaming: member.streaming,
            hasFinalAssistantText: member.hasFinalAssistantText,
            ...(snap && Number.isFinite(snap.at) ? { updatedAt: snap.at } : {}),
          }).steps;
          const result = derived.some(isUnfinishedTaskStep) ? derived : undefined;
          mergeStepsAfterRunCache.set(cursor, result);
          baseSteps = result;
          break;
        }
        visited.push({ runId: cursor, mergeItems: member.planToolItems });
      } else {
        visited.push({ runId: cursor });
      }
      if (candidateRun?.freshContext) break;
      cursor = parentRun.get(cursor) ?? mergeBaseRun.get(cursor);
    }
    let acc = baseSteps;
    for (let i = visited.length - 1; i >= 0; i--) {
      const entry = visited[i]!;
      if (acc && entry.mergeItems) {
        acc = deriveTaskPlanState({ baseSteps: acc, turnItems: entry.mergeItems }).steps;
      }
      mergeStepsAfterRunCache.set(entry.runId, acc);
    }
    return acc;
  };
  const trimmedPlanRunId = recoverTrimmedPlanRun(source.plans, runs);
  let lastPlan: RunId | undefined = trimmedPlanRunId;
  for (const run of source.runs) {
    if (run.freshContext) lastPlan = undefined;
    const delivery = run.delegatedCompletion?.delivery;
    if (delivery) wakeParents.set(delivery.messageId, run.id);
    const parent =
      run.manualContinuationOfRunId ??
      run.restartContinuationOfRunId ??
      run.usageLimitContinuationOfRunId ??
      wakeParents.get(run.userMessageId);
    let linkedParent: RunId | undefined;
    if (parent && !run.freshContext) {
      if (indexedRuns.has(parent)) {
        parentRun.set(run.id, parent);
        if (run.status !== "queued") continuedRuns.add(parent);
        linkedParent = parent;
      } else if (parent === trimmedPlanRunId) {
        parentRun.set(run.id, parent);
        linkedParent = parent;
      }
    }
    indexedRuns.add(run.id);
    const work = byRun.get(run.id);
    if (work && (work.plans.length || work.snapshots.length || work.planToolItems.length)) {
      const isAuthoritative = cachedHasAuthoritativePlan(work);
      if (!linkedParent && lastPlan && !isAuthoritative) {
        mergeBaseRun.set(run.id, lastPlan);
      }
      const currentSnapshot = selectCurrentPlanSnapshot(cachedPlanSnapshots(work), work, false);
      const mergeBaseSteps = isAuthoritative
        ? currentSnapshot?.steps.length &&
          work.snapshots.length === 0 &&
          work.planToolItems.length > 0 &&
          work.planToolItems.every(isMergeOnlyPlanToolItem)
          ? planStepsFromOrchestration(currentSnapshot.steps)
          : undefined
        : resolveBaseStepsForMergeRun(run.id);
      const hasIncomplete = work.planToolItems.length
        ? deriveTaskPlanState({
            ...(mergeBaseSteps ? { baseSteps: mergeBaseSteps } : {}),
            turnItems: [...work.snapshots, ...work.planToolItems],
            ...(currentSnapshot?.steps ? { planSteps: currentSnapshot.steps } : {}),
            runStatus: run.status,
            isStreaming: work.streaming,
            hasFinalAssistantText: work.hasFinalAssistantText,
            ...(currentSnapshot && Number.isFinite(currentSnapshot.at)
              ? { updatedAt: currentSnapshot.at }
              : {}),
          }).steps.some(isUnfinishedTaskStep)
        : snapshotHasUnfinishedWork(currentSnapshot, work, run);
      lastPlan = hasIncomplete && run.status !== "rolled_back" ? run.id : undefined;
    } else if (lastPlan && !linkedParent) {
      planContext.set(run.id, lastPlan);
    }
  }
  const progressFor = (
    owner: Owner | undefined,
    status: TaskProgressStatus | null,
    approval: ThreadPendingApproval | null,
    historical = false,
  ): TaskProgress | null => {
    if (visibility === "zen") return null;
    const work = owner && byRun.get(owner);
    let planOwner = owner;
    const chain: RunWork[] = [];
    let planWork: RunWork | undefined;
    let cursor = owner;
    // parentRun links only to earlier indexed runs, so the chain cannot cycle.
    while (cursor !== undefined) {
      const member = byRun.get(cursor);
      if (member) {
        chain.push(member);
        if (
          !planWork &&
          (member.plans.length || member.snapshots.length || member.planToolItems.length)
        ) {
          planOwner = cursor;
          planWork = member;
        }
      }
      planOwner = planWork ? planOwner : cursor;
      cursor = typeof cursor === "string" ? parentRun.get(cursor) : undefined;
    }
    chain.reverse();
    const run = typeof owner === "string" ? runs.get(owner) : owner;
    const subagents = chain.flatMap((member) => member.subagents);
    const hasActiveSubagents = subagents.some(isSubagentInProgress);
    const effectiveStatus: TaskProgressStatus | null =
      status !== null &&
      run?.completedAt != null &&
      run.status === status &&
      isTaskInProgress(status) &&
      !hasActiveSubagents
        ? "completed"
        : status;
    const isTurnRunning = effectiveStatus !== null && isTaskInProgress(effectiveStatus);
    const rawPrevious =
      !planWork && typeof planOwner === "string" ? planContext.get(planOwner) : undefined;
    const previous = rawPrevious && (!historical || subagents.length > 0) ? rawPrevious : undefined;
    if (previous) {
      planOwner = previous;
      planWork = byRun.get(previous);
    }
    const isPreviousPlan = Boolean(previous) && (!isTurnRunning || historical);
    const snapshots = planWork && cachedPlanSnapshots(planWork);
    const current =
      snapshots && planWork
        ? selectCurrentPlanSnapshot(snapshots, planWork, historical)
        : undefined;
    const planTurnItems = planWork
      ? [
          ...planWork.snapshots,
          ...planWork.planToolItems,
          ...chain.flatMap((member) => member.delegateItems),
        ]
      : chain.flatMap((member) => member.delegateItems);
    const mergeBaseSteps =
      planWork && planOwner !== undefined && !cachedHasAuthoritativePlan(planWork)
        ? resolveBaseStepsForMergeRun(planOwner)
        : planWork &&
            current?.steps.length &&
            planWork.snapshots.length === 0 &&
            planWork.planToolItems.length > 0 &&
            planWork.planToolItems.every(isMergeOnlyPlanToolItem)
          ? planStepsFromOrchestration(current.steps)
          : undefined;
    const latestPlanToolAt =
      planWork?.planToolItems.reduce(
        (max, item) => Math.max(max, DateTime.toEpochMillis(item.updatedAt)),
        -Infinity,
      ) ?? -Infinity;
    const currentAt = current && Number.isFinite(current.at) ? current.at : -Infinity;
    // Keep the recorded todo counts on the card. A final reply can retire a plan
    // for the next turn without proving that its remaining steps were completed.
    const useRecordedPlan = current !== undefined && latestPlanToolAt <= currentAt;
    const rawPlan = deriveTaskPlanState({
      ...(mergeBaseSteps ? { baseSteps: mergeBaseSteps } : {}),
      turnItems: planTurnItems,
      ...(current?.steps ? { planSteps: current.steps } : {}),
      runStatus: isPreviousPlan || useRecordedPlan ? null : effectiveStatus,
      isStreaming: work?.streaming ?? false,
      hasFinalAssistantText: chain.some((member) => member.hasFinalAssistantText),
      ...(current && Number.isFinite(current.at) ? { updatedAt: current.at } : {}),
    });
    const shouldPromotePendingStep =
      isTurnRunning &&
      !historical &&
      !isPreviousPlan &&
      approval === null &&
      !rawPlan.steps.some((step) => step.status === "in_progress") &&
      rawPlan.steps.some((step) => step.status === "pending");
    let promotedPendingStep = false;
    const plan: TaskPlanState = shouldPromotePendingStep
      ? {
          ...rawPlan,
          steps: rawPlan.steps.map((step) => {
            if (!promotedPendingStep && step.status === "pending") {
              promotedPendingStep = true;
              return { ...step, status: "in_progress" as const };
            }
            return step;
          }),
        }
      : rawPlan;
    const runEnd = run?.completedAt
      ? DateTime.toEpochMillis(run.completedAt)
      : effectiveStatus && isTaskInProgress(effectiveStatus)
        ? Infinity
        : null;
    const experts = chain.flatMap((member) => member.experts);
    const activity =
      effectiveStatus && isTaskInProgress(effectiveStatus) && !approval && work
        ? currentRunActivity(work.activities)
        : null;
    const launchPhase =
      typeof owner === "string" &&
      !historical &&
      effectiveStatus !== null &&
      isTaskInProgress(effectiveStatus) &&
      run?.completedAt == null &&
      run &&
      "launchPhase" in run
        ? run.launchPhase
        : undefined;
    const phase =
      childThread && effectiveStatus && isTaskInProgress(effectiveStatus)
        ? (work?.phase ??
          (!activity &&
          !current?.steps.length &&
          !plan.steps.length &&
          !subagents.length &&
          !experts.length &&
          !approval &&
          !launchPhase
            ? "waiting"
            : undefined))
        : undefined;
    if (
      !current?.steps.length &&
      !plan.steps.length &&
      !experts.length &&
      !subagents.length &&
      !activity &&
      !approval &&
      !phase &&
      !launchPhase
    )
      return null;
    const planRun = typeof planOwner === "string" ? runs.get(planOwner) : planOwner;
    const endOfPlanRun = planRun?.completedAt
      ? DateTime.toEpochMillis(planRun.completedAt)
      : runEnd;
    const useCurrentSteps =
      !promotedPendingStep &&
      current !== undefined &&
      ((historical && useRecordedPlan) ||
        (current.steps.length === plan.steps.length &&
          current.steps.every(
            (step, i) =>
              step.id === plan.steps[i]?.id &&
              step.text === plan.steps[i]?.title &&
              step.status === toOrchestrationPlanStepStatus(plan.steps[i]!.status),
          )));
    let records: TaskProgress["stepActivities"] | undefined;
    return {
      status: effectiveStatus,
      ...(isPreviousPlan ? { previousPlan: true } : {}),
      ...(phase ? { phase } : {}),
      ...(launchPhase ? { launchPhase } : {}),
      waitingForApproval: approval !== null,
      approvalDetail: approval?.detail ?? approval?.reason ?? approval?.appName ?? null,
      activity,
      steps: useCurrentSteps ? current.steps : planItemsToOrchestrationSteps(plan.steps),
      plan,
      planSteps: plan.steps,
      ...(current?.steps.length && planWork?.deferredWork
        ? {
            deferredWork: {
              threadId: planWork.deferredWork.threadId,
              anchors: planWork.deferredWork.anchors
                .toSorted((a, b) => a.ordinal - b.ordinal)
                .map(({ id, cursor }) => ({ id, cursor })),
            },
          }
        : {}),
      subagents,
      experts,
      get stepActivities() {
        return (records ??=
          current && planWork && snapshots
            ? stepRecords(
                planWork,
                snapshots,
                current,
                nodes,
                typeof planOwner === "string" ? planOwner : null,
                endOfPlanRun,
              )
            : new Map());
      },
    };
  };
  const history = new Map<Owner, TaskProgress | null>();
  return {
    forRun(
      id: RunId | null,
      status: TaskProgressStatus | null,
      approval: ThreadPendingApproval | null,
    ) {
      return progressFor(id ?? latestRoot, status, approval);
    },
    forMessage(messageId: MessageId, footerRunId: RunId | null) {
      const owner = ownersByPrompt.get(messageId);
      if (!owner || owner === (footerRunId ?? latestRoot)) return null;
      if (typeof owner === "string" && continuedRuns.has(owner)) return null;
      if (!history.has(owner)) {
        const status = typeof owner === "string" ? runs.get(owner)?.status : owner.status;
        history.set(owner, progressFor(owner, status ?? null, null, true));
      }
      return history.get(owner) ?? null;
    },
  };
}

export function useTaskProgress(
  source: ThreadStructure | null,
  visibility: ToolCallVisibility,
  nativeChild: boolean,
  runId: RunId | null,
  status: TaskProgressStatus | null,
  approval: ThreadPendingApproval | null,
) {
  const childThread = nativeChild || source?.thread.lineage.relationshipToParent === "subagent";
  const { plans, runs, nodes, turnItems, subagents, messages } = source ?? {};
  const messageSummaryKey =
    visibility !== "zen" ? serializeTaskProgressMessageSummary(messages) : "";
  // oxlint-disable-next-line coop/no-manual-memo -- The compiled chat otherwise reindexes all loaded work during unrelated renders.
  const index = useMemo(
    () =>
      plans && runs && nodes && turnItems && subagents && visibility !== "zen"
        ? indexTaskProgress(
            {
              plans,
              runs,
              nodes,
              turnItems,
              subagents,
              messageSummary: parseTaskProgressMessageSummary(messageSummaryKey),
            },
            visibility,
            nativeChild,
            childThread,
          )
        : null,
    [
      plans,
      runs,
      nodes,
      turnItems,
      subagents,
      messageSummaryKey,
      visibility,
      nativeChild,
      childThread,
    ],
  );
  // oxlint-disable-next-line coop/no-manual-memo -- Mounted history rows subscribe to this lookup by identity.
  const historicalTaskProgress = useCallback(
    (messageId: MessageId) => index?.forMessage(messageId, runId) ?? null,
    [index, runId],
  );
  // oxlint-disable-next-line coop/no-manual-memo -- Retain the active card and its lazy records through unrelated chat renders.
  const taskProgress = useMemo(
    () => index?.forRun(runId, status, approval) ?? null,
    [index, runId, status, approval],
  );
  return { taskProgress, historicalTaskProgress };
}

export interface MergedDelegatedSubagentGroup {
  readonly key: string;
  readonly primary: OrchestrationV2Subagent;
  readonly title: string | null;
  readonly members: ReadonlyArray<OrchestrationV2Subagent>;
  readonly relayCount: number;
  readonly quotaFallbackUsed: boolean;
  readonly quotaFallbackModel: string | undefined;
}

export function groupRelayDelegatedSubagents(
  subagents: ReadonlyArray<OrchestrationV2Subagent>,
  environmentId: EnvironmentId,
  resolveChildTags: (
    environmentId: EnvironmentId,
    threadId: ThreadId,
  ) => ReadonlyArray<string> | undefined,
): MergedDelegatedSubagentGroup[] {
  const buckets = new Map<
    string,
    Array<{
      subagent: OrchestrationV2Subagent;
      tags: ReadonlyArray<string> | undefined;
      relayIndex: number | undefined;
      order: number;
    }>
  >();

  subagents.forEach((subagent, order) => {
    const childId = subagent.remoteChild?.threadId ?? subagent.childThreadId;
    const childEnv = subagent.remoteChild?.environmentId ?? environmentId;
    const tags = childId === null ? undefined : resolveChildTags(childEnv, childId);
    const relayRoot = childId === null ? undefined : (parseRelayRootThreadTag(tags) ?? childId);
    const key =
      relayRoot !== undefined ? `relay:${childEnv}:${relayRoot}` : `subagent:${subagent.id}`;
    const relayIndex = parseRelayIndexThreadTag(tags);
    const existing = buckets.get(key);
    const entry = { subagent, tags, relayIndex, order };
    if (existing) {
      existing.push(entry);
    } else {
      buckets.set(key, [entry]);
    }
  });

  const groups: MergedDelegatedSubagentGroup[] = [];
  for (const [key, entries] of buckets) {
    const sorted = entries.toSorted((left, right) => {
      if (
        left.relayIndex !== undefined &&
        right.relayIndex !== undefined &&
        left.relayIndex !== right.relayIndex
      ) {
        return left.relayIndex - right.relayIndex;
      }
      return left.order - right.order;
    });
    const primary = sorted.at(-1)!.subagent;
    const firstTitle = sorted[0]!.subagent.title;
    let maxIndex = 0;
    let quotaFallbackUsed = false;
    let quotaFallbackModel: string | undefined;
    for (const [idx, entry] of sorted.entries()) {
      maxIndex = Math.max(maxIndex, entry.relayIndex ?? idx);
      const fallbackModel = parseQuotaFallbackModelThreadTag(entry.tags);
      if (hasQuotaFallbackThreadTag(entry.tags) || fallbackModel !== undefined) {
        quotaFallbackUsed = true;
        if (fallbackModel !== undefined) quotaFallbackModel = fallbackModel;
      }
    }
    groups.push({
      key,
      primary,
      title: primary.title ?? firstTitle,
      members: sorted.map((entry) => entry.subagent),
      relayCount: Math.max(sorted.length, maxIndex + 1),
      quotaFallbackUsed,
      quotaFallbackModel,
    });
  }
  return groups;
}

interface DelegatedTaskBucket {
  groups: MergedDelegatedSubagentGroup[];
  experts: Array<{ expert: TaskProgress["experts"][number]; index: number }>;
}

export function partitionDelegatedTasks(
  groups: readonly MergedDelegatedSubagentGroup[],
  experts: TaskProgress["experts"],
) {
  const active: DelegatedTaskBucket = { groups: [], experts: [] };
  const completed: DelegatedTaskBucket = { groups: [], experts: [] };
  const pastAttempts: DelegatedTaskBucket = { groups: [], experts: [] };

  function bucketFor(
    status: OrchestrationV2TurnItemStatus,
    completedAt: OrchestrationV2Subagent["completedAt"] = null,
  ) {
    if (status === "failed" || status === "interrupted" || status === "cancelled") {
      return pastAttempts;
    }
    if (status === "completed" || (completedAt !== null && isTaskInProgress(status))) {
      return completed;
    }
    return active;
  }

  for (const group of groups) {
    bucketFor(group.primary.status, group.primary.completedAt).groups.push(group);
  }
  for (const [index, expert] of experts.entries()) {
    bucketFor(expert.status).experts.push({ expert, index });
  }
  return { active, completed, pastAttempts };
}
