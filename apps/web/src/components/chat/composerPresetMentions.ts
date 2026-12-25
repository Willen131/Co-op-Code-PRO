import {
  collectComposerModelMentions,
  type ComposerModelMentionOccurrence,
} from "@coop-code/client-runtime/composer-model-mentions";
import type { AgentPreset } from "@coop-code/contracts";
import {
  collectComposerInlineTokens,
  type ComposerInlineToken,
} from "@coop-code/shared/composerInlineTokens";
import {
  buildMultiPresetDelegationDirectives,
  presetSupportsVisionInput,
} from "@coop-code/shared/visionOffload";
import type { ComposerCommandItem } from "./ComposerCommandMenu";
import { matchNaturalLanguagePresetPrefix } from "./composerPresetMentionsMatcher";

type ComposerPresetCommandItem = Extract<ComposerCommandItem, { type: "preset" }>;

export function resolveComposerPreset(
  presets: ReadonlyArray<AgentPreset>,
  reference: string,
): AgentPreset | null {
  const trimmed = reference.trim();
  if (!trimmed) return null;
  const lower = trimmed.toLowerCase();
  let idLowerMatch: AgentPreset | null = null;
  let nameMatch: AgentPreset | null = null;
  let nameLowerMatch: AgentPreset | null = null;
  for (const preset of presets) {
    if (preset.id === trimmed) return preset;
    if (idLowerMatch === null && preset.id.toLowerCase() === lower) {
      idLowerMatch = preset;
    }
    if (nameMatch === null && preset.name === trimmed) {
      nameMatch = preset;
    }
    if (nameLowerMatch === null && preset.name.toLowerCase() === lower) {
      nameLowerMatch = preset;
    }
  }
  return idLowerMatch ?? nameMatch ?? nameLowerMatch;
}

export function matchComposerPresetItems(
  presets: ReadonlyArray<AgentPreset>,
  query: string,
): ComposerPresetCommandItem[] {
  const normalized = query.trim().toLowerCase();
  const scored: Array<{ preset: AgentPreset; score: number }> = [];

  for (const preset of presets) {
    if (!normalized) {
      scored.push({ preset, score: 0 });
      continue;
    }
    const nameLower = preset.name.toLowerCase();
    const idLower = preset.id.toLowerCase();
    const modelLower = preset.modelSelection.model.toLowerCase();
    const instanceLower = preset.modelSelection.instanceId.toLowerCase();
    if (nameLower === normalized || idLower === normalized) {
      scored.push({ preset, score: 0 });
    } else if (nameLower.startsWith(normalized) || idLower.startsWith(normalized)) {
      scored.push({ preset, score: 1 });
    } else if (
      nameLower.includes(normalized) ||
      idLower.includes(normalized) ||
      modelLower.includes(normalized) ||
      instanceLower.includes(normalized)
    ) {
      scored.push({ preset, score: 2 });
    }
  }

  return scored
    .toSorted(
      (left, right) =>
        left.score - right.score || left.preset.name.localeCompare(right.preset.name),
    )
    .map(({ preset }) => ({
      id: `preset:${preset.id}`,
      type: "preset",
      preset,
      label: `*${preset.name}`,
      description: `${preset.modelSelection.instanceId}/${preset.modelSelection.model}`,
    }));
}

export interface ExpandComposerPresetDelegationOptions {
  readonly hasImageAttachments?: boolean;
  readonly imageAttachmentIds?: ReadonlyArray<string>;
}

export interface AnalyzeComposerPresetSubmissionOptions extends ExpandComposerPresetDelegationOptions {
  readonly hasAttachments?: boolean;
  readonly selectedPresetId?: string | null;
}

export type ComposerPresetSubmissionAnalysis =
  | {
      readonly kind: "passthrough";
      readonly expandedPrompt: string;
      readonly oneOffModelMention?: ComposerModelMentionOccurrence | null;
    }
  | {
      readonly kind: "ambiguous";
      readonly presetName: string;
      readonly candidates: ReadonlyArray<AgentPreset>;
    }
  | {
      readonly kind: "missing-task";
      readonly presetName: string;
    }
  | {
      readonly kind: "resolved";
      readonly preset: AgentPreset;
      readonly presets: ReadonlyArray<AgentPreset>;
      readonly expandedPrompt: string;
      readonly oneOffModelMention?: ComposerModelMentionOccurrence | null;
    };

function collectMatchedExplicitPresetTokens(
  prompt: string,
  tokens: ReadonlyArray<ComposerInlineToken>,
  presets: ReadonlyArray<AgentPreset>,
): Array<{ preset: AgentPreset; start: number; end: number }> {
  const matched: Array<{ preset: AgentPreset; start: number; end: number }> = [];
  for (const token of tokens) {
    if (token.type !== "preset" || token.end > prompt.length) continue;
    const preset = resolveComposerPreset(presets, token.value);
    if (preset) matched.push({ preset, start: token.start, end: token.end });
  }
  return matched;
}

function hasSubstantiveTaskRemainder(
  prompt: string,
  stripEnd: number,
  tokens: ReadonlyArray<ComposerInlineToken>,
  modelMentions: ReadonlyArray<ComposerModelMentionOccurrence>,
): boolean {
  if (
    tokens.some(
      (token) => token.type === "mention" && token.start >= stripEnd && token.end <= prompt.length,
    )
  ) {
    return true;
  }
  const chars = prompt.slice(stripEnd).split("");
  const maskSpan = (start: number, end: number) => {
    const localStart = Math.max(0, start - stripEnd);
    const localEnd = Math.min(chars.length, end - stripEnd);
    for (let i = localStart; i < localEnd; i += 1) chars[i] = " ";
  };
  for (const token of tokens) {
    if (token.type === "skill" && token.end > stripEnd) maskSpan(token.start, token.end);
  }
  for (const mention of modelMentions) {
    if (mention.end > stripEnd) maskSpan(mention.start, mention.end);
  }
  const meaningful = chars
    .join("")
    .replace(/[\s,，.。:：;；!！?？、\-—~…()（）【】[\]{}"'“”‘’「」『』]/g, "");
  return meaningful.length > 0;
}

export function expandComposerPresetDelegationPrompt(
  prompt: string,
  presets: ReadonlyArray<AgentPreset>,
  options: ExpandComposerPresetDelegationOptions = {},
): string {
  if (!prompt.trim() || presets.length === 0) return prompt;
  const tokens = collectComposerInlineTokens(`${prompt}\n`);
  const matchedPresets = collectMatchedExplicitPresetTokens(prompt, tokens, presets);
  if (matchedPresets.length === 0) return prompt;

  let rewritten = prompt;
  for (let i = matchedPresets.length - 1; i >= 0; i -= 1) {
    const item = matchedPresets[i]!;
    rewritten = `${rewritten.slice(0, item.start)}*${item.preset.name}${rewritten.slice(item.end)}`;
  }

  const uniquePresets = Array.from(
    new Map(matchedPresets.map(({ preset }) => [preset.id, preset] as const)).values(),
  );
  const skillNames = Array.from(
    new Set(tokens.filter((token) => token.type === "skill").map((token) => token.value)),
  );
  const directives = buildMultiPresetDelegationDirectives({
    presets: uniquePresets,
    ...(skillNames.length > 0 ? { skillNames } : {}),
    ...(options.hasImageAttachments ? { hasImageAttachments: true } : {}),
    ...(options.imageAttachmentIds && options.imageAttachmentIds.length > 0
      ? { imageAttachmentIds: options.imageAttachmentIds }
      : {}),
  });

  return `${rewritten.trimEnd()}\n\n${directives}`;
}

export function promptTargetsVisionPreset(
  prompt: string,
  presets: ReadonlyArray<AgentPreset>,
): boolean {
  if (!prompt.trim() || presets.length === 0) return false;
  const tokens = collectComposerInlineTokens(`${prompt}\n`);
  const explicitMatched = collectMatchedExplicitPresetTokens(prompt, tokens, presets);
  if (explicitMatched.length > 0) {
    return explicitMatched.some(({ preset }) => presetSupportsVisionInput(preset));
  }
  const nlMatch = matchNaturalLanguagePresetPrefix(prompt, presets);
  if (!nlMatch) return false;
  return nlMatch.candidates.some((preset) => presetSupportsVisionInput(preset));
}

export function analyzeComposerPresetSubmission(
  prompt: string,
  presets: ReadonlyArray<AgentPreset>,
  options: AnalyzeComposerPresetSubmissionOptions = {},
): ComposerPresetSubmissionAnalysis {
  if (!prompt.trim()) {
    return { kind: "passthrough", expandedPrompt: prompt };
  }
  const modelMentions = collectComposerModelMentions(prompt);
  const oneOffModelMention = modelMentions[0] ?? null;
  if (presets.length === 0) {
    return {
      kind: "passthrough",
      expandedPrompt: prompt,
      ...(oneOffModelMention ? { oneOffModelMention } : {}),
    };
  }
  const tokens = collectComposerInlineTokens(`${prompt}\n`);
  const explicitMatched = collectMatchedExplicitPresetTokens(prompt, tokens, presets);
  const nlMatch = matchNaturalLanguagePresetPrefix(prompt, presets);
  const hasImageAttachments =
    options.hasImageAttachments === true || (options.imageAttachmentIds?.length ?? 0) > 0;
  const hasAnyAttachments = options.hasAttachments === true || hasImageAttachments;

  if (explicitMatched.length > 0) {
    let sourcePrompt = prompt;
    if (nlMatch) {
      const sameExplicit = explicitMatched.find((item) =>
        nlMatch.candidates.some((candidate) => candidate.id === item.preset.id),
      );
      if (sameExplicit && explicitMatched.every((item) => item.start >= nlMatch.stripEnd)) {
        sourcePrompt = prompt.slice(nlMatch.stripEnd);
      }
    }
    const uniquePresets = Array.from(
      new Map(explicitMatched.map(({ preset }) => [preset.id, preset] as const)).values(),
    );
    const expandedPrompt = expandComposerPresetDelegationPrompt(sourcePrompt, presets, {
      ...(hasImageAttachments ? { hasImageAttachments: true } : {}),
      ...(options.imageAttachmentIds && options.imageAttachmentIds.length > 0
        ? { imageAttachmentIds: options.imageAttachmentIds }
        : {}),
    });
    return {
      kind: "resolved",
      preset: uniquePresets[0]!,
      presets: uniquePresets,
      expandedPrompt,
      ...(oneOffModelMention ? { oneOffModelMention } : {}),
    };
  }

  if (!nlMatch) {
    return {
      kind: "passthrough",
      expandedPrompt: prompt,
      ...(oneOffModelMention ? { oneOffModelMention } : {}),
    };
  }

  if (
    !hasAnyAttachments &&
    !hasSubstantiveTaskRemainder(prompt, nlMatch.stripEnd, tokens, modelMentions)
  ) {
    return { kind: "missing-task", presetName: nlMatch.presetName };
  }

  let selectedPreset: AgentPreset | null = null;
  if (nlMatch.candidates.length === 1) {
    selectedPreset = nlMatch.candidates[0]!;
  } else if (options.selectedPresetId) {
    selectedPreset =
      nlMatch.candidates.find((candidate) => candidate.id === options.selectedPresetId) ?? null;
  }

  if (!selectedPreset) {
    return {
      kind: "ambiguous",
      presetName: nlMatch.presetName,
      candidates: nlMatch.candidates,
    };
  }

  const skillNames = Array.from(
    new Set(tokens.filter((token) => token.type === "skill").map((token) => token.value)),
  );
  const directive = buildMultiPresetDelegationDirectives({
    presets: [selectedPreset],
    ...(skillNames.length > 0 ? { skillNames } : {}),
    ...(hasImageAttachments ? { hasImageAttachments: true } : {}),
    ...(options.imageAttachmentIds && options.imageAttachmentIds.length > 0
      ? { imageAttachmentIds: options.imageAttachmentIds }
      : {}),
  });
  const remainder = prompt.slice(nlMatch.stripEnd).trimEnd();
  const body = remainder.trim().length > 0 ? remainder : prompt.trimEnd();

  return {
    kind: "resolved",
    preset: selectedPreset,
    presets: [selectedPreset],
    expandedPrompt: `${body}\n\n${directive}`,
    ...(oneOffModelMention ? { oneOffModelMention } : {}),
  };
}
