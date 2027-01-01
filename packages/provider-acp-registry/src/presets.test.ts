import { describe, expect, it } from "vite-plus/test";

import {
  CURATED_ACP_PRESET_AGENT_IDS,
  CURATED_ACP_PRESETS,
  getCuratedAcpPreset,
  getNativeDriverCategories,
} from "./presets.ts";

const INSTANCE_ID_PATTERN = /^[a-zA-Z][a-zA-Z0-9_-]*$/;

describe("curated ACP presets", () => {
  it("defines all 12 mainstream coding agent presets with unique agent and base instance IDs", () => {
    const ids = CURATED_ACP_PRESETS.map((preset) => preset.agentId);
    expect(ids).toEqual([
      "deepseek-harness",
      "zcode",
      "kimi-code",
      "qwen-code",
      "minimax-code",
      "gemini",
      "github-copilot-cli",
      "codebuddy-code",
      "hermes",
      "goose",
      "cline",
      "factory-droid",
    ]);
    expect(new Set(ids).size).toBe(ids.length);
    expect(CURATED_ACP_PRESET_AGENT_IDS.size).toBe(ids.length);

    const baseIds = CURATED_ACP_PRESETS.map((preset) => preset.defaultInstanceBaseId);
    expect(new Set(baseIds).size).toBe(baseIds.length);
    for (const baseId of baseIds) {
      expect(baseId).toMatch(INSTANCE_ID_PATTERN);
    }
  });

  it("includes bundled vector icons for supplemental agents and official CDN icons for registry agents", () => {
    for (const supplementalId of ["deepseek-harness", "zcode", "hermes"]) {
      const preset = getCuratedAcpPreset(supplementalId);
      expect(preset).toBeDefined();
      expect(preset?.supplemental).toBe(true);
      expect(preset?.icon?.paths.length).toBeGreaterThan(0);
    }

    for (const officialId of [
      "kimi-code",
      "qwen-code",
      "minimax-code",
      "gemini",
      "github-copilot-cli",
      "codebuddy-code",
      "goose",
      "cline",
      "factory-droid",
    ]) {
      const preset = getCuratedAcpPreset(officialId);
      expect(preset?.iconUrl).toBe(
        `https://cdn.agentclientprotocol.com/registry/v1/latest/${officialId}.svg`,
      );
    }
  });

  it("provides dedicated environment fields and search aliases for key agents", () => {
    const deepseek = getCuratedAcpPreset("deepseek-harness");
    expect(deepseek?.categories).toEqual(["recommended", "domestic"]);
    expect(deepseek?.environmentFields.map((field) => field.name)).toContain("DEEPSEEK_API_KEY");
    expect(deepseek?.searchKeywords).toContain("dsh");

    const zcode = getCuratedAcpPreset("zcode");
    expect(zcode?.categories).toEqual(["recommended", "domestic"]);
    expect(zcode?.environmentFields.map((field) => field.name)).toEqual([
      "ZCODE_BIN",
      "BIGMODEL_API_KEY",
      "ZAI_API_KEY",
    ]);
    expect(zcode?.environmentFields[0]?.sensitive).toBe(false);
    expect(zcode?.searchKeywords).toEqual(expect.arrayContaining(["glm", "zhipu", "z code"]));

    expect(getCuratedAcpPreset("kimi-code")?.environmentFields.map((f) => f.name)).toContain(
      "KIMI_API_KEY",
    );
    expect(getCuratedAcpPreset("qwen-code")?.environmentFields.map((f) => f.name)).toContain(
      "DASHSCOPE_API_KEY",
    );
    expect(getCuratedAcpPreset("minimax-code")?.environmentFields.map((f) => f.name)).toContain(
      "MINIMAX_API_KEY",
    );
  });

  it("classifies native provider drivers into recommended and global categories", () => {
    expect(getNativeDriverCategories("codex")).toEqual(["recommended", "global"]);
    expect(getNativeDriverCategories("claudeAgent")).toEqual(["recommended", "global"]);
    expect(getNativeDriverCategories("grok")).toEqual(["recommended", "global"]);
    expect(getNativeDriverCategories("kiro")).toEqual(["global"]);
    expect(getNativeDriverCategories("fx")).toEqual(["global"]);
    expect(getCuratedAcpPreset("goose")?.requiresPrepare).toBe(true);
  });
});
