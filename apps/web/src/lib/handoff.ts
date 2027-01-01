import * as DateTime from "effect/DateTime";
import {
  analyzeComposerContext,
  providersNeedHandoff,
  type HandoffEndpoints,
} from "@coop-code/client-runtime/handoff";
export { resolveContextBoundaryOrdinal } from "@coop-code/client-runtime/handoff";
import type { ThreadStructure } from "@coop-code/client-runtime/state/models";
import type {
  ProviderInstanceId,
  ModelSelection,
  OrchestrationV2Run,
  ServerProvider,
} from "@coop-code/contracts";

import type { ProviderInstanceEntry } from "../providerInstances";

export interface HandoffSourceEndpoint {
  readonly instanceId: ProviderInstanceId;
  readonly model: string;
}

export type PendingHandoffProjection = Pick<ThreadStructure, "runs" | "visibleTurnItems"> &
  Partial<Pick<ThreadStructure, "turnItems" | "messages" | "providerThreads" | "thread">>;

export interface ResolvePendingHandoffOptions {
  readonly context?: ReturnType<typeof analyzeComposerContext> | undefined;
  readonly freshContext?: boolean | undefined;
  readonly hasMoreHistory?: boolean | undefined;
}

export function resolveEffectiveHandoffSelection(input: {
  readonly composerSelectedModelSelection: ModelSelection | null | undefined;
  readonly composerModelSelectionApplies: boolean;
  readonly threadModelSelection: ModelSelection | null | undefined;
  readonly providerInstanceEntries: ReadonlyArray<
    Pick<ProviderInstanceEntry, "instanceId" | "enabled" | "isAvailable">
  >;
}): ModelSelection | null {
  const candidate =
    (input.composerModelSelectionApplies ? input.composerSelectedModelSelection : null) ??
    input.threadModelSelection ??
    null;
  if (candidate === null) return null;
  const usable = input.providerInstanceEntries.some(
    (entry) => entry.instanceId === candidate.instanceId && entry.enabled && entry.isAvailable,
  );
  return usable ? candidate : null;
}

/** Collects source models in ascending `ordinal ASC` order, deduplicating by first appearance. */
export function collectHandoffSourceModels(
  runs: ReadonlyArray<Pick<OrchestrationV2Run, "ordinal" | "modelSelection">>,
  lowerOrdinal: number,
  upperOrdinal: number,
): ReadonlyArray<HandoffSourceEndpoint> {
  const ordered = runs.some((run, index) => index > 0 && runs[index - 1]!.ordinal > run.ordinal)
    ? runs.toSorted((left, right) => left.ordinal - right.ordinal)
    : runs;
  const seen = new Set<string>();
  const sources: HandoffSourceEndpoint[] = [];
  for (const run of ordered) {
    if (run.ordinal < lowerOrdinal || run.ordinal > upperOrdinal) continue;
    const key = `${run.modelSelection.instanceId}\0${run.modelSelection.model}`;
    if (seen.has(key)) continue;
    seen.add(key);
    sources.push({
      instanceId: run.modelSelection.instanceId,
      model: run.modelSelection.model,
    });
  }
  return sources;
}

function resolveTargetLastSeenOrdinal(
  projection: PendingHandoffProjection,
  { outputRuns, boundary, oneOffByOrdinal }: ReturnType<typeof analyzeComposerContext>,
  targetInstanceId: ProviderInstanceId,
): number | null {
  const candidates = (projection.providerThreads ?? []).filter(
    (pt) =>
      pt.providerInstanceId === targetInstanceId &&
      (pt.lastRunOrdinal ?? 0) >= boundary &&
      !oneOffByOrdinal.has(pt.lastRunOrdinal ?? 0) &&
      pt.nativeThreadRef?.strength === "strong",
  );
  if (candidates.length === 0) return null;
  let best = candidates[0]!;
  for (let index = 1; index < candidates.length; index += 1) {
    const candidate = candidates[index]!;
    const bestOrd = best.lastRunOrdinal ?? 0;
    const candOrd = candidate.lastRunOrdinal ?? 0;
    if (candOrd > bestOrd) {
      best = candidate;
    } else if (
      candOrd === bestOrd &&
      (DateTime.isDateTime(candidate.updatedAt) ? DateTime.toEpochMillis(candidate.updatedAt) : 0) >
        (DateTime.isDateTime(best.updatedAt) ? DateTime.toEpochMillis(best.updatedAt) : 0)
    ) {
      best = candidate;
    }
  }
  for (let index = outputRuns.length - 1; index >= 0; index--) {
    const run = outputRuns[index]!;
    // A one-off request uses a separate native session, even on the same provider.
    if (run.providerThreadId !== best.id || oneOffByOrdinal.has(run.ordinal)) continue;
    if (run.status !== "completed" && run.status !== "interrupted" && run.status !== "failed") {
      continue;
    }
    return run.ordinal;
  }
  return null;
}

export function resolvePendingHandoff(
  projection: PendingHandoffProjection | null | undefined,
  selection: ModelSelection | null | undefined,
  providers: ReadonlyArray<ServerProvider>,
  options?: ResolvePendingHandoffOptions,
): HandoffEndpoints | null {
  if (options?.freshContext === true) return null;
  if (!projection || !projection.visibleTurnItems.length || selection == null) return null;

  const context = options?.context ?? analyzeComposerContext(projection);
  const { outputRuns, boundary, pendingDestination } = context;
  if (pendingDestination === selection.instanceId) return null;
  const latestRun = outputRuns.at(-1);
  if (latestRun === undefined) return null;

  if (!providersNeedHandoff(latestRun.modelSelection.instanceId, selection.instanceId, providers)) {
    return null;
  }

  const targetLastSeen = resolveTargetLastSeenOrdinal(projection, context, selection.instanceId);
  const lower =
    targetLastSeen !== null ? Math.max(targetLastSeen + 1, boundary, 1) : Math.max(boundary, 1);
  const upper = latestRun.ordinal;
  if (lower > upper) return null;

  const from = collectHandoffSourceModels(outputRuns, lower, upper);
  if (from.length === 0) return null;

  return {
    from,
    to: { instanceId: selection.instanceId, model: selection.model },
  };
}
