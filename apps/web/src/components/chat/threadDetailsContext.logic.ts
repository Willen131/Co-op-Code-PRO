import type {
  ThreadStructure,
  ThreadStructureVisibleTurnItem,
} from "@coop-code/client-runtime/state/shell";
import {
  parseMaxContextTokensThreadTag,
  parsePresetThreadTag,
  type AgentPreset,
  type AutoCompactThresholdSource,
  type OrchestrationV2Checkpoint,
  type OrchestrationV2RunStatus,
  type ToolActivitySource,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { msg } from "gt-react";

import { m, type MessageResolver } from "../../i18n/messages";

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

const OUTPUT_FILE_EXTENSION_RE =
  /(?:\.(?:md|txt|pdf|html|json|csv|py|ts|tsx|js|jsx|css|scss|sql|sh|ps1|yaml|yml|xml|toml|rs|go|java|c|cpp|h|docx|xlsx|png|jpg|jpeg|webp|svg|gif|mp4|mov|wav|mp3|vue|svelte|mjs|cjs|mts|cts|kt|swift|rb|php|bat|cmd|zip|tsv)|\.env\.example)$/i;

const NOISE_PATH_SEGMENT_RE =
  /(?:^|\/)(?:node_modules|\.git|\.coop|\.coop-code|\.tmp|\.plans|\.gemini|server\.asar|antigravity-acp)(?:\/|$)/i;

const TRAILING_LINK_TITLE_RE = /\s+(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\((?:\\.|[^()\\])*\))$/;

const WINDOWS_PATH_RE = /^(?:[A-Za-z]:|\/\/)/;
const ABSOLUTE_PATH_RE = /^(?:\/|[A-Za-z]:\/)/;

export function outputPath(candidate: string): string | null {
  let value = candidate.trim();
  if (!value) return null;
  value = value.replace(TRAILING_LINK_TITLE_RE, "").trim();
  if (value.startsWith("<") && value.endsWith(">")) {
    value = value.slice(1, -1).trim();
  }
  if (!value) return null;
  if (/^file:\/\//i.test(value)) {
    try {
      const url = new URL(value);
      value =
        (url.hostname ? "//" + url.hostname : "") +
        decodeURIComponent(url.pathname).replace(/^\/(?=[A-Za-z]:\/)/, "");
    } catch {
      return null;
    }
  } else if (/^[a-z][\w+.-]+:/i.test(value)) return null;
  value = value.replace(/\\/g, "/").replace(/(?:#L\d+(?:-L?\d+)?|:\d+(?::\d+)?)$/i, "");
  return OUTPUT_FILE_EXTENSION_RE.test(value) && !NOISE_PATH_SEGMENT_RE.test(value) ? value : null;
}

function collapseDotSegments(segments: readonly string[]): string[] {
  const stack: string[] = [];
  for (const segment of segments) {
    if (segment === "" || segment === ".") continue;
    if (segment === "..") {
      if (stack.length > 0) stack.pop();
    } else {
      stack.push(segment);
    }
  }
  return stack;
}

function normalizeAbsolutePath(path: string): string {
  const driveMatch = /^([A-Za-z]:)(?:\/(.*))?$/.exec(path);
  if (driveMatch) {
    const rest = driveMatch[2] ? collapseDotSegments(driveMatch[2].split("/")) : [];
    return `${driveMatch[1]}/${rest.join("/")}`;
  }
  const uncMatch = /^\/\/([^/]+)\/([^/]+)(?:\/(.*))?$/.exec(path);
  if (uncMatch) {
    const rest = uncMatch[3] ? collapseDotSegments(uncMatch[3].split("/")) : [];
    return rest.length > 0
      ? `//${uncMatch[1]}/${uncMatch[2]}/${rest.join("/")}`
      : `//${uncMatch[1]}/${uncMatch[2]}`;
  }
  const rest = collapseDotSegments(path.slice(1).split("/"));
  return `/${rest.join("/")}`;
}

function normalizeRelativePath(path: string): { normalized: string; escapesRoot: boolean } {
  const stack: string[] = [];
  for (const segment of path.split("/")) {
    if (segment === "" || segment === ".") continue;
    if (segment === "..") {
      if (stack.length === 0) return { normalized: path, escapesRoot: true };
      stack.pop();
    } else {
      stack.push(segment);
    }
  }
  if (stack.length === 0) return { normalized: "", escapesRoot: true };
  return { normalized: stack.join("/"), escapesRoot: false };
}

function normalizeWorkspaceRoot(workspaceRoot?: string | null): string | null {
  if (!workspaceRoot) return null;
  const trimmed = workspaceRoot.trim().replace(/\\/g, "/");
  if (!trimmed) return null;
  if (ABSOLUTE_PATH_RE.test(trimmed)) {
    const normalized = normalizeAbsolutePath(trimmed);
    return normalized === "/" ? "/" : normalized.replace(/\/+$/, "");
  }
  const rel = normalizeRelativePath(trimmed);
  return rel.escapesRoot ? null : rel.normalized.replace(/\/+$/, "");
}

function computeDirectoryLabel(displayPath: string): string {
  let pathForDirs = displayPath;
  if (pathForDirs.startsWith("//")) {
    const withoutPrefix = pathForDirs.slice(2);
    const firstSlash = withoutPrefix.indexOf("/");
    pathForDirs = firstSlash === -1 ? "" : withoutPrefix.slice(firstSlash + 1);
  }
  const segments = pathForDirs.split("/");
  segments.pop();
  const dirs = segments.filter((segment, index) => {
    if (segment.length === 0) return false;
    if (index === 0 && /^[A-Za-z]:$/.test(segment)) return false;
    return true;
  });
  if (dirs.length === 0) return "";
  if (dirs.length <= 2) return dirs.join("/");
  if (dirs[0] === "packages" || dirs[0] === "apps") {
    return dirs.length === 3 ? `${dirs[1]}/${dirs[2]}` : `${dirs[1]}/…/${dirs.at(-1)}`;
  }
  return `${dirs[0]}/…/${dirs.at(-1)}`;
}

interface ResolvedOutputLocation {
  readonly key: string;
  readonly name: string;
  readonly fullPath: string;
  readonly relativePath: string | null;
  readonly displayPath: string;
  readonly directoryLabel: string;
}

function resolveOutputLocation(
  candidate: string,
  normalizedRoot: string | null,
): ResolvedOutputLocation | null {
  const parsed = outputPath(candidate);
  if (!parsed) return null;
  const rootIsWindows = normalizedRoot !== null && WINDOWS_PATH_RE.test(normalizedRoot);

  let fullPath: string;
  let relativePath: string | null = null;
  let key: string;

  if (ABSOLUTE_PATH_RE.test(parsed)) {
    fullPath = normalizeAbsolutePath(parsed);
    if (NOISE_PATH_SEGMENT_RE.test(fullPath)) return null;
    if (normalizedRoot !== null) {
      const caseInsensitive = rootIsWindows || WINDOWS_PATH_RE.test(fullPath);
      const cmpPath = caseInsensitive ? fullPath.toLowerCase() : fullPath;
      const cmpRoot = caseInsensitive ? normalizedRoot.toLowerCase() : normalizedRoot;
      if (cmpRoot === "/") {
        if (fullPath.startsWith("/") && fullPath.length > 1) relativePath = fullPath.slice(1);
      } else if (cmpPath.startsWith(`${cmpRoot}/`)) {
        const sliced = fullPath.slice(normalizedRoot.length + 1);
        if (sliced.length > 0) relativePath = sliced;
      }
    }
    key =
      relativePath !== null
        ? `rel:${rootIsWindows ? relativePath.toLowerCase() : relativePath}`
        : `abs:${WINDOWS_PATH_RE.test(fullPath) ? fullPath.toLowerCase() : fullPath}`;
  } else {
    const rel = normalizeRelativePath(parsed);
    if (rel.escapesRoot) {
      fullPath =
        normalizedRoot !== null && ABSOLUTE_PATH_RE.test(normalizedRoot)
          ? normalizeAbsolutePath(`${normalizedRoot}/${parsed}`)
          : parsed;
      if (NOISE_PATH_SEGMENT_RE.test(fullPath)) return null;
      key = `abs:${WINDOWS_PATH_RE.test(fullPath) ? fullPath.toLowerCase() : fullPath}`;
    } else {
      fullPath = rel.normalized;
      if (NOISE_PATH_SEGMENT_RE.test(fullPath)) return null;
      relativePath = rel.normalized;
      key = `rel:${rootIsWindows ? relativePath.toLowerCase() : relativePath}`;
    }
  }

  const displayPath = relativePath ?? fullPath;
  const name = displayPath.split("/").at(-1) ?? displayPath;
  return {
    key,
    name,
    fullPath,
    relativePath,
    displayPath,
    directoryLabel: computeDirectoryLabel(displayPath),
  };
}

const FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;

function stripFencedCodeBlocks(text: string): string {
  const lines = text.split(/\r?\n/);
  const visible: string[] = [];
  let fenceChar: "`" | "~" | null = null;
  let fenceLength = 0;

  for (const line of lines) {
    if (fenceChar === null) {
      const open = FENCE_OPEN_RE.exec(line);
      if (open) {
        const marker = open[1]!;
        const info = open[2] ?? "";
        const char = marker[0] as "`" | "~";
        if (char === "~" || !info.includes("`")) {
          fenceChar = char;
          fenceLength = marker.length;
          continue;
        }
      }
      visible.push(line);
      continue;
    }

    const trimmed = line.replace(/^ {0,3}/, "");
    if (trimmed.length >= fenceLength && trimmed[0] === fenceChar) {
      let count = 0;
      while (count < trimmed.length && trimmed[count] === fenceChar) count += 1;
      if (count >= fenceLength && /^[ \t]*$/.test(trimmed.slice(count))) {
        fenceChar = null;
        fenceLength = 0;
      }
    }
  }

  return visible.join("\n");
}

function findLinkDestinationEnd(line: string, start: number): number {
  let i = start;
  while (i < line.length && (line[i] === " " || line[i] === "\t")) i += 1;
  if (line[i] === "<") {
    i += 1;
    let closedAngle = false;
    while (i < line.length) {
      if (line[i] === "\\") {
        i += 2;
        continue;
      }
      if (line[i] === ">") {
        i += 1;
        closedAngle = true;
        break;
      }
      i += 1;
    }
    if (!closedAngle) return -1;
  }

  let depth = 0;
  let quote: '"' | "'" | null = null;
  for (; i < line.length; i += 1) {
    const ch = line[i]!;
    if (quote !== null) {
      if (ch === "\\") {
        i += 1;
      } else if (ch === quote) {
        quote = null;
      }
      continue;
    }
    if (ch === "\\") {
      i += 1;
      continue;
    }
    if ((ch === '"' || ch === "'") && i > start && /\s/.test(line[i - 1]!)) {
      quote = ch;
      continue;
    }
    if (ch === "(") {
      depth += 1;
    } else if (ch === ")") {
      if (depth === 0) return i;
      depth -= 1;
    }
  }
  return -1;
}

function extractMarkdownLinks(text: string): readonly string[] {
  const stripped = stripFencedCodeBlocks(text);
  const found: string[] = [];
  for (const line of stripped.split("\n")) {
    let i = 0;
    let minBracket = 0;
    while (i < line.length) {
      const marker = line.indexOf("](", i);
      if (marker === -1) break;
      const openBracket = line.lastIndexOf("[", marker - 1);
      if (openBracket < minBracket) {
        i = marker + 2;
        continue;
      }
      const start = marker + 2;
      const end = findLinkDestinationEnd(line, start);
      if (end === -1) {
        i = start;
        continue;
      }
      const raw = line.slice(start, end);
      if (raw.length > 0) found.push(raw);
      i = end + 1;
      minBracket = i;
    }
  }
  return found;
}

type Message = Pick<ThreadStructure["messages"][number], "role" | "streaming" | "text">;
const links = new WeakMap<Message, readonly string[]>();

function getMessageLinks(message: Message): readonly string[] {
  let found = links.get(message);
  if (!found) {
    found = extractMarkdownLinks(message.text);
    links.set(message, found);
  }
  return found;
}

type ContextOutputSource = "checkpoint" | "file_change" | "referenced";

export interface ContextOutputFile {
  readonly key: string;
  readonly name: string;
  readonly fullPath: string;
  readonly relativePath: string | null;
  readonly displayPath: string;
  readonly directoryLabel: string;
  readonly kind: string | null;
  readonly additions: number | null;
  readonly deletions: number | null;
  readonly deleted: boolean;
  readonly source: ContextOutputSource;
}

export interface ContextOutputGroups {
  readonly changed: readonly ContextOutputFile[];
  readonly referenced: readonly ContextOutputFile[];
  readonly totalCount: number;
  readonly hasTruncatedCheckpoints: boolean;
  readonly truncatedFilesCount: number;
}

type ContextOutputCheckpoint = Pick<
  OrchestrationV2Checkpoint,
  "status" | "capturedAt" | "ordinalWithinScope" | "files" | "filesTotal"
> & {
  readonly runId: string | null;
};

interface ContextOutputRun {
  readonly id: string;
  readonly status: OrchestrationV2RunStatus;
}

type ContextOutputTurnItem =
  | ThreadStructureVisibleTurnItem
  | {
      readonly item: {
        readonly type: "file_change";
        readonly runId: string | null;
        readonly fileName: string;
        readonly changes?: ReadonlyArray<{ readonly path: string }> | undefined;
      };
    };

export interface DeriveContextOutputGroupsInput {
  readonly checkpoints?: readonly ContextOutputCheckpoint[] | null | undefined;
  readonly runs?: readonly ContextOutputRun[] | null | undefined;
  readonly turnItems?: readonly ContextOutputTurnItem[] | null | undefined;
  readonly messages?: readonly Message[] | null | undefined;
  readonly workspaceRoot?: string | null | undefined;
}

interface MutableOutputEntry {
  key: string;
  name: string;
  fullPath: string;
  relativePath: string | null;
  displayPath: string;
  directoryLabel: string;
  kind: string | null;
  additions: number | null;
  deletions: number | null;
  deleted: boolean;
  source: ContextOutputSource;
  order: number;
}

function toSortedOutputFiles(entries: Map<string, MutableOutputEntry>): ContextOutputFile[] {
  return [...entries.values()]
    .sort((a, b) => b.order - a.order)
    .map(({ order: _order, ...file }) => file);
}

function applyPreferredPath(entry: MutableOutputEntry, loc: ResolvedOutputLocation) {
  if (loc.relativePath !== null) {
    entry.relativePath = loc.relativePath;
    entry.displayPath = loc.displayPath;
    entry.directoryLabel = loc.directoryLabel;
    entry.name = loc.name;
  }
}

export function deriveContextOutputGroups(
  input: DeriveContextOutputGroupsInput = {},
): ContextOutputGroups {
  const normalizedRoot = normalizeWorkspaceRoot(input.workspaceRoot);
  const rolledBackRunIds = new Set<string>();
  for (const run of input.runs ?? []) {
    if (run.status === "rolled_back") rolledBackRunIds.add(run.id);
  }

  const changedByKey = new Map<string, MutableOutputEntry>();
  let order = 0;
  let hasTruncatedCheckpoints = false;
  let truncatedFilesCount = 0;

  const readyCheckpoints = [...(input.checkpoints ?? [])]
    .filter((cp) => cp.status === "ready" && (cp.runId === null || !rolledBackRunIds.has(cp.runId)))
    .sort(
      (a, b) =>
        DateTime.toEpochMillis(a.capturedAt) - DateTime.toEpochMillis(b.capturedAt) ||
        a.ordinalWithinScope - b.ordinalWithinScope,
    );

  const checkpointedRunIds = new Set<string>();
  for (const cp of readyCheckpoints) {
    if (cp.runId !== null) checkpointedRunIds.add(cp.runId);
    if (cp.filesTotal && cp.filesTotal.count > cp.files.length) {
      hasTruncatedCheckpoints = true;
      truncatedFilesCount += cp.filesTotal.count - cp.files.length;
    }
    for (const file of cp.files) {
      const loc = resolveOutputLocation(file.path, normalizedRoot);
      if (!loc) continue;
      order += 1;
      const existing = changedByKey.get(loc.key);
      if (existing) {
        existing.additions = (existing.additions ?? 0) + file.additions;
        existing.deletions = (existing.deletions ?? 0) + file.deletions;
        existing.kind = file.kind;
        existing.deleted = file.kind === "deleted";
        existing.order = order;
        applyPreferredPath(existing, loc);
      } else {
        changedByKey.set(loc.key, {
          ...loc,
          kind: file.kind,
          additions: file.additions,
          deletions: file.deletions,
          deleted: file.kind === "deleted",
          source: "checkpoint",
          order,
        });
      }
    }
  }

  const addTurnItemPath = (raw: string, runId: string | null) => {
    const loc = resolveOutputLocation(raw, normalizedRoot);
    if (!loc) return;
    const existing = changedByKey.get(loc.key);
    if (existing) {
      if (existing.source !== "checkpoint") {
        order += 1;
        existing.order = order;
        applyPreferredPath(existing, loc);
      } else if (runId === null || !checkpointedRunIds.has(runId)) {
        order += 1;
        existing.order = order;
      }
      return;
    }
    order += 1;
    changedByKey.set(loc.key, {
      ...loc,
      kind: null,
      additions: null,
      deletions: null,
      deleted: false,
      source: "file_change",
      order,
    });
  };

  for (const { item } of input.turnItems ?? []) {
    if (item.type !== "file_change") continue;
    if (item.runId !== null && rolledBackRunIds.has(item.runId)) continue;
    addTurnItemPath(item.fileName, item.runId);
    for (const change of item.changes ?? []) addTurnItemPath(change.path, item.runId);
  }

  const referencedByKey = new Map<string, MutableOutputEntry>();
  let refOrder = 0;
  for (const message of input.messages ?? []) {
    if (message.role !== "assistant" || message.streaming) continue;
    for (const link of getMessageLinks(message)) {
      const loc = resolveOutputLocation(link, normalizedRoot);
      if (!loc || changedByKey.has(loc.key)) continue;
      refOrder += 1;
      const existing = referencedByKey.get(loc.key);
      if (existing) {
        existing.order = refOrder;
        applyPreferredPath(existing, loc);
      } else {
        referencedByKey.set(loc.key, {
          ...loc,
          kind: null,
          additions: null,
          deletions: null,
          deleted: false,
          source: "referenced",
          order: refOrder,
        });
      }
    }
  }

  const changed = toSortedOutputFiles(changedByKey);
  const referenced = toSortedOutputFiles(referencedByKey);
  return {
    changed,
    referenced,
    totalCount: changed.length + referenced.length,
    hasTruncatedCheckpoints,
    truncatedFilesCount,
  };
}

export function contextOutputs(
  items?: readonly ThreadStructureVisibleTurnItem[],
  messages?: readonly Message[],
) {
  const paths = new Map<string, { name: string; fullPath: string }>();
  function add(raw: string) {
    const fullPath = outputPath(raw);
    if (fullPath)
      paths.set(WINDOWS_PATH_RE.test(fullPath) ? fullPath.toLowerCase() : fullPath, {
        name: fullPath.split("/").at(-1)!,
        fullPath,
      });
  }
  for (const { item } of items ?? []) {
    if (item.type !== "file_change") continue;
    add(item.fileName);
    for (const change of item.changes ?? []) add(change.path);
  }
  for (const message of messages ?? []) {
    if (message.role !== "assistant" || message.streaming) continue;
    for (const link of getMessageLinks(message)) add(link);
  }
  return [...paths.values()];
}
