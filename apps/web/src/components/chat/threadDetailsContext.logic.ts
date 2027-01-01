import type { ThreadStructureVisibleTurnItem } from "@coop-code/client-runtime/state/shell";
import {
  parseMaxContextTokensThreadTag,
  parsePresetThreadTag,
  type AgentPreset,
  type AutoCompactThresholdSource,
  type ToolActivitySource,
} from "@coop-code/contracts";
import { msg } from "gt-react";

import { m, type MessageResolver } from "../../i18n/messages";

export { outputPath } from "./outputPaths";
export {
  deriveContextOutputGroups,
  type ContextOutputFile,
  type ContextOutputGroups,
  type DeriveContextOutputGroupsInput,
} from "./threadOutputFiles";

export interface ThreadContextBudgetInput {
  readonly usedTokens: number | null | undefined;
  readonly modelMaxTokens: number;
  readonly presetMaxContextTokens?: number | null | undefined;
  readonly autoCompactThreshold?: number | null | undefined;
  readonly autoCompactThresholdSource?: AutoCompactThresholdSource | null | undefined;
}

export interface ThreadContextBudget {
  readonly effectiveMaxTokens: number;
  readonly modelMaxTokens: number;
  readonly presetCap: number | null;
  readonly usesPresetCap: boolean;
  readonly effectiveCompactAt: number | null;
  readonly autoCompactThresholdSource: AutoCompactThresholdSource | null;
  readonly compactBudgetTokens: number;
  readonly compactUsedPercent: number;
  readonly usedPercent: number;
  readonly availablePercent: number;
  readonly hasReachedCompactBudget: boolean;
  readonly hasReachedAutoCompact: boolean;
  readonly space: ContextSpace;
}

export interface ContextSpace {
  readonly used: number;
  readonly available: number;
}

export type ThreadContextLimitKind =
  | "auto_compact_observed"
  | "auto_compact_protocol"
  | "auto_compact_config"
  | "auto_compact_override"
  | "auto_compact_generic"
  | "preset_cap"
  | "model_window"
  | "none";

export interface ThreadContextBudgetDescription {
  readonly kind: ThreadContextLimitKind;
  readonly sourceLabel: string | null;
  readonly availableLabel: string;
  readonly caption: string | null;
  readonly tooltip: string | null;
  readonly windowLabel: string | null;
  readonly pendingLimitCaption: string | null;
  readonly overshootNotice: string | null;
  readonly summaryTooltip: string | null;
}

export function formatAutoCompactThresholdSourceLabel(
  source: AutoCompactThresholdSource | null | undefined,
  resolve: MessageResolver = m,
): string | null {
  switch (source) {
    case "override":
      return resolve(
        msg("Manual override", { $context: "auto-compaction threshold source badge" }),
      );
    case "protocol":
      return resolve(
        msg("Protocol reported", { $context: "auto-compaction threshold source badge" }),
      );
    case "config":
      return resolve(msg("Local config", { $context: "auto-compaction threshold source badge" }));
    case "observed":
      return resolve(
        msg("Observed calibration", { $context: "auto-compaction threshold source badge" }),
      );
    default:
      return null;
  }
}

export function resolveThreadPresetMaxContextTokens(
  threadTags?: ReadonlyArray<string>,
  agentPresets?: ReadonlyArray<AgentPreset>,
): number | null {
  const fromTag = parseMaxContextTokensThreadTag(threadTags);
  if (fromTag !== undefined) return fromTag;
  const presetId = parsePresetThreadTag(threadTags);
  if (presetId === undefined || !agentPresets) return null;
  const preset = agentPresets.find((entry) => entry.id === presetId);
  const presetMax = preset?.maxContextTokens;
  return typeof presetMax === "number" && Number.isInteger(presetMax) && presetMax > 0
    ? presetMax
    : null;
}

export function resolveThreadContextBudget(input: ThreadContextBudgetInput): ThreadContextBudget {
  const {
    usedTokens,
    modelMaxTokens,
    presetMaxContextTokens,
    autoCompactThreshold,
    autoCompactThresholdSource,
  } = input;
  const safeModelMax =
    typeof modelMaxTokens === "number" && Number.isFinite(modelMaxTokens) && modelMaxTokens > 0
      ? modelMaxTokens
      : 0;
  const usesPresetCap =
    presetMaxContextTokens != null &&
    Number.isFinite(presetMaxContextTokens) &&
    presetMaxContextTokens > 0 &&
    (safeModelMax <= 0 || presetMaxContextTokens < safeModelMax);
  const effectiveMaxTokens = usesPresetCap ? presetMaxContextTokens : safeModelMax;
  const effectiveCompactAt =
    autoCompactThreshold != null &&
    Number.isFinite(autoCompactThreshold) &&
    autoCompactThreshold > 0 &&
    (effectiveMaxTokens === 0 || autoCompactThreshold < effectiveMaxTokens)
      ? autoCompactThreshold
      : null;
  const resolvedSource = effectiveCompactAt !== null ? (autoCompactThresholdSource ?? null) : null;
  const compactBudgetTokens = effectiveCompactAt ?? effectiveMaxTokens;
  const hasValidUsed =
    typeof usedTokens === "number" && Number.isFinite(usedTokens) && usedTokens >= 0;
  const totalUsed = hasValidUsed && usedTokens > 0 ? usedTokens : 0;
  const compactUsedPercent =
    compactBudgetTokens > 0
      ? Math.min(100, Math.round((100 * totalUsed) / compactBudgetTokens))
      : 0;
  return {
    effectiveMaxTokens,
    modelMaxTokens: safeModelMax,
    presetCap: usesPresetCap ? presetMaxContextTokens : null,
    usesPresetCap,
    effectiveCompactAt,
    autoCompactThresholdSource: resolvedSource,
    compactBudgetTokens,
    compactUsedPercent,
    usedPercent: compactUsedPercent,
    availablePercent: compactBudgetTokens > 0 ? 100 - compactUsedPercent : 0,
    hasReachedCompactBudget:
      hasValidUsed && compactBudgetTokens > 0 && totalUsed >= compactBudgetTokens,
    hasReachedAutoCompact:
      hasValidUsed && effectiveCompactAt !== null && totalUsed >= effectiveCompactAt,
    space: contextSpace(totalUsed, compactBudgetTokens),
  };
}

export function contextSpace(used: number, budget: number): ContextSpace {
  const safeBudget =
    typeof budget === "number" && Number.isFinite(budget) && budget > 0 ? budget : 0;
  const safeUsed = typeof used === "number" && Number.isFinite(used) && used > 0 ? used : 0;
  return {
    used: Math.min(safeUsed, safeBudget),
    available: Math.max(0, safeBudget - safeUsed),
  };
}

function describeModelCompaction(
  source: AutoCompactThresholdSource | null,
  compactAt: string,
  modelMax: string,
  resolve: MessageResolver,
) {
  switch (source) {
    case "observed":
      return {
        caption: resolve(
          msg("Counted against observed auto-compact {compactAt} · Model window {modelMax}", {
            compactAt,
            modelMax,
          }),
        ),
        tooltip: resolve(
          msg(
            "Nominal model window is {modelMax}, but earlier runs auto-compacted around {compactAt}, so remaining space is measured against {compactAt}.",
            { modelMax, compactAt },
          ),
        ),
      };
    case "protocol":
      return {
        caption: resolve(
          msg("Counted against provider auto-compact {compactAt} · Model window {modelMax}", {
            compactAt,
            modelMax,
          }),
        ),
        tooltip: resolve(
          msg(
            "Nominal model window is {modelMax}, and the provider reports auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { modelMax, compactAt },
          ),
        ),
      };
    case "config":
      return {
        caption: resolve(
          msg("Counted against configured auto-compact {compactAt} · Model window {modelMax}", {
            compactAt,
            modelMax,
          }),
        ),
        tooltip: resolve(
          msg(
            "Nominal model window is {modelMax}, and local config triggers auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { modelMax, compactAt },
          ),
        ),
      };
    case "override":
      return {
        caption: resolve(
          msg("Counted against custom auto-compact {compactAt} · Model window {modelMax}", {
            compactAt,
            modelMax,
          }),
        ),
        tooltip: resolve(
          msg(
            "Nominal model window is {modelMax}, and your custom model setting triggers auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { modelMax, compactAt },
          ),
        ),
      };
    default:
      return {
        caption: resolve(
          msg("Counted against auto-compact {compactAt} · Model window {modelMax}", {
            compactAt,
            modelMax,
          }),
        ),
        tooltip: resolve(
          msg(
            "Nominal model window is {modelMax}, with auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { modelMax, compactAt },
          ),
        ),
      };
  }
}

function describeCappedModelCompaction(
  source: AutoCompactThresholdSource | null,
  compactAt: string,
  presetCap: string,
  modelMax: string,
  resolve: MessageResolver,
) {
  switch (source) {
    case "observed":
      return {
        caption: resolve(
          msg(
            "Counted against observed auto-compact {compactAt} · Preset cap {presetCap} · Model window {modelMax}",
            { compactAt, presetCap, modelMax },
          ),
        ),
        tooltip: resolve(
          msg(
            "Preset caps this thread at {presetCap} (model window {modelMax}), and earlier runs auto-compacted around {compactAt}, so remaining space is measured against {compactAt}.",
            { presetCap, modelMax, compactAt },
          ),
        ),
      };
    case "protocol":
      return {
        caption: resolve(
          msg(
            "Counted against provider auto-compact {compactAt} · Preset cap {presetCap} · Model window {modelMax}",
            { compactAt, presetCap, modelMax },
          ),
        ),
        tooltip: resolve(
          msg(
            "Preset caps this thread at {presetCap} (model window {modelMax}), and the provider reports auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { presetCap, modelMax, compactAt },
          ),
        ),
      };
    case "config":
      return {
        caption: resolve(
          msg(
            "Counted against configured auto-compact {compactAt} · Preset cap {presetCap} · Model window {modelMax}",
            { compactAt, presetCap, modelMax },
          ),
        ),
        tooltip: resolve(
          msg(
            "Preset caps this thread at {presetCap} (model window {modelMax}), and local config triggers auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { presetCap, modelMax, compactAt },
          ),
        ),
      };
    case "override":
      return {
        caption: resolve(
          msg(
            "Counted against custom auto-compact {compactAt} · Preset cap {presetCap} · Model window {modelMax}",
            { compactAt, presetCap, modelMax },
          ),
        ),
        tooltip: resolve(
          msg(
            "Preset caps this thread at {presetCap} (model window {modelMax}), and your custom model setting triggers auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { presetCap, modelMax, compactAt },
          ),
        ),
      };
    default:
      return {
        caption: resolve(
          msg(
            "Counted against auto-compact {compactAt} · Preset cap {presetCap} · Model window {modelMax}",
            { compactAt, presetCap, modelMax },
          ),
        ),
        tooltip: resolve(
          msg(
            "Preset caps this thread at {presetCap} (model window {modelMax}), with auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { presetCap, modelMax, compactAt },
          ),
        ),
      };
  }
}

function describeCappedCompaction(
  source: AutoCompactThresholdSource | null,
  compactAt: string,
  presetCap: string,
  resolve: MessageResolver,
) {
  switch (source) {
    case "observed":
      return {
        caption: resolve(
          msg("Counted against observed auto-compact {compactAt} · Preset cap {presetCap}", {
            compactAt,
            presetCap,
          }),
        ),
        tooltip: resolve(
          msg(
            "Preset caps this thread at {presetCap}, and earlier runs auto-compacted around {compactAt}, so remaining space is measured against {compactAt}.",
            { presetCap, compactAt },
          ),
        ),
      };
    case "protocol":
      return {
        caption: resolve(
          msg("Counted against provider auto-compact {compactAt} · Preset cap {presetCap}", {
            compactAt,
            presetCap,
          }),
        ),
        tooltip: resolve(
          msg(
            "Preset caps this thread at {presetCap}, and the provider reports auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { presetCap, compactAt },
          ),
        ),
      };
    case "config":
      return {
        caption: resolve(
          msg("Counted against configured auto-compact {compactAt} · Preset cap {presetCap}", {
            compactAt,
            presetCap,
          }),
        ),
        tooltip: resolve(
          msg(
            "Preset caps this thread at {presetCap}, and local config triggers auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { presetCap, compactAt },
          ),
        ),
      };
    case "override":
      return {
        caption: resolve(
          msg("Counted against custom auto-compact {compactAt} · Preset cap {presetCap}", {
            compactAt,
            presetCap,
          }),
        ),
        tooltip: resolve(
          msg(
            "Preset caps this thread at {presetCap}, and your custom model setting triggers auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { presetCap, compactAt },
          ),
        ),
      };
    default:
      return {
        caption: resolve(
          msg("Counted against auto-compact {compactAt} · Preset cap {presetCap}", {
            compactAt,
            presetCap,
          }),
        ),
        tooltip: resolve(
          msg(
            "Preset caps this thread at {presetCap}, with auto-compaction at {compactAt}, so remaining space is measured against {compactAt}.",
            { presetCap, compactAt },
          ),
        ),
      };
  }
}

function describeContextLimit(
  budget: ThreadContextBudget,
  modelWindow: string | null,
  formatToken: (value: number) => string,
  resolve: MessageResolver,
): Pick<ThreadContextBudgetDescription, "kind" | "caption" | "tooltip"> {
  const presetCap =
    budget.usesPresetCap && budget.presetCap !== null ? formatToken(budget.presetCap) : null;
  if (budget.effectiveCompactAt !== null) {
    const compactAt = formatToken(budget.effectiveCompactAt);
    const source = budget.autoCompactThresholdSource;
    const kind = `auto_compact_${source ?? "generic"}` as const;
    if (presetCap === null && modelWindow === null) {
      const caption = resolve(msg("Limit {max}", { max: compactAt }));
      return { kind, caption, tooltip: formatAutoCompactThresholdSourceLabel(source, resolve) };
    }
    if (presetCap === null && modelWindow !== null) {
      return { kind, ...describeModelCompaction(source, compactAt, modelWindow, resolve) };
    }
    if (presetCap !== null) {
      return {
        kind,
        ...(modelWindow === null
          ? describeCappedCompaction(source, compactAt, presetCap, resolve)
          : describeCappedModelCompaction(source, compactAt, presetCap, modelWindow, resolve)),
      };
    }
  }
  if (presetCap !== null) {
    if (modelWindow === null) {
      return {
        kind: "preset_cap",
        caption: resolve(msg("Preset cap {presetCap}", { presetCap })),
        tooltip: resolve(msg("Capped at {presetCap} by this thread's preset.", { presetCap })),
      };
    }
    return {
      kind: "preset_cap",
      caption: resolve(
        msg("Preset cap {presetCap} · Model window {modelWindow}", { presetCap, modelWindow }),
      ),
      tooltip: resolve(
        msg(
          "Nominal model window is {modelWindow}, capped at {presetCap} by this thread's preset, so remaining space is measured against {presetCap}.",
          { modelWindow, presetCap },
        ),
      ),
    };
  }
  return { kind: modelWindow === null ? "none" : "model_window", caption: null, tooltip: null };
}

export function describeThreadContextBudget(
  budget: ThreadContextBudget,
  usedTokens: number | null | undefined,
  formatToken: (value: number) => string,
  resolve: MessageResolver = m,
): ThreadContextBudgetDescription {
  const modelWindow = budget.modelMaxTokens > 0 ? formatToken(budget.modelMaxTokens) : null;
  const windowLabel =
    modelWindow === null ? null : resolve(msg("Model window {max}", { max: modelWindow }));
  const limit = describeContextLimit(budget, modelWindow, formatToken, resolve);
  const overshootNotice = budget.hasReachedAutoCompact
    ? budget.autoCompactThresholdSource === "observed"
      ? resolve(msg("Reached estimated auto-compact threshold"))
      : resolve(msg("Reached auto-compact threshold"))
    : budget.hasReachedCompactBudget
      ? budget.usesPresetCap
        ? resolve(msg("Reached preset context cap"))
        : resolve(msg("Reached context window limit"))
      : null;
  const pendingLimitCaption =
    limit.caption ??
    (budget.compactBudgetTokens > 0
      ? (windowLabel ??
        resolve(msg("Limit {max}", { max: formatToken(budget.compactBudgetTokens) })))
      : null);
  let summaryTooltip: string | null = null;
  if (
    typeof usedTokens === "number" &&
    Number.isFinite(usedTokens) &&
    usedTokens >= 0 &&
    budget.compactBudgetTokens > 0
  ) {
    const base = resolve(
      msg("{used} / {max} ({percent}%)", {
        used: formatToken(usedTokens),
        max: formatToken(budget.compactBudgetTokens),
        percent: budget.usedPercent,
      }),
    );
    summaryTooltip = [base, overshootNotice, limit.caption]
      .filter((part) => part !== null)
      .join(" · ");
  }
  return {
    ...limit,
    sourceLabel: formatAutoCompactThresholdSourceLabel(budget.autoCompactThresholdSource, resolve),
    availableLabel:
      budget.effectiveCompactAt !== null
        ? resolve(msg("Available before auto-compact"))
        : resolve(msg("Free space")),
    windowLabel,
    pendingLimitCaption,
    overshootNotice,
    summaryTooltip,
  };
}

export function contextConnectors(items?: readonly ThreadStructureVisibleTurnItem[]) {
  const sources = new Map<string, ToolActivitySource>();
  for (const { item } of items ?? []) {
    if (item.toolSource?.kind === "integration") sources.set(item.toolSource.key, item.toolSource);
  }
  return [...sources.values()];
}
