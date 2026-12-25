import { ProviderInstanceId, type AgentPreset, type ModelSelection } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  appendModelSelectionUnique,
  createEmptyPresetDraft,
  isModelSelectionInstanceDisabled,
  moveChainItem,
  parseQuotaCooldownMinutes,
  presetToDraft,
  removeChainItem,
  slugifyPresetId,
  togglePresetPreloadToolGroup,
  validatePresetDraft,
} from "./PresetsSettingsPanel.logic";

const modelA: ModelSelection = {
  instanceId: ProviderInstanceId.make("codex"),
  model: "gpt-5",
};
const modelB: ModelSelection = {
  instanceId: ProviderInstanceId.make("claude"),
  model: "claude-sonnet-4-5",
};

describe("PresetsSettingsPanel.logic", () => {
  it("generates unique safe slugs from preset names", () => {
    const existing = new Set(["reviewer", "reviewer-2"]);
    expect(slugifyPresetId("Reviewer!", existing)).toBe("reviewer-3");
    expect(slugifyPresetId("代码 审计", existing)).toBe("代码-审计");
    expect(slugifyPresetId("   ", existing)).toBe("preset");
  });

  it("detects disabled provider instances on saved selections", () => {
    const enabled = new Set(["codex"]);
    expect(isModelSelectionInstanceDisabled(modelA, enabled)).toBe(false);
    expect(isModelSelectionInstanceDisabled(modelB, enabled)).toBe(true);
    expect(isModelSelectionInstanceDisabled(null, enabled)).toBe(false);
  });

  it("allows empty instructions and null maxContextTokens", () => {
    const draft = {
      ...createEmptyPresetDraft(modelA, []),
      id: "quick-ro",
      name: "Quick Read-Only",
      readOnly: true,
      limitContextTokens: false,
      instructions: "",
    };
    const result = validatePresetDraft(draft, []);
    expect(result).toEqual({
      ok: true,
      preset: {
        id: "quick-ro",
        name: "Quick Read-Only",
        modelSelection: modelA,
        readOnly: true,
        maxContextTokens: null,
        maxTurnsFallback: 15,
        instructions: "",
      },
    });
  });

  it("enforces >= 32000 context token cap and unique IDs", () => {
    const saved: AgentPreset = {
      id: "existing",
      name: "Existing",
      modelSelection: modelA,
      readOnly: false,
      maxContextTokens: 32_000,
      maxTurnsFallback: 15,
      instructions: "act",
    };
    const belowMin = {
      ...presetToDraft(saved),
      editingOriginalId: null,
      id: "new-id",
      limitContextTokens: true,
      maxContextTokensInput: "16000",
    };
    expect(validatePresetDraft(belowMin, [saved])).toEqual({
      ok: false,
      reason: "invalid_max_tokens",
    });

    const dupId = {
      ...presetToDraft(saved),
      editingOriginalId: null,
      id: "existing",
    };
    expect(validatePresetDraft(dupId, [saved])).toEqual({
      ok: false,
      reason: "duplicate_id",
    });
    expect(validatePresetDraft(presetToDraft(saved), [saved]).ok).toBe(true);
  });

  it("manages fallback chains and cooldown validation", () => {
    const chain = appendModelSelectionUnique([modelA], modelB);
    expect(appendModelSelectionUnique(chain, modelA)).toHaveLength(2);
    expect(moveChainItem(chain, 1, -1)).toEqual([modelB, modelA]);
    expect(removeChainItem(chain, 0)).toEqual([modelB]);
    expect(parseQuotaCooldownMinutes("15")).toBe(15);
    expect(parseQuotaCooldownMinutes("0")).toBeNull();
    expect(parseQuotaCooldownMinutes("1500")).toBeNull();
  });

  it("toggles, restores, persists, and strips preloadToolGroups for read-only presets", () => {
    const addedDevices = togglePresetPreloadToolGroup([], "devices");
    expect(addedDevices).toEqual(["devices"]);
    const addedBrowser = togglePresetPreloadToolGroup(addedDevices, "browser");
    expect(addedBrowser).toEqual(["browser", "devices"]);
    expect(togglePresetPreloadToolGroup(addedBrowser, "devices")).toEqual(["browser"]);

    const saved: AgentPreset = {
      id: "web-qa",
      name: "Web QA",
      modelSelection: modelA,
      readOnly: false,
      maxContextTokens: null,
      maxTurnsFallback: 15,
      instructions: "",
      preloadToolGroups: ["browser", "preview"],
    };
    const restoredDraft = presetToDraft(saved);
    expect(restoredDraft.preloadToolGroups).toEqual(["browser", "preview"]);

    const writableResult = validatePresetDraft(
      {
        ...restoredDraft,
        preloadToolGroups: ["devices", "browser", "devices"],
      },
      [saved],
    );
    expect(writableResult).toEqual({
      ok: true,
      preset: {
        ...saved,
        preloadToolGroups: ["browser", "devices"],
      },
    });

    const readOnlyResult = validatePresetDraft(
      {
        ...restoredDraft,
        readOnly: true,
        preloadToolGroups: ["browser", "preview", "devices"],
      },
      [saved],
    );
    expect(readOnlyResult.ok).toBe(true);
    if (readOnlyResult.ok) {
      expect(readOnlyResult.preset.readOnly).toBe(true);
      expect(readOnlyResult.preset.preloadToolGroups).toBeUndefined();
    }
  });

  it("initializes, restores, validates, and omits maxToolCalls independently of context cap", () => {
    const emptyDraft = createEmptyPresetDraft(modelA, []);
    expect(emptyDraft.maxToolCallsInput).toBe("");

    const savedWithoutCap: AgentPreset = {
      id: "default-tools",
      name: "Default Tools",
      modelSelection: modelA,
      readOnly: false,
      maxContextTokens: null,
      maxTurnsFallback: 15,
      instructions: "",
    };
    expect(presetToDraft(savedWithoutCap).maxToolCallsInput).toBe("");

    const savedWithCap: AgentPreset = {
      ...savedWithoutCap,
      id: "capped-tools",
      name: "Capped Tools",
      maxToolCalls: 250,
    };
    const restoredDraft = presetToDraft(savedWithCap);
    expect(restoredDraft.maxToolCallsInput).toBe("250");
    expect(restoredDraft.limitContextTokens).toBe(false);

    for (const validInput of ["1", "100", " 250 ", String(Number.MAX_SAFE_INTEGER)]) {
      const validResult = validatePresetDraft(
        {
          ...restoredDraft,
          limitContextTokens: false,
          maxToolCallsInput: validInput,
        },
        [savedWithCap],
      );
      expect(validResult.ok).toBe(true);
      if (validResult.ok) {
        expect(validResult.preset.maxContextTokens).toBeNull();
        expect(validResult.preset.maxToolCalls).toBe(Number(validInput.trim()));
      }
    }

    for (const blankInput of ["", "   "]) {
      const resetResult = validatePresetDraft(
        {
          ...restoredDraft,
          maxToolCallsInput: blankInput,
        },
        [savedWithCap],
      );
      expect(resetResult.ok).toBe(true);
      if (resetResult.ok) {
        expect(resetResult.preset.maxToolCalls).toBeUndefined();
        expect("maxToolCalls" in resetResult.preset).toBe(false);
      }
    }

    const invalidInputs = [
      "0",
      "-1",
      "-100",
      "1.5",
      "10.0",
      "1e2",
      "1E2",
      "1e+2",
      "+10",
      "0x10",
      "1_000",
      "abc",
      "10abc",
      "NaN",
      "Infinity",
      "9007199254740992",
      "99999999999999999999",
    ];
    for (const invalidInput of invalidInputs) {
      expect(
        validatePresetDraft(
          {
            ...restoredDraft,
            limitContextTokens: false,
            maxToolCallsInput: invalidInput,
          },
          [savedWithCap],
        ),
      ).toEqual({
        ok: false,
        reason: "invalid_max_tool_calls",
      });
    }
  });
});
