import type { AgentPreset } from "@coop-code/contracts";

export interface VisionOffloadDecisionInput {
  readonly hasImageAttachments: boolean;
  readonly mainModelSupportsVision: boolean;
  readonly delegatedPresetsSupportVision: boolean;
}

export interface OffloadedImageDescriptor {
  readonly attachmentId: string;
  readonly name: string;
  readonly mimeType: string;
}

export interface FormatOffloadedImagePlaceholderInput {
  readonly images: ReadonlyArray<OffloadedImageDescriptor>;
  readonly mainModelSupportsVision: boolean;
  readonly visionDelegatedPresetIds: ReadonlyArray<string>;
  readonly availableVisionPresetIds?: ReadonlyArray<string> | undefined;
}

const EXPLICIT_VISION_TAG_RE = /(?:vision|[-_]vl|vl-|omni|multimodal|internvl)/;

const EXPLICIT_MULTIMODAL_PATTERNS: ReadonlyArray<RegExp> = [
  EXPLICIT_VISION_TAG_RE,
  /claude-(?:3|4|5|opus|sonnet|haiku)/,
  /gpt-(?:4o|4\.1|4-turbo|5|6)/,
  /gemini/,
  /grok-(?:2-vision|3|4|build)/,
  /o4-mini/,
  /(?:^|[^a-z0-9])o3(?!-mini)(?:$|[^a-z0-9])/,
  /composer-/,
  /pixtral/,
  /llava/,
  /minicpm-v/,
  /qwen(?:2|2\.5)?-vl/,
  /glm-4(?:\.5)?v/,
];

const TEXT_ONLY_PATTERNS: ReadonlyArray<RegExp> = [
  /o1-mini/,
  /o3-mini/,
  /qwen(?:2\.5|3)?-coder/,
  /codestral/,
  /starcoder/,
  /glm-4-(?:flash|air|plus)/,
  /glm-4\.5-air/,
  /glm-4\.[67](?!v)/,
  /minimax-m/,
];

const TEXT_ONLY_UNLESS_VISION_PATTERNS: ReadonlyArray<RegExp> = [/deepseek/, /kimi-k2/, /mimo-/];

export function shouldOffloadMainTurnImages(input: VisionOffloadDecisionInput): boolean {
  return (
    input.hasImageAttachments &&
    (input.delegatedPresetsSupportVision || !input.mainModelSupportsVision)
  );
}

export function modelSupportsVisionInput(input: {
  readonly model: string;
  readonly providerInstanceId?: string | null | undefined;
  readonly driverKind?: string | null | undefined;
  readonly supportsVision?: boolean | undefined;
}): boolean {
  if (typeof input.supportsVision === "boolean") {
    return input.supportsVision;
  }
  const normalized = input.model.toLowerCase().trim();
  if (!normalized) {
    return true;
  }
  if (normalized.includes("text-only")) {
    return false;
  }
  const hasExplicitVisionTag = EXPLICIT_VISION_TAG_RE.test(normalized);
  if (!hasExplicitVisionTag) {
    if (TEXT_ONLY_UNLESS_VISION_PATTERNS.some((pattern) => pattern.test(normalized))) {
      return false;
    }
    if (TEXT_ONLY_PATTERNS.some((pattern) => pattern.test(normalized))) {
      return false;
    }
  }
  if (EXPLICIT_MULTIMODAL_PATTERNS.some((pattern) => pattern.test(normalized))) {
    return true;
  }
  return true;
}

export function presetSupportsVisionInput(
  preset: Pick<AgentPreset, "id" | "name" | "modelSelection" | "instructions">,
): boolean {
  return modelSupportsVisionInput({
    model: preset.modelSelection.model,
    providerInstanceId: preset.modelSelection.instanceId,
  });
}

function dedupeTrimmedStrings(values: ReadonlyArray<string> | undefined): ReadonlyArray<string> {
  if (!values || values.length === 0) return [];
  const seen = new Set<string>();
  const result: string[] = [];
  for (const value of values) {
    const trimmed = value.trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    result.push(trimmed);
  }
  return result;
}

export function formatOffloadedImagePlaceholder(
  input: FormatOffloadedImagePlaceholderInput,
): string {
  if (input.images.length === 0) {
    return "";
  }
  const attachmentIds = dedupeTrimmedStrings(input.images.map((image) => image.attachmentId));
  const visionDelegatedIds = dedupeTrimmedStrings(input.visionDelegatedPresetIds);
  const availableVisionIds = dedupeTrimmedStrings(input.availableVisionPresetIds);

  const lines = [
    "[Attached images withheld from this turn's direct model input]",
    ...input.images.map(
      (image) =>
        `- attachmentId: ${image.attachmentId} | name: ${image.name} | mimeType: ${image.mimeType}`,
    ),
  ];

  if (visionDelegatedIds.length > 0) {
    const presetList = visionDelegatedIds.map((id) => `"${id}"`).join(", ");
    lines.push(
      `Pass \`attachmentIds: ${JSON.stringify(attachmentIds)}\` to \`delegate_task\` for the delegated vision preset(s): ${presetList}. Do not forward images to text-only presets.`,
    );
  } else if (!input.mainModelSupportsVision) {
    if (availableVisionIds.length > 0) {
      const presetList = availableVisionIds.map((id) => `"${id}"`).join(", ");
      lines.push(
        `The current main model does not support direct image input. Delegate image inspection via \`delegate_task\` with \`attachmentIds: ${JSON.stringify(attachmentIds)}\` to an available vision preset (${presetList}).`,
      );
    } else {
      lines.push(
        "The current main model does not support direct image input, and no vision preset is available. Tell the user to switch to a multimodal model or invoke `*vision` to inspect these images.",
      );
    }
  } else {
    lines.push(
      `If delegating image inspection, pass \`attachmentIds: ${JSON.stringify(attachmentIds)}\` to a vision-capable preset via \`delegate_task\`.`,
    );
  }

  return lines.join("\n");
}

export function buildMultiPresetDelegationDirectives(input: {
  readonly presets: ReadonlyArray<AgentPreset>;
  readonly skillNames?: ReadonlyArray<string> | undefined;
  readonly hasImageAttachments?: boolean | undefined;
  readonly imageAttachmentIds?: ReadonlyArray<string> | undefined;
}): string {
  const uniquePresets: AgentPreset[] = [];
  const seenPresetIds = new Set<string>();
  for (const preset of input.presets) {
    if (seenPresetIds.has(preset.id)) continue;
    seenPresetIds.add(preset.id);
    uniquePresets.push(preset);
  }
  if (uniquePresets.length === 0) {
    return "";
  }

  const skills = dedupeTrimmedStrings(input.skillNames);
  const imageAttachmentIds = dedupeTrimmedStrings(input.imageAttachmentIds);
  const hasImages = Boolean(input.hasImageAttachments || imageAttachmentIds.length > 0);
  const attachmentInstruction =
    imageAttachmentIds.length > 0
      ? `pass \`attachmentIds: ${JSON.stringify(imageAttachmentIds)}\``
      : "forward the attached image `attachmentIds`";

  const firstPreset = uniquePresets[0];
  if (uniquePresets.length === 1 && firstPreset) {
    const parts = [
      `Delegate this task in a child session via \`delegate_task\` with \`presetId: "${firstPreset.id}"\` (one-off child delegation; preserve the preset's own budget and read-only contract, and do not change this thread's own model or runtimeMode).`,
    ];
    if (skills.length > 0) {
      parts.push(
        `Pass \`skills: ${JSON.stringify(skills)}\` stacked onto the preset instructions.`,
      );
    }
    if (hasImages && presetSupportsVisionInput(firstPreset)) {
      parts.push(`Include attached images: ${attachmentInstruction}.`);
    }
    return parts.join(" ");
  }

  const header = `Launch ${uniquePresets.length} parallel \`delegate_task\` calls in the same turn (one per preset; preserve each preset's own \`presetId\`, budget, and read-only contract, and do not change this thread's own model or runtimeMode):`;
  const bullets = uniquePresets.map((preset) => {
    const details: string[] = [];
    if (skills.length > 0) {
      details.push(`pass \`skills: ${JSON.stringify(skills)}\``);
    }
    if (hasImages) {
      if (presetSupportsVisionInput(preset)) {
        details.push(`${attachmentInstruction} to inspect the attached images`);
      } else {
        details.push("text-only preset; omit image attachments");
      }
    }
    const suffix = details.length > 0 ? `: ${details.join("; ")}.` : ".";
    return `- \`presetId: "${preset.id}"\` (*${preset.name})${suffix}`;
  });
  return [header, ...bullets].join("\n");
}
