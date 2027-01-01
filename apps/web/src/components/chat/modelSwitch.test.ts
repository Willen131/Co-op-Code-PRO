import {
  ProviderDriverKind,
  ProviderInstanceId,
  type ModelSelection,
  type ServerProvider,
} from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import { formatModelSwitch } from "./modelSwitch";

const CLAUDE = ProviderInstanceId.make("claudeAgent");

function selection(model: string, options?: Record<string, string>): ModelSelection {
  return {
    instanceId: CLAUDE,
    model,
    ...(options === undefined
      ? {}
      : { options: Object.entries(options).map(([id, value]) => ({ id, value })) }),
  };
}

const PROVIDERS = [
  {
    instanceId: CLAUDE,
    driver: ProviderDriverKind.make("claudeAgent"),
    models: [
      {
        slug: "claude-opus-4-6",
        name: "Claude Opus 4.6",
        capabilities: {
          optionDescriptors: [
            { id: "serviceTier", type: "select", options: [{ id: "fast", label: "Fast" }] },
            {
              id: "reasoningEffort",
              type: "select",
              role: "reasoning",
              options: [
                { id: "medium", label: "Medium", isDefault: true },
                { id: "high", label: "High" },
              ],
            },
          ],
        },
      },
      {
        slug: "claude-sonnet-4-6",
        name: "Claude Sonnet 4.6",
        capabilities: {
          optionDescriptors: [
            {
              id: "reasoningEffort",
              type: "select",
              role: "reasoning",
              options: [
                { id: "medium", label: "Medium", isDefault: true },
                { id: "high", label: "High" },
              ],
            },
          ],
        },
      },
    ],
  },
] as unknown as ReadonlyArray<ServerProvider>;

describe("formatModelSwitch shared pre-send and post-send copy", () => {
  it("formats model-only, effort-only, and combined transitions", () => {
    expect(
      formatModelSwitch(
        { from: selection("claude-opus-4-6"), to: selection("claude-sonnet-4-6") },
        PROVIDERS,
      ),
    ).toEqual({
      change: { modelChanged: true, effort: null },
      fromLabel: "Opus 4.6",
      toLabel: "Sonnet 4.6",
      transition: "Opus 4.6 → Sonnet 4.6",
    });

    expect(
      formatModelSwitch(
        {
          from: selection("claude-opus-4-6"),
          to: selection("claude-opus-4-6", { reasoningEffort: "high" }),
        },
        PROVIDERS,
      ),
    ).toEqual({
      change: { modelChanged: false, effort: { from: "Medium", to: "High" } },
      fromLabel: "Medium",
      toLabel: "High",
      transition: "Medium → High",
    });

    expect(
      formatModelSwitch(
        {
          from: selection("claude-opus-4-6"),
          to: selection("claude-sonnet-4-6", { reasoningEffort: "high" }),
        },
        PROVIDERS,
      ),
    ).toEqual({
      change: { modelChanged: true, effort: { from: "Medium", to: "High" } },
      fromLabel: "Opus 4.6 Medium",
      toLabel: "Sonnet 4.6 High",
      transition: "Opus 4.6 Medium → Sonnet 4.6 High",
    });
  });

  it("returns null when neither model nor visible reasoning effort changed", () => {
    expect(
      formatModelSwitch(
        {
          from: selection("claude-opus-4-6"),
          to: selection("claude-opus-4-6", { reasoningEffort: "medium", serviceTier: "fast" }),
        },
        PROVIDERS,
      ),
    ).toBeNull();
  });

  it("falls back to slugs and stated efforts without a catalog", () => {
    expect(
      formatModelSwitch(
        {
          from: selection("custom-a", { reasoningEffort: "low" }),
          to: selection("custom-b", { reasoningEffort: "high" }),
        },
        [],
      ),
    ).toEqual({
      change: { modelChanged: true, effort: { from: "low", to: "high" } },
      fromLabel: "custom-a low",
      toLabel: "custom-b high",
      transition: "custom-a low → custom-b high",
    });
  });
});
