import { ProviderInstanceId, type AgentPreset } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  buildMultiPresetDelegationDirectives,
  formatOffloadedImagePlaceholder,
  modelSupportsVisionInput,
  presetSupportsVisionInput,
  shouldOffloadMainTurnImages,
} from "./visionOffload.ts";

function makePreset(id: string, name: string, model: string, readOnly = true): AgentPreset {
  return {
    id,
    name,
    modelSelection: {
      instanceId: ProviderInstanceId.make("codex"),
      model,
    },
    readOnly,
    maxContextTokens: 64_000,
    maxTurnsFallback: 15,
    instructions: "",
  };
}

describe("shouldOffloadMainTurnImages", () => {
  it("matches all four quadrants and the no-image edge case", () => {
    // Q1: no preset / no vision preset + vision main -> keep images on main turn
    expect(
      shouldOffloadMainTurnImages({
        hasImageAttachments: true,
        mainModelSupportsVision: true,
        delegatedPresetsSupportVision: false,
      }),
    ).toBe(false);

    // Q2: text-only preset + vision main -> keep images on main turn
    expect(
      shouldOffloadMainTurnImages({
        hasImageAttachments: true,
        mainModelSupportsVision: true,
        delegatedPresetsSupportVision: false,
      }),
    ).toBe(false);

    // Q3: at least one vision preset delegated -> offload from main turn
    expect(
      shouldOffloadMainTurnImages({
        hasImageAttachments: true,
        mainModelSupportsVision: true,
        delegatedPresetsSupportVision: true,
      }),
    ).toBe(true);

    // Q4: text-only main model -> offload regardless of preset delegation
    expect(
      shouldOffloadMainTurnImages({
        hasImageAttachments: true,
        mainModelSupportsVision: false,
        delegatedPresetsSupportVision: false,
      }),
    ).toBe(true);
    expect(
      shouldOffloadMainTurnImages({
        hasImageAttachments: true,
        mainModelSupportsVision: false,
        delegatedPresetsSupportVision: true,
      }),
    ).toBe(true);

    // No image attachments -> never offload
    expect(
      shouldOffloadMainTurnImages({
        hasImageAttachments: false,
        mainModelSupportsVision: false,
        delegatedPresetsSupportVision: true,
      }),
    ).toBe(false);
  });
});

describe("modelSupportsVisionInput", () => {
  it.each([
    "claude-3-7-sonnet",
    "claude-sonnet-4-6",
    "claude-opus-4-6",
    "claude-haiku-4-5",
    "gpt-4o",
    "gpt-4.1",
    "gpt-4-turbo",
    "gpt-5.4",
    "gpt-6",
    "gemini-2.5-pro",
    "grok-2-vision",
    "grok-3",
    "grok-4",
    "grok-build",
    "o4-mini",
    "o3",
    "openai/o3-pro",
    "composer-1",
    "pixtral-large",
    "llava-v1.6",
    "minicpm-v-2.6",
    "qwen2-vl-72b",
    "qwen2.5-vl-72b",
    "qwen-vl-max",
    "glm-4v",
    "glm-4.5v",
    "internvl2.5",
    "deepseek-vl2",
    "deepseek-vision",
    "kimi-k2-vl",
    "mimo-vl-7b",
    "unknown-future-model",
  ])("returns true for multimodal or unknown slug %s", (model) => {
    expect(modelSupportsVisionInput({ model })).toBe(true);
  });

  it.each([
    "deepseek-v4.1-flash[1m]",
    "deepseek-chat",
    "deepseek-reasoner",
    "qwen-coder",
    "qwen2.5-coder-32b",
    "qwen3-coder",
    "codestral-latest",
    "starcoder2",
    "o1-mini",
    "o3-mini",
    "custom-text-only",
    "glm-4-flash",
    "glm-4-air",
    "glm-4-plus",
    "glm-4.5-air",
    "glm-4.6",
    "glm-4.7",
    "kimi-k2-0905",
    "minimax-m2.5",
    "mimo-v2-flash",
  ])("returns false for text-only slug %s", (model) => {
    expect(modelSupportsVisionInput({ model })).toBe(false);
  });

  it("respects explicit supportsVision overrides", () => {
    expect(modelSupportsVisionInput({ model: "deepseek-chat", supportsVision: true })).toBe(true);
    expect(modelSupportsVisionInput({ model: "claude-opus-4-6", supportsVision: false })).toBe(
      false,
    );
  });
});

describe("presetSupportsVisionInput", () => {
  it("evaluates vision capability from the preset model selection", () => {
    expect(presetSupportsVisionInput(makePreset("vision", "Vision", "gemini-2.5-pro"))).toBe(true);
    expect(presetSupportsVisionInput(makePreset("scout", "Scout", "deepseek-v4.1-flash[1m]"))).toBe(
      false,
    );
  });
});

describe("formatOffloadedImagePlaceholder", () => {
  const images = [
    { attachmentId: "att-1", name: "screen.png", mimeType: "image/png" },
    { attachmentId: "att-2", name: "diagram.webp", mimeType: "image/webp" },
  ] as const;

  it("returns an empty string when there are no images", () => {
    expect(
      formatOffloadedImagePlaceholder({
        images: [],
        mainModelSupportsVision: false,
        visionDelegatedPresetIds: [],
      }),
    ).toBe("");
  });

  it("guides forwarding attachmentIds to delegated vision presets", () => {
    const output = formatOffloadedImagePlaceholder({
      images,
      mainModelSupportsVision: true,
      visionDelegatedPresetIds: ["vision"],
    });
    expect(output).toContain("att-1");
    expect(output).toContain("screen.png");
    expect(output).toContain("image/png");
    expect(output).toContain('attachmentIds: ["att-1","att-2"]');
    expect(output).toContain('"vision"');
    expect(output).toContain("delegate_task");
  });

  it("suggests available vision presets when the main model is text-only", () => {
    const output = formatOffloadedImagePlaceholder({
      images,
      mainModelSupportsVision: false,
      visionDelegatedPresetIds: [],
      availableVisionPresetIds: ["vision", "ui-eye"],
    });
    expect(output).toContain("does not support direct image input");
    expect(output).toContain('attachmentIds: ["att-1","att-2"]');
    expect(output).toContain('"vision"');
    expect(output).toContain('"ui-eye"');
  });

  it("instructs telling the user to switch models or invoke *vision when none are available", () => {
    const output = formatOffloadedImagePlaceholder({
      images,
      mainModelSupportsVision: false,
      visionDelegatedPresetIds: [],
      availableVisionPresetIds: [],
    });
    expect(output).toContain("does not support direct image input");
    expect(output).toContain("multimodal");
    expect(output).toContain("*vision");
  });
});

describe("buildMultiPresetDelegationDirectives", () => {
  const visionPreset = makePreset("vision", "Vision", "gemini-2.5-pro");
  const scoutPreset = makePreset("scout", "Scout", "deepseek-v4.1-flash[1m]");
  const reviewerPreset = makePreset("reviewer", "Reviewer", "qwen3-coder");

  it("handles a single vision preset and omits images for a single text-only preset", () => {
    expect(buildMultiPresetDelegationDirectives({ presets: [] })).toBe("");

    const visionDirective = buildMultiPresetDelegationDirectives({
      presets: [visionPreset],
      skillNames: ["ui-audit"],
      hasImageAttachments: true,
      imageAttachmentIds: ["att-1"],
    });
    expect(visionDirective).toContain('presetId: "vision"');
    expect(visionDirective).toContain('skills: ["ui-audit"]');
    expect(visionDirective).toContain('attachmentIds: ["att-1"]');

    const scoutDirective = buildMultiPresetDelegationDirectives({
      presets: [scoutPreset],
      hasImageAttachments: true,
      imageAttachmentIds: ["att-1"],
    });
    expect(scoutDirective).toContain('presetId: "scout"');
    expect(scoutDirective).not.toContain("attachmentIds");
  });

  it("forwards attachmentIds only to vision presets in multi-preset directives", () => {
    const output = buildMultiPresetDelegationDirectives({
      presets: [visionPreset, scoutPreset],
      hasImageAttachments: true,
      imageAttachmentIds: ["att-1", "att-2"],
    });
    const lines = output.split("\n");
    expect(lines[0]).toContain("parallel");
    expect(lines[0]).toContain("delegate_task");

    const visionLine = lines.find((line) => line.includes('presetId: "vision"')) ?? "";
    const scoutLine = lines.find((line) => line.includes('presetId: "scout"')) ?? "";
    expect(visionLine).toContain('attachmentIds: ["att-1","att-2"]');
    expect(scoutLine).not.toContain("attachmentIds");
  });

  it("builds parallel directives for multiple text-only presets without attachment instructions", () => {
    const output = buildMultiPresetDelegationDirectives({
      presets: [scoutPreset, reviewerPreset],
      skillNames: ["sec-check"],
    });
    expect(output).toContain("parallel");
    expect(output).toContain('presetId: "scout"');
    expect(output).toContain('presetId: "reviewer"');
    expect(output).toContain('skills: ["sec-check"]');
    expect(output).not.toContain("attachmentIds");
  });
});
