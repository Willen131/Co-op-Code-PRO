import { describe, expect, it } from "vite-plus/test";
import {
  ProviderDriverKind,
  ProviderInstanceId,
  type ProviderOptionDescriptor,
  type ProviderOptionSelection,
  type ServerProvider,
  type ServerProviderModel,
} from "@coop-code/contracts";
import { DEFAULT_UNIFIED_SETTINGS } from "@coop-code/contracts/settings";
import { createModelSelection } from "@coop-code/shared/model";

import { reconcileThoughtLevel } from "../../acpModelSelection";
import {
  resolveNextModelPickOptions,
  sanitizeModelOptionsForTarget,
  sanitizeProviderOptionSelectionsForDescriptors,
} from "./rememberedModelOptions";

const CODEX_DRIVER = ProviderDriverKind.make("codex");
const CLAUDE_DRIVER = ProviderDriverKind.make("claudeAgent");
const CURSOR_DRIVER = ProviderDriverKind.make("cursor");
const OPENCODE_DRIVER = ProviderDriverKind.make("opencode");
const ACP_DRIVER = ProviderDriverKind.make("acpRegistry");
const ANTIGRAVITY_DRIVER = ProviderDriverKind.make("antigravity");

const CODEX_INSTANCE = ProviderInstanceId.make("codex");
const CODEX_SECONDARY = ProviderInstanceId.make("codex_secondary");
const CLAUDE_INSTANCE = ProviderInstanceId.make("claudeAgent");
const CURSOR_INSTANCE = ProviderInstanceId.make("cursor");
const OPENCODE_INSTANCE = ProviderInstanceId.make("opencode");
const ACP_INSTANCE = ProviderInstanceId.make("acp-agent");
const ANTIGRAVITY_INSTANCE = ProviderInstanceId.make("antigravity");

function selectDescriptor(
  id: string,
  options: ReadonlyArray<{ id: string; label: string; isDefault?: boolean }>,
  promptInjectedValues?: ReadonlyArray<string>,
): Extract<ProviderOptionDescriptor, { type: "select" }> {
  const defaultId = options.find((option) => option.isDefault)?.id;
  return {
    id,
    label: id,
    type: "select",
    options: [...options],
    ...(defaultId ? { currentValue: defaultId } : {}),
    ...(promptInjectedValues && promptInjectedValues.length > 0
      ? { promptInjectedValues: [...promptInjectedValues] }
      : {}),
  };
}

function booleanDescriptor(
  id: string,
  currentValue?: boolean,
): Extract<ProviderOptionDescriptor, { type: "boolean" }> {
  return {
    id,
    label: id,
    type: "boolean",
    ...(typeof currentValue === "boolean" ? { currentValue } : {}),
  };
}

function selections(
  ...entries: Array<[string, string | boolean]>
): ReadonlyArray<ProviderOptionSelection> {
  return entries.map(([id, value]) => ({ id, value }));
}

function makeProvider(
  instanceId: ProviderInstanceId,
  driver: ProviderDriverKind,
  models: ReadonlyArray<ServerProviderModel>,
): ServerProvider {
  return {
    instanceId,
    driver,
    enabled: true,
    installed: true,
    version: "1.0.0",
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "2026-01-01T00:00:00.000Z",
    models: [...models],
    slashCommands: [],
    skills: [],
  };
}

describe("sanitizeProviderOptionSelectionsForDescriptors", () => {
  it("keeps valid select and boolean options and prunes invalid ids, values, prompt-injected values, and wrong types", () => {
    const descriptors: ReadonlyArray<ProviderOptionDescriptor> = [
      selectDescriptor(
        "effort",
        [
          { id: "low", label: "Low" },
          { id: "medium", label: "Medium", isDefault: true },
          { id: "high", label: "High" },
          { id: "ultrathink", label: "Ultrathink" },
        ],
        ["ultrathink"],
      ),
      booleanDescriptor("fastMode", true),
    ];

    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors,
        modelOptions: selections(["effort", "medium"], ["fastMode", false], ["unknown", "value"]),
      }),
    ).toEqual(selections(["effort", "medium"], ["fastMode", false]));

    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors,
        modelOptions: selections(["effort", "max"], ["fastMode", "not-bool"]),
      }),
    ).toBeUndefined();

    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors,
        modelOptions: selections(["effort", "ultrathink"], ["fastMode", true]),
      }),
    ).toEqual(selections(["fastMode", true]));
  });

  it("migrates legacy ultracode effort when supported and prunes it otherwise", () => {
    const supported: ReadonlyArray<ProviderOptionDescriptor> = [
      selectDescriptor("effort", [
        { id: "high", label: "High", isDefault: true },
        { id: "xhigh", label: "Extra High" },
      ]),
      booleanDescriptor("ultracode"),
    ];
    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors: supported,
        modelOptions: selections(["effort", "ultracode"]),
      }),
    ).toEqual(selections(["effort", "xhigh"], ["ultracode", true]));

    const unsupported: ReadonlyArray<ProviderOptionDescriptor> = [
      selectDescriptor("effort", [
        { id: "low", label: "Low" },
        { id: "high", label: "High", isDefault: true },
      ]),
    ];
    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors: unsupported,
        modelOptions: selections(["effort", "ultracode"]),
      }),
    ).toBeUndefined();
  });
});

describe("resolveNextModelPickOptions", () => {
  const effortLevels = [
    { id: "low", label: "Low" },
    { id: "medium", label: "Medium", isDefault: true },
    { id: "high", label: "High" },
  ];

  it("clamps the target model's remembered level even when its default is lower", () => {
    const carbon = "gemini-4-carbon";
    const provider = makeProvider(ANTIGRAVITY_INSTANCE, ANTIGRAVITY_DRIVER, [
      {
        slug: carbon,
        name: "Carbon",
        isCustom: false,
        capabilities: { optionDescriptors: [selectDescriptor("thought_level", effortLevels)] },
      },
    ]);
    const sticky = { [ANTIGRAVITY_INSTANCE]: { [carbon]: selections(["thought_level", "xhigh"]) } };
    const neon = createModelSelection(ANTIGRAVITY_INSTANCE, "gemini-4-neon", [
      { id: "thought_level", value: "low" },
    ]);
    expect(
      resolveNextModelPickOptions({
        instanceId: ANTIGRAVITY_INSTANCE,
        model: carbon,
        providerEntry: provider,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: sticky,
        threadSelection: neon,
        shownSelection: neon,
      }),
    ).toEqual(selections(["thought_level", "high"]));
  });

  it("keeps incomplete catalogs, never upgrades, and respects confirmed removal", () => {
    const low = selections(["thought_level", "low"], ["fastMode", true]);
    const higher = [selectDescriptor("thought_level", effortLevels.slice(1))];
    expect(reconcileThoughtLevel(low, undefined)).toBe(low);
    expect(reconcileThoughtLevel(low, [])).toBe(low);
    expect(reconcileThoughtLevel(low, [], true)).toEqual(selections(["fastMode", true]));
    expect(reconcileThoughtLevel(low, higher)).toEqual(selections(["fastMode", true]));
    const levels = [selectDescriptor("thought_level", effortLevels)];
    expect(reconcileThoughtLevel(low, levels)).toBe(low);
    expect(reconcileThoughtLevel(selections(["thought_level", "invalid"]), levels)).toBeUndefined();
  });
  it("retains the saved inline tier when re-picking a model before the first probe", () => {
    const model = "gemini-4-neon";
    const providerEntry = makeProvider(ANTIGRAVITY_INSTANCE, ANTIGRAVITY_DRIVER, [
      {
        slug: model,
        name: "Neon",
        isCustom: false,
        capabilities: null,
        capabilitiesProbed: false,
      },
    ]);
    const saved = createModelSelection(ANTIGRAVITY_INSTANCE, model + "-high");
    expect(
      resolveNextModelPickOptions({
        instanceId: ANTIGRAVITY_INSTANCE,
        model,
        providerEntry,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: {},
        threadSelection: saved,
        shownSelection: saved,
      }),
    ).toEqual(selections(["thought_level", "high"]));
  });
  const claudeProvider = makeProvider(CLAUDE_INSTANCE, CLAUDE_DRIVER, [
    {
      slug: "claude-opus-4-6",
      name: "Claude Opus 4.6",
      isCustom: false,
      capabilities: {
        optionDescriptors: [
          selectDescriptor("effort", [...effortLevels, { id: "max", label: "Max" }]),
          booleanDescriptor("fastMode"),
        ],
      },
    },
    {
      slug: "claude-sonnet-4-6",
      name: "Claude Sonnet 4.6",
      aliases: ["legacy-sonnet"],
      isCustom: false,
      capabilities: {
        optionDescriptors: [selectDescriptor("effort", effortLevels)],
      },
    },
    {
      slug: "claude-haiku-4-5",
      name: "Claude Haiku 4.5",
      isCustom: false,
      capabilities: { optionDescriptors: [booleanDescriptor("thinking")] },
    },
  ]);

  it("isolates remembered options per model on the same instance and prunes invalid values", () => {
    const sticky = {
      [CLAUDE_INSTANCE]: {
        "claude-opus-4-6": selections(["effort", "max"], ["fastMode", true]),
        "claude-sonnet-4-6": selections(["effort", "max"], ["fastMode", true]),
      },
    };
    const threadSelection = createModelSelection(CLAUDE_INSTANCE, "claude-opus-4-6", [
      { id: "effort", value: "max" },
    ]);

    // Switching to Haiku (no remembered options) must not inherit Opus options.
    expect(
      resolveNextModelPickOptions({
        instanceId: CLAUDE_INSTANCE,
        model: "claude-haiku-4-5",
        providerEntry: claudeProvider,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: sticky,
        threadSelection,
      }),
    ).toBeUndefined();

    // Switching to Sonnet prunes unsupported fastMode and invalid effort="max" back to default.
    expect(
      resolveNextModelPickOptions({
        instanceId: CLAUDE_INSTANCE,
        model: "claude-sonnet-4-6",
        providerEntry: claudeProvider,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: sticky,
        threadSelection,
      }),
    ).toBeUndefined();

    // Switching back to Opus restores its valid settings.
    expect(
      resolveNextModelPickOptions({
        instanceId: CLAUDE_INSTANCE,
        model: "claude-opus-4-6",
        providerEntry: claudeProvider,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: sticky,
        threadSelection: createModelSelection(CLAUDE_INSTANCE, "claude-haiku-4-5"),
      }),
    ).toEqual(selections(["effort", "max"], ["fastMode", true]));
  });

  it("handles re-selection via aliases and falls back to valid thread options when remembered options are pruned", () => {
    const threadSelection = createModelSelection(CLAUDE_INSTANCE, "legacy-sonnet", [
      { id: "effort", value: "high" },
      { id: "fastMode", value: true },
    ]);

    expect(
      resolveNextModelPickOptions({
        instanceId: CLAUDE_INSTANCE,
        model: "claude-sonnet-4-6",
        providerEntry: claudeProvider,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: {
          [CLAUDE_INSTANCE]: { "claude-sonnet-4-6": selections(["effort", "max"]) },
        },
        threadSelection,
        shownSelection: threadSelection,
      }),
    ).toEqual(selections(["effort", "high"]));

    // Historical alias in sticky memory is resolved and validated against the canonical model.
    expect(
      resolveNextModelPickOptions({
        instanceId: CLAUDE_INSTANCE,
        model: "claude-sonnet-4-6",
        providerEntry: claudeProvider,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: {
          [CLAUDE_INSTANCE]: { "legacy-sonnet": selections(["effort", "low"], ["stale", "x"]) },
        },
        threadSelection: createModelSelection(CLAUDE_INSTANCE, "claude-haiku-4-5"),
      }),
    ).toEqual(selections(["effort", "low"]));
  });

  it("handles missing catalogs, unprobed models, and unavailable runtime-catalog models", () => {
    const sticky = {
      [CODEX_INSTANCE]: { "gpt-5.4": selections(["reasoningEffort", "high"]) },
      [ANTIGRAVITY_INSTANCE]: { "gemini-3": selections(["thinking_level", "high"]) },
      [CURSOR_INSTANCE]: { "claude-opus-5-5": selections(["effort", "medium"], ["agent", "plan"]) },
      [OPENCODE_INSTANCE]: {
        "opencode/kimi-k3": selections(["variant", "max"], ["agent", "plan"]),
      },
      [ACP_INSTANCE]: {
        "unprobed-empty": selections(["effort", "high"]),
        default: selections(["effort", "high"]),
      },
    };

    // Missing provider entry returns undefined.
    expect(
      resolveNextModelPickOptions({
        instanceId: CODEX_INSTANCE,
        model: "gpt-5.4",
        providerEntry: undefined,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: sticky,
        threadSelection: createModelSelection(CODEX_INSTANCE, "gpt-5.4", [
          { id: "reasoningEffort", value: "high" },
        ]),
      }),
    ).toBeUndefined();

    // Non-runtime-catalog and Antigravity models absent from catalog drop unvalidated options.
    expect(
      resolveNextModelPickOptions({
        instanceId: CODEX_INSTANCE,
        model: "gpt-5.4",
        providerEntry: makeProvider(CODEX_INSTANCE, CODEX_DRIVER, []),
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: sticky,
        threadSelection: createModelSelection(CODEX_INSTANCE, "gpt-5.3-codex"),
      }),
    ).toBeUndefined();
    expect(
      resolveNextModelPickOptions({
        instanceId: ANTIGRAVITY_INSTANCE,
        model: "gemini-3",
        providerEntry: makeProvider(ANTIGRAVITY_INSTANCE, ANTIGRAVITY_DRIVER, []),
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: sticky,
        threadSelection: createModelSelection(ANTIGRAVITY_INSTANCE, "default"),
      }),
    ).toBeUndefined();

    // Unprobed catalog model and ACP default alias drop unvalidated options.
    const acpProvider = makeProvider(ACP_INSTANCE, ACP_DRIVER, [
      {
        slug: "unprobed-empty",
        name: "Unprobed Empty",
        isCustom: false,
        capabilitiesProbed: false,
        capabilities: null,
      },
    ]);
    expect(
      resolveNextModelPickOptions({
        instanceId: ACP_INSTANCE,
        model: "unprobed-empty",
        providerEntry: acpProvider,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: sticky,
        threadSelection: createModelSelection(ACP_INSTANCE, "default"),
      }),
    ).toBeUndefined();
    expect(
      resolveNextModelPickOptions({
        instanceId: ACP_INSTANCE,
        model: "default",
        providerEntry: acpProvider,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: sticky,
        threadSelection: createModelSelection(ACP_INSTANCE, "unprobed-empty"),
      }),
    ).toBeUndefined();

    // Unavailable runtime-catalog models preserve options while dropping plan agent unless included.
    expect(
      resolveNextModelPickOptions({
        instanceId: CURSOR_INSTANCE,
        model: "claude-opus-5-5",
        providerEntry: makeProvider(CURSOR_INSTANCE, CURSOR_DRIVER, [
          { slug: "auto-smart", name: "Auto", isCustom: false, capabilities: {} },
        ]),
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: sticky,
        threadSelection: createModelSelection(CURSOR_INSTANCE, "auto-smart"),
      }),
    ).toEqual(selections(["effort", "medium"]));
    expect(
      sanitizeModelOptionsForTarget({
        provider: OPENCODE_DRIVER,
        instanceId: OPENCODE_INSTANCE,
        model: "opencode/kimi-k3",
        models: [
          { slug: "opencode/big-pickle", name: "Big Pickle", isCustom: false, capabilities: {} },
        ],
        settings: DEFAULT_UNIFIED_SETTINGS,
        modelOptions: sticky[OPENCODE_INSTANCE]?.["opencode/kimi-k3"],
        includePlanAgent: true,
      }),
    ).toEqual(selections(["variant", "max"], ["agent", "plan"]));
  });

  it("isolates custom instances, prevents custom slug alias leaks, and validates settings custom model capabilities", () => {
    const settingsWithCustomModels = {
      ...DEFAULT_UNIFIED_SETTINGS,
      providerInstances: {
        ...DEFAULT_UNIFIED_SETTINGS.providerInstances,
        [CODEX_SECONDARY]: {
          driver: CODEX_DRIVER,
          enabled: true,
          config: {
            customModels: [
              {
                slug: "gpt-5.3",
                name: "Custom 5.3",
                capabilities: {
                  optionDescriptors: [
                    selectDescriptor("reasoningEffort", [
                      { id: "low", label: "Low" },
                      { id: "high", label: "High", isDefault: true },
                    ]),
                  ],
                },
              },
            ],
          },
        },
      },
    };
    const secondaryProvider = makeProvider(CODEX_SECONDARY, CODEX_DRIVER, [
      {
        slug: "gpt-5.3-codex",
        name: "GPT-5.3 Codex",
        isCustom: false,
        capabilities: {
          optionDescriptors: [
            selectDescriptor("reasoningEffort", [
              { id: "low", label: "Low" },
              { id: "medium", label: "Medium", isDefault: true },
              { id: "xhigh", label: "Extra High" },
            ]),
          ],
        },
      },
    ]);
    const sticky = {
      [CODEX_INSTANCE]: {
        "gpt-5.3-codex": selections(["reasoningEffort", "xhigh"]),
      },
      [CODEX_SECONDARY]: {
        "gpt-5.3": selections(["reasoningEffort", "low"], ["unknown", "drop"]),
      },
    };

    // Custom slug "gpt-5.3" must NOT leak onto built-in "gpt-5.3-codex", nor inherit primary codex's xhigh.
    expect(
      resolveNextModelPickOptions({
        instanceId: CODEX_SECONDARY,
        model: "gpt-5.3-codex",
        providerEntry: secondaryProvider,
        settings: settingsWithCustomModels,
        stickyOptionsByModelByProvider: sticky,
        threadSelection: createModelSelection(CODEX_SECONDARY, "gpt-5.3", [
          { id: "reasoningEffort", value: "low" },
        ]),
      }),
    ).toBeUndefined();

    // Picking custom "gpt-5.3" validates against its custom capabilities from settings even when absent from provider.models.
    expect(
      resolveNextModelPickOptions({
        instanceId: CODEX_SECONDARY,
        model: "gpt-5.3",
        providerEntry: secondaryProvider,
        settings: settingsWithCustomModels,
        stickyOptionsByModelByProvider: sticky,
        threadSelection: createModelSelection(CODEX_SECONDARY, "gpt-5.3-codex"),
      }),
    ).toEqual(selections(["reasoningEffort", "low"]));
  });

  it("blocks prompt-injected values and unsafe free-select values across descriptors and fallbacks", () => {
    const freeSelect = selectDescriptor("variant", [], ["prompt-only", "ultrathink"]);
    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors: [freeSelect],
        modelOptions: selections(["variant", "prompt-only"]),
      }),
    ).toBeUndefined();
    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors: [freeSelect],
        modelOptions: selections(["variant", "--flag"]),
      }),
    ).toBeUndefined();
    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors: [freeSelect],
        modelOptions: selections(["variant", "bad\nvalue"]),
      }),
    ).toBeUndefined();
    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors: [freeSelect],
        modelOptions: selections(["variant", "é".repeat(65)]),
      }),
    ).toBeUndefined();
    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors: [freeSelect],
        modelOptions: selections(["variant", "dynamic-mode"]),
      }),
    ).toEqual(selections(["variant", "dynamic-mode"]));

    expect(
      sanitizeModelOptionsForTarget({
        provider: CURSOR_DRIVER,
        instanceId: CURSOR_INSTANCE,
        model: "unlisted-model",
        models: [{ slug: "auto", name: "Auto", isCustom: false, capabilities: {} }],
        settings: DEFAULT_UNIFIED_SETTINGS,
        modelOptions: selections(["effort", "ultrathink"], ["fastMode", true]),
      }),
    ).toEqual(selections(["fastMode", true]));

    const legacyNullCapsProvider = makeProvider(CLAUDE_INSTANCE, CLAUDE_DRIVER, [
      {
        slug: "claude-legacy",
        name: "Claude Legacy",
        isCustom: false,
        capabilities: null,
      },
    ]);
    expect(
      resolveNextModelPickOptions({
        instanceId: CLAUDE_INSTANCE,
        model: "claude-legacy",
        providerEntry: legacyNullCapsProvider,
        settings: DEFAULT_UNIFIED_SETTINGS,
        stickyOptionsByModelByProvider: {},
        threadSelection: createModelSelection(CLAUDE_INSTANCE, "claude-legacy", [
          { id: "effort", value: "ultrathink" },
          { id: "fastMode", value: true },
        ]),
      }),
    ).toEqual(selections(["fastMode", true]));
  });

  it("migrates legacy ultracode effort when explicit ultracode exists or effort lacks xhigh", () => {
    const withoutXhigh: ReadonlyArray<ProviderOptionDescriptor> = [
      selectDescriptor("effort", [
        { id: "low", label: "Low" },
        { id: "high", label: "High", isDefault: true },
      ]),
      booleanDescriptor("ultracode"),
    ];
    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors: withoutXhigh,
        modelOptions: selections(["effort", " ultracode "]),
      }),
    ).toEqual(selections(["ultracode", true]));

    const withXhigh: ReadonlyArray<ProviderOptionDescriptor> = [
      selectDescriptor("effort", [
        { id: "high", label: "High", isDefault: true },
        { id: "xhigh", label: "Extra High" },
      ]),
      booleanDescriptor("ultracode"),
    ];
    expect(
      sanitizeProviderOptionSelectionsForDescriptors({
        descriptors: withXhigh,
        modelOptions: selections(["effort", "ultracode"], ["ultracode", false]),
      }),
    ).toEqual(selections(["effort", "xhigh"], ["ultracode", false]));
  });
});
