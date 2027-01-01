import {
  isProviderAvailable,
  type ProviderInstanceId,
  type ServerProvider,
  type ServerProviderUsageWindow,
  type UsageLimitSourceSnapshots,
} from "@coop-code/contracts";
import { collectProviderUsageLimits, remainingPercent } from "@coop-code/shared/usageLimits";
import { formatResetsIn } from "@coop-code/shared/usageLimitsCopy";

import {
  CONTEXT_USAGE_COLOR_CRITICAL,
  CONTEXT_USAGE_COLOR_NORMAL,
  CONTEXT_USAGE_COLOR_WARNING,
  type ContextUsageTone,
} from "../ContextUsageMiniPill";
import type {
  LatestCompactionSummary,
  MessageResolver,
  UsageLimitWindowCard,
} from "./telemetryDialogTypes";

const MAX_USAGE_LIMIT_CARDS = 6;

function toneForRemainingPercent(remaining: number): {
  readonly tone: ContextUsageTone;
  readonly fillColor: string;
} {
  if (remaining >= 35) return { tone: "normal", fillColor: CONTEXT_USAGE_COLOR_NORMAL };
  if (remaining >= 15) return { tone: "warning", fillColor: CONTEXT_USAGE_COLOR_WARNING };
  return { tone: "critical", fillColor: CONTEXT_USAGE_COLOR_CRITICAL };
}

function isQuotaEligibleProvider(provider: ServerProvider): boolean {
  return (
    provider.enabled &&
    provider.installed &&
    isProviderAvailable(provider) &&
    provider.auth.status !== "unauthenticated"
  );
}

export function buildUsageLimitCards(input: {
  readonly allowUsageLimits?: boolean | undefined;
  readonly activeProviderInstanceId?: ProviderInstanceId | null | undefined;
  readonly providers: readonly ServerProvider[];
  readonly sources: UsageLimitSourceSnapshots;
  readonly now: number;
  readonly resolveMessage?: MessageResolver | undefined;
}): {
  readonly cards: readonly UsageLimitWindowCard[];
  readonly unavailableMessage: string | null;
} {
  if (input.allowUsageLimits === false) {
    return { cards: [], unavailableMessage: null };
  }
  const rawEntries: Array<{
    readonly key: string;
    readonly providerId: string;
    readonly providerLabel: string;
    readonly window: ServerProviderUsageWindow;
  }> = [];
  const seenProviderIds = new Set<string>();
  const seenKeys = new Set<string>();
  const providersById = new Map(input.providers.map((provider) => [provider.instanceId, provider]));

  const pushWindows = (
    providerId: string,
    providerLabel: string,
    windows: readonly ServerProviderUsageWindow[],
  ) => {
    for (const window of windows) {
      const key = `${providerId}:${window.id}`;
      if (seenKeys.has(key)) continue;
      seenKeys.add(key);
      rawEntries.push({ key, providerId, providerLabel, window });
    }
  };

  const activeId = input.activeProviderInstanceId ?? null;
  if (activeId !== null && input.providers.length > 0) {
    const report = collectProviderUsageLimits(activeId, input.providers, input.sources, input.now);
    if (report) {
      const sortedAccounts = [...report.accounts].sort(
        (left, right) =>
          Number(right.instanceId === activeId) - Number(left.instanceId === activeId),
      );
      for (const account of sortedAccounts) {
        const providerId = account.instanceId ?? account.id;
        seenProviderIds.add(providerId);
        const linked = account.instanceId ? providersById.get(account.instanceId) : undefined;
        if (linked && !isQuotaEligibleProvider(linked)) continue;
        if (account.limits.unavailable || account.limits.windows.length === 0) continue;
        pushWindows(
          providerId,
          account.displayName?.trim() || account.label,
          account.limits.windows,
        );
      }
    }
  }

  for (const provider of input.providers) {
    if (!isQuotaEligibleProvider(provider) || seenProviderIds.has(provider.instanceId)) continue;
    if (provider.usageLimits?.unavailable) continue;
    const windows = provider.usageLimits?.windows ?? [];
    if (windows.length === 0) continue;
    seenProviderIds.add(provider.instanceId);
    pushWindows(
      provider.instanceId,
      provider.displayName?.trim() || String(provider.driver),
      windows,
    );
  }

  const showProviderLabel = new Set(rawEntries.map((entry) => entry.providerId)).size > 1;
  const cards = rawEntries.slice(0, MAX_USAGE_LIMIT_CARDS).map((entry): UsageLimitWindowCard => {
    const remaining = remainingPercent(entry.window);
    const { tone, fillColor } = toneForRemainingPercent(remaining);
    return {
      key: entry.key,
      providerLabel: entry.providerLabel,
      showProviderLabel,
      windowLabel: entry.window.label,
      remainingPercent: remaining,
      tone,
      fillColor,
      resetsLabel: formatResetsIn(entry.window, input.now, input.resolveMessage),
    };
  });

  const selectedProvider =
    activeId !== null
      ? input.providers.find((provider) => provider.instanceId === activeId)
      : undefined;
  const unavailableMessage =
    cards.length === 0 && selectedProvider && isQuotaEligibleProvider(selectedProvider)
      ? (selectedProvider.usageLimits?.unavailable?.message ?? null)
      : null;

  return { cards, unavailableMessage };
}

export function compactSummary(item: {
  beforeTokenCount?: number | null | undefined;
  afterTokenCount?: number | null | undefined;
}): LatestCompactionSummary {
  const before = item.beforeTokenCount ?? null;
  const after = item.afterTokenCount ?? null;
  const savedTokens = before !== null && after !== null ? Math.max(0, before - after) : null;
  return {
    beforeTokenCount: before,
    afterTokenCount: after,
    savedTokens,
    savedPercentLabel:
      before && savedTokens !== null
        ? String(Math.round((savedTokens / before) * 100)) + "%"
        : null,
  };
}

export function computeCompactionUsage(
  base: import("@coop-code/contracts").OrchestrationV2ThreadTelemetry["compactionUsage"],
  turns: readonly import("./telemetryDialogTypes").DialogTurn[],
  isTurnActive: (status: string) => boolean,
): import("./telemetryDialogTypes").TelemetryCompactionUsage | null {
  let inputTokens = base && Number.isFinite(base.inputTokens) ? Math.max(0, base.inputTokens) : 0;
  let outputTokens =
    base && Number.isFinite(base.outputTokens) ? Math.max(0, base.outputTokens) : 0;
  let cachedInputTokens =
    base?.cachedInputTokens != null && Number.isFinite(base.cachedInputTokens)
      ? Math.max(0, base.cachedInputTokens)
      : 0;
  let cacheCreationTokens =
    base?.cacheCreationTokens != null && Number.isFinite(base.cacheCreationTokens)
      ? Math.max(0, base.cacheCreationTokens)
      : 0;
  for (const turn of turns) {
    const turnCompaction = turn.turnTokenUsage?.compactionUsage;
    if (!turnCompaction) continue;
    if (base && !isTurnActive(turn.status)) continue;
    if (Number.isFinite(turnCompaction.inputTokens)) {
      inputTokens += Math.max(0, turnCompaction.inputTokens);
    }
    if (Number.isFinite(turnCompaction.outputTokens)) {
      outputTokens += Math.max(0, turnCompaction.outputTokens);
    }
    if (
      turnCompaction.cachedInputTokens != null &&
      Number.isFinite(turnCompaction.cachedInputTokens)
    ) {
      cachedInputTokens += Math.max(0, turnCompaction.cachedInputTokens);
    }
    if (
      turnCompaction.cacheCreationTokens != null &&
      Number.isFinite(turnCompaction.cacheCreationTokens)
    ) {
      cacheCreationTokens += Math.max(0, turnCompaction.cacheCreationTokens);
    }
  }
  const totalCompactionTokens = inputTokens + outputTokens;
  if (totalCompactionTokens <= 0 && cachedInputTokens <= 0 && cacheCreationTokens <= 0) {
    return null;
  }
  return {
    inputTokens,
    outputTokens,
    cachedInputTokens,
    cacheCreationTokens,
    totalTokens: totalCompactionTokens,
  };
}

export function computeTurnsReportedCost(
  turns: readonly import("./telemetryDialogTypes").DialogTurn[],
  rawProviderTurns: readonly import("./telemetryDialogTypes").DialogTurn[] | undefined,
  liveTokenUsage:
    | import("../composerTelemetry.logic").ComposerTelemetryInput["liveTokenUsage"]
    | undefined,
  incomplete: boolean,
): { readonly turnsReportedCostUsd: number | null; readonly missingReport: boolean } {
  let turnsReportedCostUsd: number | null = null;
  let missingReport = incomplete;
  for (const turn of turns) {
    if (turn.turnTokenUsage?.localCommand) continue;
    const costUsd = turn.turnTokenUsage?.totalCostUsd ?? turn.tokenUsage?.totalCostUsd;
    if (typeof costUsd === "number" && Number.isFinite(costUsd) && costUsd >= 0) {
      turnsReportedCostUsd = (turnsReportedCostUsd ?? 0) + costUsd;
    } else if (turn.tokenUsage || turn.turnTokenUsage) {
      missingReport = true;
    }
  }
  const liveCost = liveTokenUsage?.totalCostUsd;
  if (
    typeof liveCost === "number" &&
    Number.isFinite(liveCost) &&
    liveCost >= 0 &&
    !(rawProviderTurns ?? []).some(
      ({ tokenUsage }) =>
        tokenUsage === liveTokenUsage ||
        (tokenUsage !== undefined &&
          tokenUsage.updatedAt === liveTokenUsage?.updatedAt &&
          tokenUsage.usedTokens === liveTokenUsage?.usedTokens),
    )
  ) {
    turnsReportedCostUsd = (turnsReportedCostUsd ?? 0) + liveCost;
  }
  return { turnsReportedCostUsd, missingReport };
}
