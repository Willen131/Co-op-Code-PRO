import { collectComposerModelMentions } from "@coop-code/client-runtime/composer-model-mentions";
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
import {
  matchNaturalLanguagePresetPrefix,
  presetCandidates,
} from "./composerPresetMentionsMatcher";

type ComposerPresetCommandItem = Extract<ComposerCommandItem, { type: "preset" }>;

export function resolveComposerPreset(
  presets: ReadonlyArray<AgentPreset>,
  reference: string,
): AgentPreset | null {
  const candidates = presetCandidates(presets, reference);
  return candidates.length === 1 ? candidates[0]! : null;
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
  readonly selectedPresetIds?: ReadonlyArray<string>;
}

export type ComposerPresetSubmissionAnalysis =
  | {
      readonly kind: "passthrough";
      readonly expandedPrompt: string;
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
    };

interface ExplicitPresetMatch {
  readonly start: number;
  readonly end: number;
  readonly candidates: ReadonlyArray<AgentPreset>;
}

function collectMatchedExplicitPresetTokens(
  prompt: string,
  tokens: ReadonlyArray<ComposerInlineToken>,
  presets: ReadonlyArray<AgentPreset>,
): ExplicitPresetMatch[] {
  const matched: ExplicitPresetMatch[] = [];
  for (const token of tokens) {
    if (token.type !== "preset" || token.end > prompt.length) continue;
    let reference = token.value;
    if (token.source.startsWith("*") && !presets.some((p) => p.id === reference)) {
      // A star token ends at whitespace, but a preset's display name can span several words.
      for (const preset of presets) {
        const name = preset.name.trim();
        const end = token.start + 1 + name.length;
        if (
          name.length > reference.length &&
          (end === prompt.length || /\s/.test(prompt[end] ?? "")) &&
          prompt.slice(token.start + 1, end).toLowerCase() === name.toLowerCase()
        ) {
          reference = name;
        }
      }
    }
    const candidates = presetCandidates(presets, reference);
    if (candidates.length) {
      matched.push({
        start: token.start,
        end: token.end + reference.length - token.value.length,
        candidates,
      });
    }
  }
  return matched;
}

function selectedCandidate(
  candidates: ReadonlyArray<AgentPreset>,
  options: AnalyzeComposerPresetSubmissionOptions,
) {
  return candidates.length === 1
    ? candidates[0]
    : candidates.find(
        ({ id }) => id === options.selectedPresetId || options.selectedPresetIds?.includes(id),
      );
}

function hasSubstantiveTaskRemainder(
  prompt: string,
  stripEnd: number,
  tokens: ReadonlyArray<ComposerInlineToken>,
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
  for (const mention of collectComposerModelMentions(prompt)) {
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
  const analysis = analyzeComposerPresetSubmission(prompt, presets, options);
  return analysis.kind === "resolved" ? analysis.expandedPrompt : prompt;
}

function appendDirectives(
  body: string,
  presets: ReadonlyArray<AgentPreset>,
  tokens: ReadonlyArray<ComposerInlineToken>,
  options: ExpandComposerPresetDelegationOptions,
): string {
  const skillNames = Array.from(
    new Set(tokens.filter((token) => token.type === "skill").map((token) => token.value)),
  );
  const directives = buildMultiPresetDelegationDirectives({
    presets,
    ...(skillNames.length > 0 ? { skillNames } : {}),
    ...(options.hasImageAttachments || options.imageAttachmentIds?.length
      ? { hasImageAttachments: true }
      : {}),
    ...(options.imageAttachmentIds && options.imageAttachmentIds.length > 0
      ? { imageAttachmentIds: options.imageAttachmentIds }
      : {}),
  });

  return `${body.trimEnd()}\n\n${directives}`;
}

export function promptTargetsVisionPreset(
  prompt: string,
  presets: ReadonlyArray<AgentPreset>,
): boolean {
  if (!prompt.trim() || presets.length === 0) return false;
  const tokens = collectComposerInlineTokens(`${prompt}\n`);
  const explicitMatched = collectMatchedExplicitPresetTokens(prompt, tokens, presets);
  if (explicitMatched.length > 0) {
    return explicitMatched.some(({ candidates }) => candidates.some(presetSupportsVisionInput));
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
  if (!prompt.trim() || presets.length === 0) {
    return { kind: "passthrough", expandedPrompt: prompt };
  }
  const tokens = collectComposerInlineTokens(`${prompt}\n`);
  const explicitMatched = collectMatchedExplicitPresetTokens(prompt, tokens, presets);
  const nlMatch = matchNaturalLanguagePresetPrefix(prompt, presets);
  const hasImageAttachments =
    options.hasImageAttachments === true || (options.imageAttachmentIds?.length ?? 0) > 0;
  const hasAnyAttachments = options.hasAttachments === true || hasImageAttachments;

  if (explicitMatched.length > 0) {
    let rewritten = prompt;
    const chosen: AgentPreset[] = [];
    for (const { candidates } of explicitMatched) {
      const preset = selectedCandidate(candidates, options);
      if (!preset) {
        return { kind: "ambiguous", presetName: candidates[0]!.name, candidates };
      }
      chosen.push(preset);
    }
    // Keep IDs from the original tokens. Re-parsing the display names can select another preset.
    for (let i = explicitMatched.length - 1; i >= 0; i -= 1) {
      const { start, end } = explicitMatched[i]!;
      rewritten = `${rewritten.slice(0, start)}*${chosen[i]!.name}${rewritten.slice(end)}`;
    }
    if (
      nlMatch &&
      explicitMatched.every((item) => item.start >= nlMatch.stripEnd) &&
      chosen.some((preset) => nlMatch.candidates.some((candidate) => candidate.id === preset.id))
    ) {
      rewritten = rewritten.slice(nlMatch.stripEnd);
    }
    const uniquePresets = Array.from(new Map(chosen.map((preset) => [preset.id, preset])).values());
    return {
      kind: "resolved",
      preset: uniquePresets[0]!,
      presets: uniquePresets,
      expandedPrompt: appendDirectives(rewritten, uniquePresets, tokens, options),
    };
  }

  if (!nlMatch) {
    return { kind: "passthrough", expandedPrompt: prompt };
  }

  if (!hasAnyAttachments && !hasSubstantiveTaskRemainder(prompt, nlMatch.stripEnd, tokens)) {
    return { kind: "missing-task", presetName: nlMatch.presetName };
  }

  const selectedPreset = selectedCandidate(nlMatch.candidates, options);
  if (!selectedPreset) {
    return {
      kind: "ambiguous",
      presetName: nlMatch.presetName,
      candidates: nlMatch.candidates,
    };
  }

  const remainder = prompt.slice(nlMatch.stripEnd).trimEnd();
  const body = remainder.trim().length > 0 ? remainder : prompt.trimEnd();

  return {
    kind: "resolved",
    preset: selectedPreset,
    presets: [selectedPreset],
    expandedPrompt: appendDirectives(body, [selectedPreset], tokens, options),
  };
}
