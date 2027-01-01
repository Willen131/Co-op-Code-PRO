import {
  type ModelCapabilities,
  ProviderDriverKind,
  type ProviderOptionDescriptor,
} from "@coop-code/contracts";
import { type CustomModelDefinition, createModelCapabilities } from "@coop-code/shared/model";
import { msg } from "gt-react";

import { m, type MessageResolver } from "../../i18n/messages";

export interface EditorChoice {
  readonly key: string;
  readonly id: string;
  readonly label: string;
  readonly isDefault: boolean;
  readonly description?: string;
}

export interface EditorDescriptor {
  readonly key: string;
  readonly type: "select" | "boolean";
  readonly id: string;
  readonly label: string;
  readonly choices: ReadonlyArray<EditorChoice>;
  readonly currentBooleanValue?: boolean | undefined;
  readonly description?: string | undefined;
  readonly role?: "reasoning" | undefined;
}

export interface CustomModelDraft {
  readonly slug: string;
  readonly name: string;
  readonly descriptors: ReadonlyArray<EditorDescriptor>;
  readonly maxContextTokensInput?: string | undefined;
  readonly autoCompactThresholdInput?: string | undefined;
}

interface DescriptorPreset {
  readonly id: string;
  readonly label: string;
  readonly type: "select" | "boolean";
  readonly role?: "reasoning" | undefined;
  readonly choices?: ReadonlyArray<{ id: string; label: string; isDefault?: boolean }>;
}

const EFFORT_CHOICES = [
  { id: "low", label: msg("Low", { $context: "reasoning level" }) },
  { id: "medium", label: msg("Medium", { $context: "reasoning level" }), isDefault: true },
  { id: "high", label: msg("High", { $context: "reasoning level" }) },
  { id: "xhigh", label: msg("Extra High", { $context: "reasoning level" }) },
] as const;

export const DESCRIPTOR_PRESETS_BY_KIND: Partial<
  Record<ProviderDriverKind, ReadonlyArray<DescriptorPreset>>
> = {
  [ProviderDriverKind.make("codex")]: [
    {
      id: "reasoningEffort",
      label: msg("Reasoning", { $context: "model option name" }),
      type: "select",
      choices: EFFORT_CHOICES,
    },
    {
      id: "serviceTier",
      label: msg("Speed", { $context: "model option name" }),
      type: "select",
      choices: [
        { id: "default", label: msg("Standard", { $context: "speed tier" }), isDefault: true },
        { id: "fast", label: msg("Fast", { $context: "speed tier" }) },
      ],
    },
  ],
  [ProviderDriverKind.make("claudeAgent")]: [
    {
      id: "effort",
      label: msg("Reasoning", { $context: "model option name" }),
      type: "select",
      choices: [
        { id: "low", label: msg("Low", { $context: "reasoning level" }) },
        { id: "medium", label: msg("Medium", { $context: "reasoning level" }) },
        { id: "high", label: msg("High", { $context: "reasoning level" }), isDefault: true },
        { id: "xhigh", label: msg("Extra High", { $context: "reasoning level" }) },
        { id: "max", label: msg("Max", { $context: "reasoning level" }) },
      ],
    },
    { id: "fastMode", label: msg("Fast Mode", { $context: "model option name" }), type: "boolean" },
    { id: "thinking", label: msg("Thinking", { $context: "model option name" }), type: "boolean" },
    {
      id: "ultracode",
      label: msg("Ultracode", { $context: "model option name" }),
      type: "boolean",
    },
  ],
  [ProviderDriverKind.make("cursor")]: [
    {
      id: "reasoning",
      label: msg("Reasoning", { $context: "model option name" }),
      type: "select",
      choices: EFFORT_CHOICES,
    },
    { id: "fastMode", label: msg("Fast Mode", { $context: "model option name" }), type: "boolean" },
    { id: "thinking", label: msg("Thinking", { $context: "model option name" }), type: "boolean" },
  ],
  [ProviderDriverKind.make("grok")]: [
    {
      id: "reasoningEffort",
      label: msg("Reasoning", { $context: "model option name" }),
      type: "select",
      choices: EFFORT_CHOICES,
    },
  ],
  [ProviderDriverKind.make("fx")]: [
    {
      id: "effort",
      label: msg("Reasoning", { $context: "model option name" }),
      type: "select",
      choices: EFFORT_CHOICES,
    },
  ],
  [ProviderDriverKind.make("antigravity")]: [
    {
      id: "thought_level",
      label: msg("Reasoning", { $context: "model option name" }),
      type: "select",
      role: "reasoning",
      choices: EFFORT_CHOICES,
    },
    {
      id: "effort",
      label: msg("Effort", { $context: "model option name" }),
      type: "select",
      choices: EFFORT_CHOICES,
    },
  ],
  [ProviderDriverKind.make("kiro")]: [
    {
      id: "effort",
      label: msg("Reasoning", { $context: "model option name" }),
      type: "select",
      choices: EFFORT_CHOICES,
    },
    {
      id: "agent",
      label: msg("Agent", { $context: "model option name" }),
      type: "select",
      choices: [
        {
          id: "default",
          label: msg("Default", { $context: "marks the default choice" }),
          isDefault: true,
        },
      ],
    },
  ],
  [ProviderDriverKind.make("pi")]: [
    {
      id: "thinking",
      label: msg("Thinking", { $context: "model option name" }),
      type: "select",
      choices: [
        { id: "off", label: msg("Off", { $context: "reasoning level" }) },
        { id: "minimal", label: msg("Minimal", { $context: "reasoning level" }) },
        { id: "low", label: msg("Low", { $context: "reasoning level" }) },
        { id: "medium", label: msg("Medium", { $context: "reasoning level" }), isDefault: true },
        { id: "high", label: msg("High", { $context: "reasoning level" }) },
        { id: "xhigh", label: msg("Extra High", { $context: "reasoning level" }) },
      ],
    },
  ],
  [ProviderDriverKind.make("muse")]: [
    {
      id: "reasoningEffort",
      label: msg("Reasoning", { $context: "model option name" }),
      type: "select",
      choices: EFFORT_CHOICES,
    },
  ],
  [ProviderDriverKind.make("acpRegistry")]: [
    {
      id: "thought_level",
      label: msg("Reasoning", { $context: "model option name" }),
      type: "select",
      role: "reasoning",
      choices: EFFORT_CHOICES,
    },
  ],
  [ProviderDriverKind.make("opencode")]: [
    {
      id: "variant",
      label: msg("Reasoning", { $context: "model option name" }),
      type: "select",
      choices: EFFORT_CHOICES,
    },
    {
      id: "agent",
      label: msg("Agent", { $context: "model option name" }),
      type: "select",
      choices: [
        { id: "build", label: msg("Build", { $context: "OpenCode agent name" }), isDefault: true },
        { id: "plan", label: msg("Plan", { $context: "OpenCode agent name" }) },
      ],
    },
  ],
};

let nextKey = 0;
function newEditorKey(): string {
  nextKey += 1;
  return `k${nextKey}`;
}

export function choiceFromPreset(choice: {
  id: string;
  label: string;
  isDefault?: boolean;
}): EditorChoice {
  return { key: newEditorKey(), id: choice.id, label: choice.label, isDefault: !!choice.isDefault };
}

export function descriptorFromPreset(preset: DescriptorPreset): EditorDescriptor {
  return {
    key: newEditorKey(),
    type: preset.type,
    id: preset.id,
    label: preset.label,
    ...(preset.role !== undefined ? { role: preset.role } : {}),
    choices: (preset.choices ?? []).map(choiceFromPreset),
  };
}

export function emptyEditorDescriptor(): EditorDescriptor {
  return { key: newEditorKey(), type: "select", id: "", label: "", choices: [] };
}

export function emptyEditorChoice(): EditorChoice {
  return { key: newEditorKey(), id: "", label: "", isDefault: false };
}

/** Custom entries lack runtime profiles for prompt-injected choices, so do not store them as ordinary
 * options. */
function descriptorToEditor(descriptor: ProviderOptionDescriptor): EditorDescriptor {
  const promptInjected = new Set(
    descriptor.type === "select" ? (descriptor.promptInjectedValues ?? []) : [],
  );
  const choices =
    descriptor.type === "select"
      ? descriptor.options.filter((option) => !promptInjected.has(option.id))
      : [];
  const defaultChoice =
    choices.find((option) => option.id === descriptor.currentValue) ??
    choices.find((option) => option.isDefault);
  return {
    key: newEditorKey(),
    type: descriptor.type,
    id: descriptor.id,
    label: descriptor.label,
    ...(descriptor.description !== undefined ? { description: descriptor.description } : {}),
    ...(descriptor.type === "select" && descriptor.role !== undefined
      ? { role: descriptor.role }
      : {}),
    ...(descriptor.type === "boolean" && descriptor.currentValue !== undefined
      ? { currentBooleanValue: descriptor.currentValue }
      : {}),
    choices: choices.map((option) => ({
      key: newEditorKey(),
      id: option.id,
      label: option.label,
      ...(option.description !== undefined ? { description: option.description } : {}),
      isDefault: option === defaultChoice,
    })),
  };
}

function migrateLegacyUltracodeEditorDescriptors(
  descriptors: ReadonlyArray<EditorDescriptor>,
): EditorDescriptor[] {
  let sawLegacyUltracode = false;
  let hasUltracodeToggle = descriptors.some(
    (descriptor) => descriptor.id === "ultracode" && descriptor.type === "boolean",
  );
  const migrated: EditorDescriptor[] = descriptors.map((descriptor) => {
    if (descriptor.type !== "select" || descriptor.id !== "effort") {
      return descriptor;
    }
    const legacyChoice = descriptor.choices.find((choice) => choice.id.trim() === "ultracode");
    if (!legacyChoice) {
      return descriptor;
    }
    sawLegacyUltracode = true;
    const remaining = descriptor.choices.filter((choice) => choice.id.trim() !== "ultracode");
    if (!legacyChoice.isDefault || remaining.some((choice) => choice.isDefault)) {
      return { ...descriptor, choices: remaining };
    }
    const fallbackIndex =
      remaining.findIndex((choice) => choice.id.trim() === "xhigh") >= 0
        ? remaining.findIndex((choice) => choice.id.trim() === "xhigh")
        : remaining.findIndex((choice) => choice.id.trim() === "high") >= 0
          ? remaining.findIndex((choice) => choice.id.trim() === "high")
          : 0;
    return {
      ...descriptor,
      choices: remaining.map((choice, index) =>
        index === fallbackIndex ? { ...choice, isDefault: true } : choice,
      ),
    };
  });
  if (sawLegacyUltracode && !hasUltracodeToggle) {
    hasUltracodeToggle = true;
    migrated.push({
      key: newEditorKey(),
      type: "boolean",
      id: "ultracode",
      label: m(msg("Ultracode", { $context: "model option name" })),
      choices: [],
    });
  }
  return migrated;
}

function parseTokenOverrideInput(raw: string | undefined): number | null | "invalid" {
  const trimmed = (raw ?? "").trim().replace(/[,\s_]/gu, "");
  if (trimmed.length === 0) return null;
  if (!/^\d+$/u.test(trimmed)) return "invalid";
  const parsed = Number(trimmed);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : "invalid";
}

export function draftFromDefinition(entry: CustomModelDefinition): CustomModelDraft {
  return {
    slug: entry.slug,
    name: entry.name === entry.slug ? "" : entry.name,
    descriptors: migrateLegacyUltracodeEditorDescriptors(
      (entry.capabilities?.optionDescriptors ?? []).map(descriptorToEditor),
    ),
    maxContextTokensInput:
      entry.maxContextTokens !== undefined ? String(entry.maxContextTokens) : "",
    autoCompactThresholdInput:
      entry.autoCompactThreshold !== undefined ? String(entry.autoCompactThreshold) : "",
  };
}

/** Claude context choices require runtime suffix mappings that custom entries do not carry. */
export function descriptorsFromCapabilities(
  capabilities: ModelCapabilities | null | undefined,
  driverKind: ProviderDriverKind | null,
): EditorDescriptor[] {
  return migrateLegacyUltracodeEditorDescriptors(
    (capabilities?.optionDescriptors ?? [])
      .filter((descriptor) => driverKind !== "claudeAgent" || descriptor.id !== "contextWindow")
      .map(descriptorToEditor),
  );
}

const MAX_OPTION_VALUE_BYTES = 128;
const UTF8_ENCODER = new TextEncoder();
const ASCII_IDENTIFIER_PATTERN = /^[a-zA-Z0-9][a-zA-Z0-9._-]*$/u;

type DriverOptionRule =
  | { readonly type: "boolean" }
  | {
      readonly type: "select";
      readonly allowedValues?: ReadonlyArray<string>;
      readonly format?: "argument" | "identifier";
    };

const DRIVER_OPTION_RULES_BY_KIND: Partial<
  Record<ProviderDriverKind, Readonly<Record<string, DriverOptionRule>>>
> = {
  [ProviderDriverKind.make("codex")]: {
    reasoningEffort: {
      type: "select",
      allowedValues: [
        "none",
        "minimal",
        "low",
        "medium",
        "high",
        "xhigh",
        "max",
        "ultra",
        "persistent",
      ],
    },
    serviceTier: {
      type: "select",
      allowedValues: ["default", "priority", "fast", "flex", "auto", "standard"],
    },
    cyberAccessProgram: { type: "select", format: "identifier" },
  },
  [ProviderDriverKind.make("claudeAgent")]: {
    effort: { type: "select", allowedValues: ["low", "medium", "high", "xhigh", "max"] },
    thinking: { type: "boolean" },
    alwaysThinkingEnabled: { type: "boolean" },
    fastMode: { type: "boolean" },
    ultracode: { type: "boolean" },
  },
  [ProviderDriverKind.make("cursor")]: {
    reasoning: { type: "select", format: "argument" },
    fastMode: { type: "boolean" },
    thinking: { type: "boolean" },
  },
  [ProviderDriverKind.make("grok")]: {
    reasoningEffort: {
      type: "select",
      allowedValues: ["none", "minimal", "low", "medium", "high", "xhigh"],
    },
  },
  [ProviderDriverKind.make("fx")]: {
    effort: { type: "select", format: "argument" },
  },
  [ProviderDriverKind.make("opencode")]: {
    variant: { type: "select", format: "argument" },
    agent: { type: "select", format: "argument" },
  },
  [ProviderDriverKind.make("antigravity")]: {
    effort: { type: "select", format: "argument" },
    thought_level: { type: "select", format: "argument" },
  },
  [ProviderDriverKind.make("kiro")]: {
    effort: { type: "select", format: "argument" },
    agent: { type: "select", format: "argument" },
  },
  [ProviderDriverKind.make("pi")]: {
    thinking: {
      type: "select",
      allowedValues: ["off", "minimal", "low", "medium", "high", "xhigh"],
    },
  },
  [ProviderDriverKind.make("muse")]: {
    reasoningEffort: { type: "select", format: "argument" },
  },
  [ProviderDriverKind.make("acpRegistry")]: {
    thought_level: { type: "select", format: "argument" },
  },
};

function hasControlChar(value: string): boolean {
  for (let index = 0; index < value.length; index++) {
    const code = value.charCodeAt(index);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

function isWithinOptionByteLimit(value: string): boolean {
  return UTF8_ENCODER.encode(value).byteLength <= MAX_OPTION_VALUE_BYTES;
}

export function validateDraft(
  draft: CustomModelDraft,
  resolve: MessageResolver = m,
  driverKind: ProviderDriverKind | null = null,
): string | null {
  const maxContextTokens = parseTokenOverrideInput(draft.maxContextTokensInput);
  if (maxContextTokens === "invalid") {
    return resolve(
      msg("Context limit must be a positive integer.", {
        $context: "custom model editor validation",
      }),
    );
  }
  const autoCompactThreshold = parseTokenOverrideInput(draft.autoCompactThresholdInput);
  if (autoCompactThreshold === "invalid") {
    return resolve(
      msg("Auto-compact threshold must be a positive integer.", {
        $context: "custom model editor validation",
      }),
    );
  }
  if (
    maxContextTokens !== null &&
    autoCompactThreshold !== null &&
    autoCompactThreshold >= maxContextTokens
  ) {
    return resolve(
      msg("Auto-compact threshold must be smaller than the context limit.", {
        $context: "custom model editor validation",
      }),
    );
  }
  const driverRules = driverKind ? DRIVER_OPTION_RULES_BY_KIND[driverKind] : undefined;
  const seenIds = new Set<string>();
  for (const [index, descriptor] of draft.descriptors.entries()) {
    const position = index + 1;
    const id = descriptor.id.trim();
    if (!id) return resolve(msg("Option {position} needs an id.", { position }));
    if (!isWithinOptionByteLimit(id) || hasControlChar(id)) {
      return resolve(
        msg('Option {position}: id "{id}" contains invalid characters or is too long.', {
          position,
          id,
        }),
      );
    }
    if (seenIds.has(id))
      return resolve(msg('Option {position}: id "{id}" is used twice.', { position, id }));
    seenIds.add(id);
    if (!descriptor.label.trim())
      return resolve(msg("Option {position} needs a label.", { position }));
    const rule = driverRules?.[id];
    if (rule && descriptor.type !== rule.type) {
      return resolve(
        rule.type === "boolean"
          ? msg('Option {position}: "{id}" must be a toggle option.', { position, id })
          : msg('Option {position}: "{id}" must be a choices option.', { position, id }),
      );
    }
    if (descriptor.type !== "select") continue;
    if (descriptor.choices.length === 0)
      return resolve(msg("Option {position} needs at least one choice.", { position }));
    const seenChoices = new Set<string>();
    for (const choice of descriptor.choices) {
      const choiceId = choice.id.trim();
      if (!choiceId)
        return resolve(msg("Option {position} has a choice without a value.", { position }));
      if (!isWithinOptionByteLimit(choiceId) || hasControlChar(choiceId)) {
        return resolve(
          msg(
            'Option {position}: choice "{choiceId}" contains invalid characters or is too long.',
            {
              position,
              choiceId,
            },
          ),
        );
      }
      if (id === "effort" && choiceId.toLowerCase() === "ultrathink") {
        return resolve(
          msg(
            'Option {position}: "{choiceId}" is prompt-injected and cannot be saved as an option choice.',
            { position, choiceId },
          ),
        );
      }
      if (driverKind === "claudeAgent" && id === "effort" && choiceId === "ultracode") {
        return resolve(
          msg('Option {position}: use the "ultracode" toggle option instead of an effort choice.', {
            position,
          }),
        );
      }
      if (seenChoices.has(choiceId)) {
        return resolve(
          msg('Option {position}: choice "{choiceId}" is used twice.', { position, choiceId }),
        );
      }
      seenChoices.add(choiceId);
      if (rule?.type === "select") {
        if (rule.allowedValues && !rule.allowedValues.includes(choiceId)) {
          return resolve(
            msg('Option {position}: choice "{choiceId}" is not supported for "{id}".', {
              position,
              choiceId,
              id,
            }),
          );
        }
        if (rule.format === "argument" && choiceId.startsWith("-")) {
          return resolve(
            msg('Option {position}: choice "{choiceId}" cannot start with "-".', {
              position,
              choiceId,
            }),
          );
        }
        if (rule.format === "identifier" && !ASCII_IDENTIFIER_PATTERN.test(choiceId)) {
          return resolve(
            msg('Option {position}: choice "{choiceId}" must be an ASCII identifier.', {
              position,
              choiceId,
            }),
          );
        }
      }
    }
  }
  return null;
}

export function definitionFromDraft(draft: CustomModelDraft): CustomModelDefinition {
  const descriptors: ProviderOptionDescriptor[] = draft.descriptors.map((descriptor) => {
    const id = descriptor.id.trim();
    const label = descriptor.label.trim();
    if (descriptor.type === "boolean") {
      return {
        id,
        label,
        type: "boolean",
        ...(descriptor.description !== undefined ? { description: descriptor.description } : {}),
        ...(descriptor.currentBooleanValue !== undefined
          ? { currentValue: descriptor.currentBooleanValue }
          : {}),
      };
    }
    const options = descriptor.choices.map((choice) => ({
      id: choice.id.trim(),
      label: choice.label.trim() || choice.id.trim(),
      ...(choice.description !== undefined ? { description: choice.description } : {}),
      ...(choice.isDefault ? { isDefault: true } : {}),
    }));
    const currentValue = options.find((option) => option.isDefault)?.id;
    return {
      id,
      label,
      type: "select",
      ...(descriptor.description !== undefined ? { description: descriptor.description } : {}),
      ...(descriptor.role !== undefined ? { role: descriptor.role } : {}),
      options,
      ...(currentValue ? { currentValue } : {}),
    };
  });
  const name = draft.name.trim();
  const maxContextTokens = parseTokenOverrideInput(draft.maxContextTokensInput);
  const autoCompactThreshold = parseTokenOverrideInput(draft.autoCompactThresholdInput);
  return {
    slug: draft.slug,
    name: name || draft.slug,
    capabilities:
      descriptors.length > 0 ? createModelCapabilities({ optionDescriptors: descriptors }) : null,
    ...(typeof maxContextTokens === "number" ? { maxContextTokens } : {}),
    ...(typeof autoCompactThreshold === "number" ? { autoCompactThreshold } : {}),
  };
}
