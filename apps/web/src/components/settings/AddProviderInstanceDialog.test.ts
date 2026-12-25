import { describe, expect, it } from "vite-plus/test";

import {
  buildProviderCatalogOptions,
  deriveCuratedPresetInstanceId,
  filterProviderCatalogOptions,
  getProviderIdentityDraft,
  resolveAcpRegistryWizardNavigation,
  resolveWizardNavigation,
  updateProviderIdentityDraft,
} from "./AddProviderInstanceDialog.logic";

describe("resolveWizardNavigation", () => {
  const invalidId = { instanceIdError: "Instance ID is required." };

  // regression: #2813 the wizard advanced past an invalid instance id
  it("blocks Next from Identity to Config while the instance id is invalid", () => {
    expect(resolveWizardNavigation(1, 2, 3, invalidId)).toEqual({
      kind: "blocked",
      step: 1,
      error: "Instance ID is required.",
    });
  });

  it("stops a direct Driver-to-Config skip at Identity and surfaces its error", () => {
    expect(resolveWizardNavigation(0, 2, 3, invalidId)).toEqual({
      kind: "blocked",
      step: 1,
      error: "Instance ID is required.",
    });
  });
});

describe("ACP Registry wizard", () => {
  it("requires a prepared result or valid manual configuration before Identity", () => {
    expect(
      resolveAcpRegistryWizardNavigation(0, 1, {
        instanceIdError: null,
        selectionError: "Select an ACP or configure one manually.",
      }),
    ).toEqual({
      kind: "blocked",
      step: 0,
      error: "Select an ACP or configure one manually.",
    });

    expect(
      resolveAcpRegistryWizardNavigation(0, 1, {
        instanceIdError: null,
        selectionError: null,
      }),
    ).toEqual({ kind: "navigate", step: 1 });
  });

  it("keeps registry-prefilled identity separate from other drivers", () => {
    const registryDrafts = updateProviderIdentityDraft({}, "acpRegistry", {
      label: "Gemini CLI",
      instanceIdOverride: "acpRegistry_gemini_cli",
    });

    expect(getProviderIdentityDraft(registryDrafts, "codex")).toEqual({
      label: "",
      accentColor: "",
      instanceIdOverride: null,
    });

    const drafts = updateProviderIdentityDraft(registryDrafts, "codex", {
      label: "Work",
      instanceIdOverride: "codex_work",
    });
    expect(getProviderIdentityDraft(drafts, "acpRegistry")).toMatchObject({
      label: "Gemini CLI",
      instanceIdOverride: "acpRegistry_gemini_cli",
    });
  });
});

describe("curated provider catalog and filtering", () => {
  it("merges native drivers and curated ACP presets and filters by category and search aliases", () => {
    const options = buildProviderCatalogOptions(null);
    const ids = options.map((option) => option.key);
    expect(ids).toContain("driver:codex");
    expect(ids).toContain("preset:deepseek-harness");
    expect(ids).toContain("preset:zcode");
    expect(ids).toContain("driver:fx");

    const domestic = filterProviderCatalogOptions(options, "domestic", "");
    expect(domestic.map((option) => option.key)).toEqual([
      "preset:deepseek-harness",
      "preset:zcode",
      "preset:kimi-code",
      "preset:qwen-code",
      "preset:minimax-code",
      "preset:codebuddy-code",
    ]);

    expect(filterProviderCatalogOptions(options, "recommended", "dsh").map((o) => o.key)).toEqual([
      "preset:deepseek-harness",
    ]);
    expect(filterProviderCatalogOptions(options, "recommended", "智谱").map((o) => o.key)).toEqual([
      "preset:zcode",
    ]);
    // Search spans all options even while viewing the Recommended tab.
    expect(filterProviderCatalogOptions(options, "recommended", "fx").map((o) => o.key)).toContain(
      "driver:fx",
    );
  });

  it("derives clean instance IDs for curated ACP presets", () => {
    const zcodePreset = buildProviderCatalogOptions(null).find(
      (option) => option.key === "preset:zcode",
    );
    expect(zcodePreset?.kind).toBe("acpPreset");
    if (zcodePreset?.kind !== "acpPreset") return;

    expect(deriveCuratedPresetInstanceId(zcodePreset.preset, "ZCode", new Set())).toBe("zcode");
    expect(deriveCuratedPresetInstanceId(zcodePreset.preset, "ZCode", new Set(["zcode"]))).toBe(
      "zcode_2",
    );
    expect(deriveCuratedPresetInstanceId(zcodePreset.preset, "Work", new Set(["zcode"]))).toBe(
      "zcode_work",
    );
  });
});
