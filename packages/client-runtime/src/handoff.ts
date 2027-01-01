import type {
  MessageId,
  ModelSelection,
  OrchestrationV2ModelSwitch,
  OrchestrationV2Run,
  OrchestrationV2TurnItem,
  ProviderInstanceId,
  RunId,
  ServerProvider,
  ServerProviderModel,
} from "@coop-code/contracts";
import {
  getModelSelectionStringOptionValue,
  getProviderOptionCurrentValue,
} from "@coop-code/shared/model";

import { isReasoningSelect } from "./modelTraits.ts";
import type { ThreadStructure, ThreadStructureTurnItem } from "./state/models.ts";
import { REASONING_EFFORT_OPTION_IDS } from "./state/threadExecution.ts";

export type HandoffTimelineRun = Pick<
  OrchestrationV2Run,
  "id" | "ordinal" | "providerInstanceId" | "modelSelection"
>;

export type HandoffEndpoints = ReturnType<typeof resolveHandoffEndpoints>;

export function providersNeedHandoff(
  sourceInstanceId: ProviderInstanceId,
  targetInstanceId: ProviderInstanceId,
  providers: ReadonlyArray<ServerProvider>,
): boolean {
  if (sourceInstanceId === targetInstanceId) return false;
  const source = providers.find((provider) => provider.instanceId === sourceInstanceId);
  const target = providers.find((provider) => provider.instanceId === targetInstanceId);
  return (
    source?.continuation?.groupKey === undefined ||
    source.driver !== target?.driver ||
    source.continuation.groupKey !== target.continuation?.groupKey
  );
}

export function resolvePendingHandoff(
  projection: PendingModelSwitchProjection | null | undefined,
  selection: ModelSelection | null | undefined,
  providers: ReadonlyArray<ServerProvider>,
): HandoffEndpoints | null {
  if (!projection?.visibleTurnItems.length || selection == null) return null;
  const { outputRuns, pendingDestination } = analyzeComposerContext(projection);
  if (pendingDestination === selection.instanceId) return null;
  const from = outputRuns.at(-1)?.modelSelection;
  if (from === undefined) return null;
  return providersNeedHandoff(from.instanceId, selection.instanceId, providers)
    ? { from: [from], to: selection }
    : null;
}

export function resolveHandoffEndpoints(
  item: Pick<
    Extract<OrchestrationV2TurnItem, { type: "handoff" }>,
    "runId" | "fromModelSelections" | "fromProviderInstanceIds" | "toModel" | "toProviderInstanceId"
  >,
  runs: ReadonlyArray<HandoffTimelineRun>,
) {
  const handoffRun = item.runId === null ? undefined : runs.find((run) => run.id === item.runId);
  const toModel =
    item.toModel ??
    (handoffRun !== undefined && handoffRun.providerInstanceId === item.toProviderInstanceId
      ? handoffRun.modelSelection.model
      : undefined);
  const fromEndpoints: ReadonlyArray<{
    readonly instanceId: ProviderInstanceId;
    readonly model?: string | undefined;
  }> =
    item.fromModelSelections !== undefined && item.fromModelSelections.length > 0
      ? item.fromModelSelections
      : item.fromProviderInstanceIds.map((instanceId) => ({
          instanceId,
          model: latestRunModelBefore(runs, instanceId, handoffRun?.ordinal),
        }));
  return { from: fromEndpoints, to: { instanceId: item.toProviderInstanceId, model: toModel } };
}

function latestRunModelBefore(
  runs: ReadonlyArray<HandoffTimelineRun>,
  instanceId: ProviderInstanceId,
  beforeOrdinal: number | undefined,
): string | undefined {
  let latest: HandoffTimelineRun | undefined;
  for (const run of runs) {
    if (run.providerInstanceId !== instanceId) continue;
    if (beforeOrdinal !== undefined && run.ordinal >= beforeOrdinal) continue;
    if (latest === undefined || run.ordinal > latest.ordinal) latest = run;
  }
  return latest?.modelSelection.model;
}

export interface ModelSwitchChange {
  readonly modelChanged: boolean;
  /** Effort labels, set only when the effort changed. */
  readonly effort: { readonly from: string; readonly to: string } | null;
}

/**
 * What a recorded model switch visibly changed, or null when it changed neither the model nor the
 * effort. The composer omits an untouched effort, so an unset effort reads as the model's default.
 */
export function resolveModelSwitchChange(
  { from, to }: OrchestrationV2ModelSwitch,
  providers: ReadonlyArray<ServerProvider>,
): ModelSwitchChange | null {
  const modelsOf = (selection: ModelSelection) =>
    providers.find((provider) => provider.instanceId === selection.instanceId)?.models;
  const fromEffort = resolveEffort(from, modelsOf(from));
  const toEffort = resolveEffort(to, modelsOf(to));
  const modelChanged = from.model !== to.model;
  const effort =
    fromEffort && toEffort && fromEffort.value !== toEffort.value
      ? { from: fromEffort.label, to: toEffort.label }
      : null;
  return modelChanged || effort ? { modelChanged, effort } : null;
}

/** The composer's reasoning control for the model; stated values only when the catalog lacks it. */
function resolveEffort(
  selection: ModelSelection,
  models: ReadonlyArray<ServerProviderModel> | undefined,
): { readonly value: string; readonly label: string } | undefined {
  const model = models?.find((candidate) => candidate.slug === selection.model);
  if (model === undefined) {
    // Pi states its effort as `thinking`; the catalog would otherwise mark it a reasoning control.
    const value = [...REASONING_EFFORT_OPTION_IDS, "thinking"]
      .map((id) => getModelSelectionStringOptionValue(selection, id))
      .find((candidate) => candidate !== undefined);
    return value === undefined ? undefined : { value, label: value };
  }
  const descriptor = model.capabilities?.optionDescriptors?.find(isReasoningSelect);
  if (descriptor === undefined) return undefined;
  const value =
    getModelSelectionStringOptionValue(selection, descriptor.id) ??
    getProviderOptionCurrentValue(descriptor, selection);
  if (typeof value !== "string") return undefined;
  return { value, label: descriptor.options.find((option) => option.id === value)?.label ?? value };
}

type PendingModelSwitchProjection = Pick<ThreadStructure, "runs" | "visibleTurnItems"> &
  Partial<Pick<ThreadStructure, "turnItems" | "messages">>;

interface ResolvePendingModelSwitchOptions {
  readonly hasDraft?: boolean | undefined;
  readonly context?: ReturnType<typeof analyzeComposerContext> | undefined;
  readonly freshContext?: boolean | undefined;
  readonly hasMoreHistory?: boolean | undefined;
}

interface PendingModelSwitch {
  readonly modelSwitch: OrchestrationV2ModelSwitch;
  readonly change: ModelSwitchChange;
}

/** Keep in sync with handoff_budget/extract.rs, including tool-only history. */
function isCommittedContextTurnItem(item: ThreadStructureTurnItem): boolean {
  switch (item.type) {
    case "assistant_message":
      return (
        item.hasAssistantText === true ||
        item.textOmitted === true ||
        ("text" in item && typeof item.text === "string" && item.text.trim().length > 0)
      );
    case "command_execution":
      return Boolean(item.outputOmitted || item.input?.trim() || item.output?.trim());
    case "file_change":
      return Boolean(item.fileName?.trim() || item.changes?.some((change) => change.path.trim()));
    case "proposed_plan":
      return Boolean(item.markdown?.trim());
    case "dynamic_tool":
      return Boolean(item.toolName?.trim() || item.title?.trim());
    case "web_search":
      return Boolean(
        item.patterns?.some((term) => term.trim()) ||
        item.results?.some((result) => result.url?.trim()),
      );
    default:
      return false;
  }
}

function analyzeLoadedContextRuns(projection: PendingModelSwitchProjection) {
  const contextRunIds = new Set<RunId>();
  const mentions = new Map<MessageId, { runId: RunId; selection: ModelSelection }>();

  const inspectItem = (item: ThreadStructureTurnItem) => {
    if (item.runId == null) return;
    if (item.type === "user_message" && item.context?.oneOffModelSelection) {
      mentions.set(item.messageId, {
        runId: item.runId,
        selection: item.context.oneOffModelSelection,
      });
    } else if (!contextRunIds.has(item.runId) && isCommittedContextTurnItem(item)) {
      contextRunIds.add(item.runId);
    }
  };

  for (const item of projection.turnItems ?? []) inspectItem(item);
  for (const entry of projection.visibleTurnItems) inspectItem(entry.item);
  for (const message of projection.messages ?? []) {
    if (message.runId === null) continue;
    if (message.role === "user" && message.context?.oneOffModelSelection) {
      mentions.set(message.id, {
        runId: message.runId,
        selection: message.context.oneOffModelSelection,
      });
    } else if (message.role === "assistant" && !message.streaming && message.text.trim()) {
      contextRunIds.add(message.runId);
    }
  }

  return { contextRunIds, mentions };
}

/** Matches backend `handoff_budget.rs::context_boundary_ordinal`. */
export function resolveContextBoundaryOrdinal(
  runs: ReadonlyArray<OrchestrationV2Run>,
  messages?: PendingModelSwitchProjection["messages"],
): number {
  const scheduledRunIds = collectScheduledRunIds(messages);
  return boundaryForRuns(runs, scheduledRunIds);
}

function boundaryForRuns(
  runs: ReadonlyArray<OrchestrationV2Run>,
  scheduledRunIds: ReadonlySet<RunId>,
): number {
  let boundary = 0;
  for (const run of runs) {
    if (run.freshContext !== true) continue;
    if (run.status === "queued" || run.status === "rolled_back") {
      continue;
    }
    if (run.status === "cancelled" && run.startedAt === null) {
      continue;
    }
    if (scheduledRunIds.has(run.id)) continue;
    if (run.ordinal > boundary) boundary = run.ordinal;
  }
  return boundary;
}

function collectScheduledRunIds(
  messages?: PendingModelSwitchProjection["messages"],
): ReadonlySet<RunId> {
  const scheduledRunIds = new Set<RunId>();
  for (const message of messages ?? []) {
    if (message.runId !== null && message.scheduledTaskId !== undefined) {
      scheduledRunIds.add(message.runId);
    }
  }
  return scheduledRunIds;
}

export function analyzeComposerContext(projection: PendingModelSwitchProjection) {
  const runs = projection.runs;
  const sortedRuns = runs.some((run, index) => index > 0 && runs[index - 1]!.ordinal > run.ordinal)
    ? [...runs].sort((left, right) => left.ordinal - right.ordinal)
    : runs;
  const scheduledRunIds = collectScheduledRunIds(projection.messages);
  const boundary = boundaryForRuns(sortedRuns, scheduledRunIds);
  const { contextRunIds, mentions } = analyzeLoadedContextRuns(projection);
  const oneOffByOrdinal = new Map<number, ModelSelection>();
  const outputRuns: OrchestrationV2Run[] = [];
  let pendingDestination: ProviderInstanceId | undefined;
  let latestSwitchRun: OrchestrationV2Run | undefined;
  for (const run of sortedRuns) {
    if (run.ordinal < boundary || (run.freshContext && scheduledRunIds.has(run.id))) continue;
    if (run.status === "rolled_back" || run.status === "queued" || run.status === "preparing")
      continue;
    const mention = mentions.get(run.userMessageId);
    const oneOff = mention?.runId === run.id ? mention.selection : undefined;
    if (oneOff) oneOffByOrdinal.set(run.ordinal, oneOff);
    const inFlight = run.status === "starting" || run.status === "running";
    const hasOutput = contextRunIds.has(run.id);
    if (!inFlight && !hasOutput) continue;
    latestSwitchRun = run;
    // A committed handoff suppresses a duplicate preview before the first reply.
    // It does not make the destination a context author.
    pendingDestination =
      run.contextHandoffId !== null && inFlight
        ? (oneOff ?? run.modelSelection).instanceId
        : undefined;
    // Paged runs need evidence too. Retained messages can establish it independently of items.
    if (!hasOutput) continue;
    outputRuns.push(oneOff ? { ...run, modelSelection: oneOff } : run);
  }
  return {
    sortedRuns,
    scheduledRunIds,
    boundary,
    analysis: { contextRunIds },
    oneOffByOrdinal,
    outputRuns,
    pendingDestination,
    latestSwitchRun,
  };
}

/**
 * Resolves a pending same-provider model or reasoning effort change against the latest eligible
 * run in the current context boundary, returning null for empty threads, `/clear`, or handoffs.
 */
export function resolvePendingModelSwitch(
  projection: PendingModelSwitchProjection | null | undefined,
  selection: ModelSelection | null | undefined,
  providers: ReadonlyArray<ServerProvider>,
  options?: ResolvePendingModelSwitchOptions,
): PendingModelSwitch | null {
  if (options?.freshContext === true) return null;
  if (!projection || !projection.visibleTurnItems.length || selection == null) return null;

  const { latestSwitchRun: latestRun, oneOffByOrdinal } =
    options?.context ?? analyzeComposerContext(projection);
  if (latestRun === undefined) return null;

  const oneOff = oneOffByOrdinal.get(latestRun.ordinal);
  // A one-off choice goes back to the saved preference after send. Wait for
  // actual input before announcing that automatic return.
  if (
    oneOff &&
    options?.hasDraft === false &&
    resolveModelSwitchChange({ from: latestRun.modelSelection, to: selection }, providers) === null
  ) {
    return null;
  }
  const from = oneOff ?? latestRun.modelSelection;
  if (providersNeedHandoff(from.instanceId, selection.instanceId, providers)) return null;

  const modelSwitch: OrchestrationV2ModelSwitch = { from, to: selection };
  const change = resolveModelSwitchChange(modelSwitch, providers);
  return change === null ? null : { modelSwitch, change };
}
