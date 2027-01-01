import {
  DEFAULT_AGENT_PRESET_MAX_TURNS_FALLBACK,
  MCP_EXTENSION_TOOL_GROUPS,
  MIN_AGENT_PRESET_CONTEXT_TOKENS,
  type AgentPreset,
  type McpExtensionToolGroup,
  type ModelSelection,
} from "@coop-code/contracts";

export const CONTEXT_TOKEN_TIERS = [32_000, 64_000, 128_000, 200_000] as const;

export type PresetValidationFailureReason =
  | "missing_name"
  | "missing_id"
  | "duplicate_id"
  | "missing_model"
  | "invalid_max_tokens"
  | "invalid_max_turns"
  | "invalid_max_tool_calls";

export interface PresetDraft {
  readonly editingOriginalId: string | null;
  readonly id: string;
  readonly idManuallyEdited: boolean;
  readonly name: string;
  readonly modelSelection: ModelSelection | null;
  readonly readOnly: boolean;
  readonly limitContextTokens: boolean;
  readonly maxContextTokensInput: string;
  readonly maxTurnsFallbackInput: string;
  readonly maxToolCallsInput: string;
  readonly instructions: string;
  readonly skills?: ReadonlyArray<string>;
  readonly fallbackChain: ReadonlyArray<ModelSelection>;
  readonly preloadToolGroups: ReadonlyArray<McpExtensionToolGroup>;
}

function normalizePresetPreloadToolGroups(
  groups: ReadonlyArray<McpExtensionToolGroup>,
): McpExtensionToolGroup[] {
  const selected = new Set(groups);
  return MCP_EXTENSION_TOOL_GROUPS.filter((group) => selected.has(group));
}

export function togglePresetPreloadToolGroup(
  groups: ReadonlyArray<McpExtensionToolGroup>,
  group: McpExtensionToolGroup,
): McpExtensionToolGroup[] {
  const selected = new Set(groups);
  if (selected.has(group)) {
    selected.delete(group);
  } else {
    selected.add(group);
  }
  return MCP_EXTENSION_TOOL_GROUPS.filter((candidate) => selected.has(candidate));
}

export function slugifyPresetId(name: string, existingIds: ReadonlySet<string>): string {
  const base =
    name
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9\u4e00-\u9fa5_-]+/g, "-")
      .replace(/-+/g, "-")
      .replace(/^-+|-+$/g, "") || "preset";
  if (!existingIds.has(base)) return base;
  let suffix = 2;
  while (existingIds.has(`${base}-${suffix}`)) suffix += 1;
  return `${base}-${suffix}`;
}

export function createEmptyPresetDraft(
  defaultSelection: ModelSelection | null,
  existingPresets: ReadonlyArray<AgentPreset>,
): PresetDraft {
  const existingIds = new Set(existingPresets.map((preset) => preset.id));
  return {
    editingOriginalId: null,
    id: slugifyPresetId("preset", existingIds),
    idManuallyEdited: false,
    name: "",
    modelSelection: defaultSelection,
    readOnly: false,
    limitContextTokens: false,
    maxContextTokensInput: "64000",
    maxTurnsFallbackInput: String(DEFAULT_AGENT_PRESET_MAX_TURNS_FALLBACK),
    maxToolCallsInput: "",
    instructions: "",
    fallbackChain: [],
    preloadToolGroups: [],
  };
}

export function presetToDraft(preset: AgentPreset): PresetDraft {
  return {
    editingOriginalId: preset.id,
    id: preset.id,
    idManuallyEdited: true,
    name: preset.name,
    modelSelection: preset.modelSelection,
    readOnly: preset.readOnly,
    limitContextTokens: preset.maxContextTokens !== null,
    maxContextTokensInput: String(preset.maxContextTokens ?? 64_000),
    maxTurnsFallbackInput: String(preset.maxTurnsFallback),
    maxToolCallsInput: preset.maxToolCalls !== undefined ? String(preset.maxToolCalls) : "",
    instructions: preset.instructions,
    ...(preset.skills ? { skills: preset.skills } : {}),
    fallbackChain: preset.fallbackChain ?? [],
    preloadToolGroups: preset.preloadToolGroups ? [...preset.preloadToolGroups] : [],
  };
}

export function isModelSelectionInstanceDisabled(
  selection: ModelSelection | null,
  enabledInstanceIds: ReadonlySet<string>,
): boolean {
  if (!selection) return false;
  return !enabledInstanceIds.has(selection.instanceId);
}

export function validatePresetDraft(
  draft: PresetDraft,
  existingPresets: ReadonlyArray<AgentPreset>,
):
  | { readonly ok: true; readonly preset: AgentPreset }
  | { readonly ok: false; readonly reason: PresetValidationFailureReason } {
  const name = draft.name.trim();
  if (!name) return { ok: false, reason: "missing_name" };
  const id = draft.id.trim();
  if (!id) return { ok: false, reason: "missing_id" };
  const duplicate = existingPresets.some(
    (preset) => preset.id === id && preset.id !== draft.editingOriginalId,
  );
  if (duplicate) return { ok: false, reason: "duplicate_id" };
  if (
    !draft.modelSelection ||
    !draft.modelSelection.instanceId.trim() ||
    !draft.modelSelection.model.trim()
  ) {
    return { ok: false, reason: "missing_model" };
  }

  let maxContextTokens: number | null = null;
  if (draft.limitContextTokens) {
    const parsedTokens = Number(draft.maxContextTokensInput.trim());
    if (!Number.isSafeInteger(parsedTokens) || parsedTokens < MIN_AGENT_PRESET_CONTEXT_TOKENS) {
      return { ok: false, reason: "invalid_max_tokens" };
    }
    maxContextTokens = parsedTokens;
  }

  const rawMaxTurns = draft.maxTurnsFallbackInput.trim();
  const parsedTurns = rawMaxTurns ? Number(rawMaxTurns) : DEFAULT_AGENT_PRESET_MAX_TURNS_FALLBACK;
  if (!Number.isSafeInteger(parsedTurns) || parsedTurns < 1) {
    return { ok: false, reason: "invalid_max_turns" };
  }

  const rawMaxToolCalls = draft.maxToolCallsInput.trim();
  let maxToolCalls: number | undefined;
  if (rawMaxToolCalls.length > 0) {
    if (!/^\d+$/.test(rawMaxToolCalls)) {
      return { ok: false, reason: "invalid_max_tool_calls" };
    }
    const parsedToolCalls = Number(rawMaxToolCalls);
    if (!Number.isSafeInteger(parsedToolCalls) || parsedToolCalls < 1) {
      return { ok: false, reason: "invalid_max_tool_calls" };
    }
    maxToolCalls = parsedToolCalls;
  }

  const preloadToolGroups = draft.readOnly
    ? []
    : normalizePresetPreloadToolGroups(draft.preloadToolGroups);

  return {
    ok: true,
    preset: {
      id,
      name,
      modelSelection: draft.modelSelection,
      readOnly: draft.readOnly,
      maxContextTokens,
      maxTurnsFallback: parsedTurns,
      instructions: draft.instructions,
      ...(draft.skills && draft.skills.length > 0 ? { skills: [...draft.skills] } : {}),
      ...(draft.fallbackChain.length > 0 ? { fallbackChain: [...draft.fallbackChain] } : {}),
      ...(preloadToolGroups.length > 0 ? { preloadToolGroups } : {}),
      ...(maxToolCalls !== undefined ? { maxToolCalls } : {}),
    },
  };
}

export function appendModelSelectionUnique(
  chain: ReadonlyArray<ModelSelection>,
  item: ModelSelection,
): ModelSelection[] {
  if (chain.some((entry) => entry.instanceId === item.instanceId && entry.model === item.model)) {
    return [...chain];
  }
  return [...chain, item];
}

export function moveChainItem(
  chain: ReadonlyArray<ModelSelection>,
  index: number,
  direction: -1 | 1,
): ModelSelection[] {
  const nextIndex = index + direction;
  if (index < 0 || index >= chain.length || nextIndex < 0 || nextIndex >= chain.length) {
    return [...chain];
  }
  const copy = [...chain];
  const [item] = copy.splice(index, 1);
  copy.splice(nextIndex, 0, item!);
  return copy;
}

export function removeChainItem(
  chain: ReadonlyArray<ModelSelection>,
  index: number,
): ModelSelection[] {
  if (index < 0 || index >= chain.length) return [...chain];
  return chain.filter((_, itemIndex) => itemIndex !== index);
}

export function parseQuotaCooldownMinutes(raw: string): number | null {
  const parsed = Number(raw.trim());
  if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > 1440) return null;
  return parsed;
}
