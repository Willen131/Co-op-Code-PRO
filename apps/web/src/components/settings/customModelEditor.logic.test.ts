import { describe, expect, it } from "vite-plus/test";
import { ProviderDriverKind, type ModelCapabilities } from "@coop-code/contracts";

import {
  DESCRIPTOR_PRESETS_BY_KIND,
  descriptorFromPreset,
  definitionFromDraft,
  descriptorsFromCapabilities,
  draftFromDefinition,
  validateDraft,
  type CustomModelDraft,
} from "./customModelEditor.logic";

const draft = (overrides: Partial<CustomModelDraft>): CustomModelDraft => ({
  slug: "my-model",
  name: "",
  descriptors: [],
  ...overrides,
});

describe("customModelEditor.logic", () => {
  it("round-trips a definition through the draft, marking the current value as default", () => {
    const definition = definitionFromDraft(
      draft({
        name: " My Model ",
        descriptors: [
          {
            key: "a",
            type: "select",
            id: "reasoningEffort",
            label: "Reasoning",
            choices: [
              { key: "a1", id: "low", label: "Low", isDefault: false },
              { key: "a2", id: "high", label: "", isDefault: true },
            ],
          },
          { key: "b", type: "boolean", id: "fastMode", label: "Fast Mode", choices: [] },
        ],
      }),
    );

    expect(definition).toEqual({
      slug: "my-model",
      name: "My Model",
      capabilities: {
        optionDescriptors: [
          {
            id: "reasoningEffort",
            label: "Reasoning",
            type: "select",
            options: [
              { id: "low", label: "Low" },
              { id: "high", label: "high", isDefault: true },
            ],
            currentValue: "high",
          },
          { id: "fastMode", label: "Fast Mode", type: "boolean" },
        ],
      },
    });

    const reopened = draftFromDefinition(definition);
    expect(reopened.name).toBe("My Model");
    expect(reopened.descriptors.map((descriptor) => descriptor.id)).toEqual([
      "reasoningEffort",
      "fastMode",
    ]);
    expect(reopened.descriptors[0]!.choices.map((choice) => choice.isDefault)).toEqual([
      false,
      true,
    ]);
  });

  it("preserves the current choice when it differs from the built-in default", () => {
    const descriptors = descriptorsFromCapabilities(
      {
        optionDescriptors: [
          {
            id: "effort",
            label: "Reasoning",
            type: "select",
            currentValue: "high",
            options: [
              { id: "low", label: "Low", isDefault: true },
              { id: "high", label: "High" },
            ],
          },
        ],
      },
      ProviderDriverKind.make("claudeAgent"),
    );
    expect(descriptors[0]!.choices.map((choice) => choice.isDefault)).toEqual([false, true]);
    expect(
      definitionFromDraft(draft({ descriptors })).capabilities?.optionDescriptors?.[0],
    ).toMatchObject({ currentValue: "high" });
  });

  it("drops prompt-injected choices when copying a built-in's descriptors", () => {
    const [copied] = descriptorsFromCapabilities(
      {
        optionDescriptors: [
          {
            id: "effort",
            label: "Reasoning",
            type: "select",
            options: [
              { id: "high", label: "High", isDefault: true },
              { id: "ultrathink", label: "Ultrathink" },
            ],
            promptInjectedValues: ["ultrathink"],
          },
        ],
      },
      ProviderDriverKind.make("claudeAgent"),
    );
    expect(copied!.choices.map((choice) => choice.id)).toEqual(["high"]);
  });

  it("excludes Claude context choices from presets and copies without changing other providers or authored entries", () => {
    const capabilities: ModelCapabilities = {
      optionDescriptors: [
        {
          id: "contextWindow",
          label: "Context",
          type: "select",
          options: [{ id: "1m", label: "1M", isDefault: true }],
        },
        { id: "thinking", label: "Thinking", type: "boolean", currentValue: true },
      ],
    };
    const claude = ProviderDriverKind.make("claudeAgent");
    const copied = definitionFromDraft(
      draft({ descriptors: descriptorsFromCapabilities(capabilities, claude) }),
    );
    expect(copied.capabilities?.optionDescriptors).toEqual([capabilities.optionDescriptors![1]]);
    const presets = definitionFromDraft(
      draft({
        descriptors: (DESCRIPTOR_PRESETS_BY_KIND[claude] ?? []).map(descriptorFromPreset),
      }),
    );
    expect(
      presets.capabilities?.optionDescriptors?.some((option) => option.id === "contextWindow"),
    ).toBe(false);
    const cursorCopy = descriptorsFromCapabilities(capabilities, ProviderDriverKind.make("cursor"));
    expect(cursorCopy.map((option) => option.id)).toEqual(["contextWindow", "thinking"]);
    const authored = { slug: "custom", name: "Custom", capabilities };
    expect(
      definitionFromDraft(draftFromDefinition(authored)).capabilities?.optionDescriptors?.[0],
    ).toMatchObject(capabilities.optionDescriptors![0]!);
  });

  it("rejects duplicate ids, blank ids, and selects without choices", () => {
    const select = (id: string, choices: Array<{ id: string }>) => ({
      key: id,
      type: "select" as const,
      id,
      label: "Label",
      choices: choices.map((choice) => ({
        key: choice.id,
        label: "",
        isDefault: false,
        ...choice,
      })),
    });

    expect(validateDraft(draft({ descriptors: [select("", [{ id: "a" }])] }))).toBe(
      "Option 1 needs an id.",
    );
    expect(
      validateDraft(
        draft({ descriptors: [select("effort", [{ id: "a" }]), select("effort", [{ id: "b" }])] }),
      ),
    ).toBe('Option 2: id "effort" is used twice.');
    expect(validateDraft(draft({ descriptors: [select("effort", [])] }))).toBe(
      "Option 1 needs at least one choice.",
    );
    expect(
      validateDraft(draft({ descriptors: [select("effort", [{ id: "a" }, { id: "a" }])] })),
    ).toBe('Option 1: choice "a" is used twice.');
    expect(validateDraft(draft({ descriptors: [select("effort", [{ id: "a" }])] }))).toBeNull();
  });

  it("validates, round-trips, and clears custom context window and auto-compact overrides", () => {
    expect(validateDraft(draft({ maxContextTokensInput: "0" }))).toBe(
      "Context limit must be a positive integer.",
    );
    expect(validateDraft(draft({ autoCompactThresholdInput: "-5" }))).toBe(
      "Auto-compact threshold must be a positive integer.",
    );
    expect(
      validateDraft(
        draft({ maxContextTokensInput: "200,000", autoCompactThresholdInput: "200,000" }),
      ),
    ).toBe("Auto-compact threshold must be smaller than the context limit.");
    expect(
      validateDraft(
        draft({ maxContextTokensInput: "1_000_000", autoCompactThresholdInput: "512_000" }),
      ),
    ).toBeNull();

    const saved = definitionFromDraft(
      draft({ maxContextTokensInput: "1,000,000", autoCompactThresholdInput: "512,000" }),
    );
    expect(saved.maxContextTokens).toBe(1_000_000);
    expect(saved.autoCompactThreshold).toBe(512_000);

    const reopened = draftFromDefinition(saved);
    expect(reopened.maxContextTokensInput).toBe("1000000");
    expect(reopened.autoCompactThresholdInput).toBe("512000");

    const cleared = definitionFromDraft({
      ...reopened,
      maxContextTokensInput: "",
      autoCompactThresholdInput: "  ",
    });
    expect(cleared).toEqual({
      slug: "my-model",
      name: "my-model",
      capabilities: null,
    });
  });

  it("provides valid presets for all 11 built-in provider drivers and removes invalid Pi max level", () => {
    const allElevenDrivers = [
      "codex",
      "claudeAgent",
      "cursor",
      "grok",
      "fx",
      "opencode",
      "antigravity",
      "kiro",
      "pi",
      "muse",
      "acpRegistry",
    ].map((driver) => ProviderDriverKind.make(driver));

    for (const driver of allElevenDrivers) {
      const presets = DESCRIPTOR_PRESETS_BY_KIND[driver] ?? [];
      expect(presets.length, driver).toBeGreaterThan(0);
      const descriptors = presets.map(descriptorFromPreset);
      expect(validateDraft(draft({ descriptors }), undefined, driver), driver).toBeNull();
    }

    const piThinking = DESCRIPTOR_PRESETS_BY_KIND[ProviderDriverKind.make("pi")]?.find(
      (preset) => preset.id === "thinking",
    );
    expect(piThinking?.choices?.map((choice) => choice.id)).toEqual([
      "off",
      "minimal",
      "low",
      "medium",
      "high",
      "xhigh",
    ]);

    const claudePresets = DESCRIPTOR_PRESETS_BY_KIND[ProviderDriverKind.make("claudeAgent")] ?? [];
    expect(
      claudePresets.some((preset) => preset.id === "ultracode" && preset.type === "boolean"),
    ).toBe(true);

    const acpPreset = descriptorFromPreset(
      DESCRIPTOR_PRESETS_BY_KIND[ProviderDriverKind.make("acpRegistry")]![0]!,
    );
    expect(
      definitionFromDraft(draft({ descriptors: [acpPreset] })).capabilities?.optionDescriptors?.[0],
    ).toMatchObject({
      id: "thought_level",
      role: "reasoning",
    });
  });

  it("migrates legacy ultracode effort choices into a boolean toggle and validates driver rules", () => {
    const claude = ProviderDriverKind.make("claudeAgent");
    const legacyCaps: ModelCapabilities = {
      optionDescriptors: [
        {
          id: "effort",
          label: "Reasoning",
          type: "select",
          currentValue: "ultracode",
          options: [
            { id: "high", label: "High" },
            { id: "xhigh", label: "Extra High" },
            { id: "ultracode", label: "Ultracode", isDefault: true },
          ],
        },
      ],
    };
    const migrated = descriptorsFromCapabilities(legacyCaps, claude);
    expect(migrated.map((descriptor) => ({ id: descriptor.id, type: descriptor.type }))).toEqual([
      { id: "effort", type: "select" },
      { id: "ultracode", type: "boolean" },
    ]);
    expect(
      migrated[0]!.choices.map((choice) => ({ id: choice.id, isDefault: choice.isDefault })),
    ).toEqual([
      { id: "high", isDefault: false },
      { id: "xhigh", isDefault: true },
    ]);
    expect(
      draftFromDefinition({
        slug: "custom-claude",
        name: "Custom",
        capabilities: legacyCaps,
      }).descriptors.some(
        (descriptor) => descriptor.id === "ultracode" && descriptor.type === "boolean",
      ),
    ).toBe(true);

    const selectChoice = (id: string, value: string) => ({
      key: `${id}:${value}`,
      type: "select" as const,
      id,
      label: id,
      choices: [{ key: "c1", id: value, label: value, isDefault: true }],
    });
    expect(
      validateDraft(
        draft({ descriptors: [selectChoice("effort", "ultrathink")] }),
        undefined,
        claude,
      ),
    ).toContain("prompt-injected");
    expect(
      validateDraft(
        draft({ descriptors: [selectChoice("effort", "ultracode")] }),
        undefined,
        claude,
      ),
    ).toContain("ultracode");
    expect(
      validateDraft(
        draft({ descriptors: [selectChoice("thinking", "max")] }),
        undefined,
        ProviderDriverKind.make("pi"),
      ),
    ).toContain("not supported");
    expect(
      validateDraft(
        draft({
          descriptors: [
            { key: "b", type: "boolean", id: "reasoningEffort", label: "Reasoning", choices: [] },
          ],
        }),
        undefined,
        ProviderDriverKind.make("codex"),
      ),
    ).toContain("choices option");
    expect(
      validateDraft(
        draft({ descriptors: [selectChoice("cyberAccessProgram", "--bad")] }),
        undefined,
        ProviderDriverKind.make("codex"),
      ),
    ).toContain("ASCII identifier");
    expect(
      validateDraft(
        draft({ descriptors: [selectChoice("variant", "--flag")] }),
        undefined,
        ProviderDriverKind.make("opencode"),
      ),
    ).toContain('cannot start with "-"');
  });
});
