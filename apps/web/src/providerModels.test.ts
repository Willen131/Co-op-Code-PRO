import {
  ProviderDriverKind,
  type ModelCapabilities,
  type ServerProviderModel,
} from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  getProviderModelCapabilities,
  isModelCapabilitiesUnprobed,
  isModelRecordCapabilitiesUnprobed,
} from "./providerModels";

const PROVIDER = ProviderDriverKind.make("claudeAgent");

function capabilities(id: string): ModelCapabilities {
  return {
    optionDescriptors: [{ id, label: id, type: "boolean" }],
  };
}

function model(input: {
  slug: string;
  capabilities: ModelCapabilities | null;
  capabilitiesProbed?: boolean;
  aliases?: ReadonlyArray<string>;
  isCustom?: boolean;
}): ServerProviderModel {
  return {
    slug: input.slug,
    name: input.slug,
    ...(input.aliases ? { aliases: [...input.aliases] } : {}),
    isCustom: input.isCustom ?? false,
    capabilities: input.capabilities,
    ...(input.capabilitiesProbed !== undefined
      ? { capabilitiesProbed: input.capabilitiesProbed }
      : {}),
  };
}

describe("getProviderModelCapabilities", () => {
  it("resolves model-declared aliases", () => {
    const aliasCapabilities = capabilities("aliased-option");
    const models = [
      model({
        slug: "synthetic-model",
        aliases: ["Legacy-Synthetic-Model"],
        capabilities: aliasCapabilities,
      }),
    ];

    expect(getProviderModelCapabilities(models, "legacy-synthetic-model", PROVIDER)).toEqual(
      aliasCapabilities,
    );
  });

  it("prefers an exact custom slug over a built-in model alias", () => {
    const customCapabilities = capabilities("custom-option");
    const models = [
      model({
        slug: "synthetic-model",
        aliases: ["custom-model"],
        capabilities: capabilities("built-in-option"),
      }),
      model({ slug: "custom-model", capabilities: customCapabilities, isCustom: true }),
    ];

    expect(getProviderModelCapabilities(models, " custom-model ", PROVIDER)).toEqual(
      customCapabilities,
    );
  });
});

describe("isModelCapabilitiesUnprobed", () => {
  const ACP_PROVIDER = ProviderDriverKind.make("acpRegistry");

  it("distinguishes unprobed models from probed empty models and models with options", () => {
    const withReasoning = model({
      slug: "with-reasoning",
      capabilities: capabilities("effort"),
      capabilitiesProbed: false,
    });
    const probedEmpty = model({
      slug: "probed-empty",
      capabilities: { optionDescriptors: [] },
      capabilitiesProbed: true,
    });
    const nativeEmpty = model({
      slug: "native-empty",
      capabilities: { optionDescriptors: [] },
    });
    const unprobedEmpty = model({
      slug: "unprobed-empty",
      capabilities: { optionDescriptors: [] },
      capabilitiesProbed: false,
    });
    const unprobedNull = model({
      slug: "unprobed-null",
      aliases: ["unprobed-alias"],
      capabilities: null,
      capabilitiesProbed: false,
    });
    const models = [withReasoning, probedEmpty, nativeEmpty, unprobedEmpty, unprobedNull];

    expect(isModelRecordCapabilitiesUnprobed(withReasoning)).toBe(false);
    expect(isModelRecordCapabilitiesUnprobed(probedEmpty)).toBe(false);
    expect(isModelRecordCapabilitiesUnprobed(nativeEmpty)).toBe(false);
    expect(isModelRecordCapabilitiesUnprobed(unprobedEmpty)).toBe(true);
    expect(isModelRecordCapabilitiesUnprobed(unprobedNull)).toBe(true);

    expect(isModelCapabilitiesUnprobed(models, "with-reasoning", ACP_PROVIDER)).toBe(false);
    expect(isModelCapabilitiesUnprobed(models, "probed-empty", ACP_PROVIDER)).toBe(false);
    expect(isModelCapabilitiesUnprobed(models, "native-empty", ACP_PROVIDER)).toBe(false);
    expect(isModelCapabilitiesUnprobed(models, "unprobed-empty", ACP_PROVIDER)).toBe(true);
    expect(isModelCapabilitiesUnprobed(models, "unprobed-alias", ACP_PROVIDER)).toBe(true);
    expect(isModelCapabilitiesUnprobed(models, "unknown-model", ACP_PROVIDER)).toBe(false);
  });
});
