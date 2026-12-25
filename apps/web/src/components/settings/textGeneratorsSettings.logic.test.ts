import {
  DEFAULT_SERVER_SETTINGS,
  ProviderDriverKind,
  ProviderInstanceId,
  type ServerProvider,
  type ServerSettings,
} from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";
import {
  filterReviewGuideProviders,
  findQuickDefaultTextGeneratorCandidate,
  pickAutoDefaultModel,
  resolveTextGenerationAssignments,
} from "./textGeneratorsSettings.logic";

function makeProvider(
  instanceId: string,
  driver: string,
  overrides: Partial<ServerProvider> = {},
): ServerProvider {
  return {
    instanceId: ProviderInstanceId.make(instanceId),
    driver: ProviderDriverKind.make(driver),
    displayName: instanceId === "claudeAgent" ? "Claude" : instanceId,
    supportsTextGeneration: true,
    enabled: true,
    installed: true,
    version: null,
    status: "ready",
    auth: { status: "authenticated" },
    availability: "available",
    checkedAt: "2026-07-27T00:00:00.000Z",
    models: [],
    slashCommands: [],
    skills: [],
    ...overrides,
  };
}

const DEEPSEEK_ID = ProviderInstanceId.make("deepseek");

function settingsWithDeepSeek(overrides: Partial<ServerSettings> = {}): ServerSettings {
  return {
    ...DEFAULT_SERVER_SETTINGS,
    providerInstances: {
      [ProviderInstanceId.make("codex")]: {
        driver: ProviderDriverKind.make("codex"),
        enabled: false,
        config: {},
      },
    },
    textGenerators: {
      [DEEPSEEK_ID]: {
        kind: "openaiCompatible",
        label: "DeepSeek",
        baseUrl: "https://api.deepseek.com",
        defaultModel: "deepseek-chat",
        apiKey: "secret",
        enabled: true,
      },
    },
    ...overrides,
  };
}

describe("textGeneratorsSettings.logic", () => {
  it("auto-selects the first fetched model only when defaultModel is empty", () => {
    expect(pickAutoDefaultModel("", [{ id: "deepseek-chat" }, { id: "deepseek-reasoner" }])).toBe(
      "deepseek-chat",
    );
    expect(pickAutoDefaultModel("   ", [{ id: "deepseek-chat" }])).toBe("deepseek-chat");
    expect(pickAutoDefaultModel("custom-model", [{ id: "deepseek-chat" }])).toBe("custom-model");
    expect(pickAutoDefaultModel("", [])).toBe("");
  });

  it("filters review guide providers to coding agents and excludes text generators", () => {
    const settings = settingsWithDeepSeek();
    const providers = [
      makeProvider("codex", "codex"),
      makeProvider("claudeAgent", "claudeAgent"),
      makeProvider("cursor", "cursor"),
      makeProvider("deepseek", "openaiCompatible"),
    ];
    expect(filterReviewGuideProviders(settings, providers).map((p) => p.instanceId)).toEqual([
      "codex",
      "claudeAgent",
    ]);
  });

  it("offers quick default action only when enabled generator has defaultModel and default is unconfigured or disabled", () => {
    const providers = [
      makeProvider("codex", "codex", { enabled: false }),
      makeProvider("claudeAgent", "claudeAgent"),
    ];
    expect(findQuickDefaultTextGeneratorCandidate(settingsWithDeepSeek(), providers)).toMatchObject(
      { id: DEEPSEEK_ID, model: "deepseek-chat" },
    );

    // Once default already points to an active text generator, hide the quick action.
    expect(
      findQuickDefaultTextGeneratorCandidate(
        settingsWithDeepSeek({
          textGenerationModelSelection: { instanceId: DEEPSEEK_ID, model: "deepseek-chat" },
        }),
        providers,
      ),
    ).toBeNull();

    // Without defaultModel, there is nothing to one-click bind.
    expect(
      findQuickDefaultTextGeneratorCandidate(
        settingsWithDeepSeek({
          textGenerators: {
            [DEEPSEEK_ID]: {
              kind: "openaiCompatible",
              label: "DeepSeek",
              baseUrl: "https://api.deepseek.com",
              apiKey: "secret",
              enabled: true,
            },
          },
        }),
        providers,
      ),
    ).toBeNull();
  });

  it("resolves all four assignments with fallback indicators and isolates review guides to coding agents", () => {
    const settings = settingsWithDeepSeek();
    const providers = [
      makeProvider("codex", "codex", { enabled: false }),
      makeProvider("claudeAgent", "claudeAgent", {
        models: [
          {
            slug: "claude-haiku-5-5",
            name: "Claude Haiku 5.5",
            isCustom: false,
            capabilities: null,
          },
        ],
      }),
    ];
    const assignments = resolveTextGenerationAssignments({
      settings,
      providers,
      textGeneratorName: (config) => config.label ?? config.baseUrl,
    });
    expect(assignments.default).toMatchObject({
      isFallback: true,
      effectiveTarget: { providerLabel: "DeepSeek", modelLabel: "deepseek-chat" },
    });
    expect(assignments.sourceControl).toMatchObject({
      followsDefault: true,
      isFallback: true,
      effectiveTarget: { providerLabel: "DeepSeek", modelLabel: "deepseek-chat" },
    });
    expect(assignments.speechPostProcessing).toMatchObject({
      followsDefault: true,
      isFallback: true,
      effectiveTarget: { providerLabel: "DeepSeek", modelLabel: "deepseek-chat" },
    });
    expect(assignments.reviewGuide).toMatchObject({
      followsDefault: true,
      isFallback: true,
      effectiveTarget: { providerLabel: "Claude", modelLabel: "Claude Haiku 5.5" },
    });
  });
});
