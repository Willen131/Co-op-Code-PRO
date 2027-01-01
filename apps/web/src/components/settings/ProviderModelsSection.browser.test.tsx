import {
  DEFAULT_UNIFIED_SETTINGS,
  EnvironmentId,
  ProviderDriverKind,
  ProviderInstanceId,
  type ServerProvider,
  type ServerProviderModel,
} from "@coop-code/contracts";
import { createModelCapabilities } from "@coop-code/shared/model";
import { AsyncResult } from "effect/reactivity";
import type { ComponentProps } from "react";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { act, render } from "../../../test/render";
import { deriveProviderInstanceEntries } from "../../providerInstances";
import { PresetEditorDialog } from "./PresetEditorDialog";
import { createEmptyPresetDraft } from "./PresetsSettingsPanel.logic";

const calibrationMock = vi.hoisted(() => ({
  canReset: true,
  resetRpc: vi.fn(),
}));

vi.mock(import("../../state/server"), async (original) => {
  const actual = await original();
  const { Atom: EffectAtom } = await import("effect/reactivity");
  return {
    ...actual,
    serverEnvironment: {
      ...actual.serverEnvironment,
      resetProviderContextCalibration: {
        ...actual.serverEnvironment.resetProviderContextCalibration,
        permissionAtom: () => EffectAtom.make(calibrationMock.canReset),
      },
    } as never,
  };
});

vi.mock(import("../../state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: (() => calibrationMock.resetRpc) as never,
}));

import { ProviderModelsSection } from "./ProviderModelsSection";

function section(props: Partial<ComponentProps<typeof ProviderModelsSection>>) {
  return (
    <ProviderModelsSection
      instanceId={ProviderInstanceId.make("claude")}
      driverKind={ProviderDriverKind.make("claude")}
      models={[]}
      customModels={[]}
      canManageCustomModels
      hiddenModels={[]}
      favoriteModels={[]}
      modelOrder={[]}
      onChange={async () => true}
      onHiddenModelsChange={() => {}}
      onFavoriteModelsChange={() => {}}
      onToggleFavorite={() => {}}
      onModelOrderChange={() => {}}
      {...props}
    />
  );
}

it("lists a favorite the provider no longer reports so it can be unstarred", async () => {
  const onToggleFavorite = vi.fn();
  await using screen = await render(
    section({ favoriteModels: ["retired-model"], onToggleFavorite }),
  );
  await screen.getByRole("button", { name: "Remove retired-model from favorites" }).click();
  expect(onToggleFavorite).toHaveBeenCalledWith("retired-model");
});

it("keeps custom model drafts until they save, so a failed save can be retried", async () => {
  const saves: Array<(saved: boolean) => void> = [];
  const onChange = () => new Promise<boolean>((resolve) => saves.push(resolve));
  const kept = { slug: "kept-model", name: "kept-model", capabilities: null };
  await using screen = await render(
    section({ onChange, models: [{ ...kept, isCustom: true }], customModels: [kept] }),
  );
  const addCustomModel = screen.getByRole("button", { name: "Add custom model" });
  const input = screen.getByRole("textbox");
  const add = screen.getByRole("button", { name: "Add", exact: true });

  await userEvent.click(addCustomModel);
  await userEvent.type(input, "my-model{Enter}");
  await expect.element(add).toBeDisabled();
  await userEvent.keyboard("{Enter}");
  expect(saves).toHaveLength(1);
  await act(() => saves[0]!(false));
  await expect.element(add).toBeEnabled();
  await expect.element(input).toHaveValue("my-model");

  await userEvent.click(add);
  await act(() => saves[1]!(true));
  await expect.element(input).not.toBeInTheDocument();

  // A save the user cancelled must not close the draft opened after it.
  await userEvent.click(addCustomModel);
  await userEvent.type(input, "other-model{Enter}");
  await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await userEvent.click(addCustomModel);
  await act(() => saves[2]!(true));
  await expect.element(add).toBeEnabled();

  await userEvent.click(screen.getByRole("button", { name: "Edit kept-model", exact: true }));
  const displayName = screen.getByRole("textbox", { name: "Display name", exact: true });
  await userEvent.fill(displayName, "Renamed");
  await userEvent.click(screen.getByRole("button", { name: "Save", exact: true }));
  await act(() => saves[3]!(false));
  await expect.element(displayName).toHaveValue("Renamed");
  await userEvent.click(screen.getByRole("button", { name: "Save", exact: true }));
  await act(() => saves[4]!(true));
  await expect.element(displayName).not.toBeInTheDocument();
});

it("keeps changes typed while an earlier save succeeds", async () => {
  const saves: Array<(saved: boolean) => void> = [];
  const onChange = () => new Promise<boolean>((resolve) => saves.push(resolve));
  const kept = { slug: "kept-model", name: "kept-model", capabilities: null };
  await using screen = await render(
    section({ onChange, models: [{ ...kept, isCustom: true }], customModels: [kept] }),
  );
  await screen.getByRole("button", { name: "Edit kept-model", exact: true }).click();
  const displayName = screen.getByRole("textbox", { name: "Display name", exact: true });
  const save = screen.getByRole("button", { name: "Save", exact: true });
  await userEvent.fill(displayName, "Submitted draft");
  await save.click();
  await userEvent.fill(displayName, "New draft");
  await act(() => saves[0]!(true));
  await expect.element(displayName).toHaveValue("New draft");
  await save.click();
  await act(() => saves[1]!(true));
  await expect.element(displayName).not.toBeInTheDocument();
});

const TRI_STATE_MODELS: ReadonlyArray<ServerProviderModel> = [
  {
    slug: "with-reasoning",
    name: "With Reasoning",
    isCustom: false,
    capabilitiesProbed: true,
    capabilities: createModelCapabilities({
      optionDescriptors: [
        {
          id: "thought_level",
          label: "Thinking",
          type: "select",
          role: "reasoning",
          currentValue: "medium",
          options: [
            { id: "low", label: "Low" },
            { id: "medium", label: "Medium", isDefault: true },
          ],
        },
      ],
    }),
  },
  {
    slug: "probed-no-reasoning",
    name: "Probed No Reasoning",
    isCustom: false,
    capabilitiesProbed: true,
    capabilities: createModelCapabilities({ optionDescriptors: [] }),
  },
  {
    slug: "native-no-reasoning",
    name: "Native No Reasoning",
    isCustom: false,
    capabilities: createModelCapabilities({ optionDescriptors: [] }),
  },
  {
    slug: "unprobed-acp",
    name: "Unprobed ACP",
    isCustom: false,
    capabilitiesProbed: false,
    capabilities: null,
  },
];

it("renders three-state reasoning labels in ProviderModelsSection", async () => {
  await using screen = await render(
    section({
      instanceId: ProviderInstanceId.make("acp-agent"),
      driverKind: ProviderDriverKind.make("acpRegistry"),
      models: TRI_STATE_MODELS,
    }),
  );

  const rowText = (slug: string) =>
    screen.container.querySelector(`[data-model-slug="${slug}"]`)?.textContent ?? "";

  expect(rowText("with-reasoning")).not.toContain("No reasoning");
  expect(rowText("with-reasoning")).not.toContain("Options load on switch");
  expect(rowText("probed-no-reasoning")).toContain("No reasoning");
  expect(rowText("probed-no-reasoning")).not.toContain("Options load on switch");
  expect(rowText("native-no-reasoning")).toContain("No reasoning");
  expect(rowText("native-no-reasoning")).not.toContain("Options load on switch");
  expect(rowText("unprobed-acp")).toContain("Options load on switch");
  expect(rowText("unprobed-acp")).not.toContain("No reasoning");
});

it("shows options-load-on-switch hint in PresetEditorDialog only for unprobed models", async () => {
  const instanceId = ProviderInstanceId.make("acp-agent");
  const provider: ServerProvider = {
    instanceId,
    driver: ProviderDriverKind.make("acpRegistry"),
    enabled: true,
    installed: true,
    version: "1.0.0",
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "2026-01-01T00:00:00.000Z",
    models: [...TRI_STATE_MODELS],
    slashCommands: [],
    skills: [],
  };
  const instanceEntries = deriveProviderInstanceEntries([provider]);
  const renderDialog = (model: string) => (
    <PresetEditorDialog
      key={model}
      environmentId={EnvironmentId.make("env-1")}
      initialDraft={createEmptyPresetDraft({ instanceId, model }, [])}
      existingPresets={[]}
      instanceEntries={instanceEntries}
      enabledInstanceIds={new Set([instanceId])}
      settings={DEFAULT_UNIFIED_SETTINGS}
      providers={[provider]}
      defaultCandidate={{ instanceId, model }}
      onSave={() => {}}
      onClose={() => {}}
    />
  );

  await using screen = await render(renderDialog("unprobed-acp"));
  await expect.element(page.getByText("Options load on switch")).toBeVisible();
  await expect.element(page.getByText("No reasoning")).not.toBeInTheDocument();

  await screen.rerender(renderDialog("probed-no-reasoning"));
  await expect.element(page.getByText("Options load on switch")).not.toBeInTheDocument();
  await expect.element(page.getByText("No reasoning")).not.toBeInTheDocument();
});

it("shows read-only observed calibration, resets via RPC, and disables reset without permission", async () => {
  const environmentId = EnvironmentId.make("env-settings-1");
  const instanceId = ProviderInstanceId.make("codex-main");
  const customEntry = {
    slug: "gpt-5.4-custom",
    name: "GPT-5.4 Custom",
    capabilities: null,
  };
  const observedModel: ServerProviderModel = {
    ...customEntry,
    isCustom: true,
    observedAutoCompactThreshold: 384_000,
    observedAutoCompactSampleCount: 3,
    observedAutoCompactUpdatedAt: "2026-06-01T10:30:00.000Z",
  };

  calibrationMock.canReset = true;
  calibrationMock.resetRpc.mockReset().mockResolvedValue(AsyncResult.success({ clearedCount: 1 }));

  await using screen = await render(
    section({
      environmentId,
      instanceId,
      driverKind: ProviderDriverKind.make("codex"),
      models: [observedModel],
      customModels: [customEntry],
    }),
  );

  await userEvent.click(screen.getByRole("button", { name: "Edit gpt-5.4-custom", exact: true }));
  await expect.element(screen.getByText(/Observed: 384,000 tokens/)).toBeVisible();
  await expect.element(screen.getByText(/3 samples/)).toBeVisible();

  const resetButton = screen.getByRole("button", { name: "Reset observed calibration" });
  await expect.element(resetButton).toBeEnabled();
  await userEvent.click(resetButton);

  expect(calibrationMock.resetRpc).toHaveBeenCalledWith({
    environmentId,
    input: {
      instanceId,
      modelId: "gpt-5.4-custom",
    },
  });
  await expect.element(screen.getByText(/Observed: 384,000 tokens/)).not.toBeInTheDocument();

  const refreshedSameThresholdModel: ServerProviderModel = {
    ...observedModel,
    observedAutoCompactSampleCount: 1,
    observedAutoCompactUpdatedAt: "2026-06-02T12:00:00.000Z",
  };
  await screen.rerender(
    section({
      environmentId,
      instanceId,
      driverKind: ProviderDriverKind.make("codex"),
      models: [refreshedSameThresholdModel],
      customModels: [customEntry],
    }),
  );
  await expect.element(screen.getByText(/Observed: 384,000 tokens/)).toBeVisible();
  await expect.element(screen.getByText(/1 sample/)).toBeVisible();

  await userEvent.click(screen.getByRole("button", { name: "Reset observed calibration" }));
  await expect.element(screen.getByText(/Observed: 384,000 tokens/)).not.toBeInTheDocument();

  await screen.rerender(
    section({
      environmentId,
      instanceId,
      driverKind: ProviderDriverKind.make("codex"),
      models: [{ ...customEntry, isCustom: true }],
      customModels: [customEntry],
    }),
  );
  await screen.rerender(
    section({
      environmentId,
      instanceId,
      driverKind: ProviderDriverKind.make("codex"),
      models: [refreshedSameThresholdModel],
      customModels: [customEntry],
    }),
  );
  await expect.element(screen.getByText(/Observed: 384,000 tokens/)).toBeVisible();

  calibrationMock.canReset = false;
  calibrationMock.resetRpc.mockReset();

  await using restrictedScreen = await render(
    section({
      environmentId,
      instanceId,
      driverKind: ProviderDriverKind.make("codex"),
      models: [observedModel],
      customModels: [customEntry],
    }),
  );

  await userEvent.click(
    restrictedScreen.getByRole("button", { name: "Edit gpt-5.4-custom", exact: true }),
  );
  await expect.element(restrictedScreen.getByText(/Observed: 384,000 tokens/)).toBeVisible();
  const disabledReset = restrictedScreen.getByRole("button", {
    name: "Reset observed calibration",
  });
  await expect.element(disabledReset).toBeDisabled();
  expect(calibrationMock.resetRpc).not.toHaveBeenCalled();
});

it("ignores IME composing Enter and Escape in the custom model input", async () => {
  const onChange = vi.fn(async () => true);
  await using screen = await render(section({ onChange }));
  await userEvent.click(screen.getByRole("button", { name: "Add custom model" }));
  const input = screen.getByRole("textbox");
  await input.fill("claude-custom");

  for (const composition of [
    { key: "Enter", isComposing: true, keyCode: 13 },
    { key: "Enter", isComposing: false, keyCode: 229 },
    { key: "Escape", isComposing: true, keyCode: 27 },
    { key: "Escape", isComposing: false, keyCode: 229 },
  ]) {
    const event = new KeyboardEvent("keydown", {
      bubbles: true,
      cancelable: true,
      ...composition,
    });
    await act(() => input.element().dispatchEvent(event));
    expect(event.defaultPrevented, JSON.stringify(composition)).toBe(false);
    expect(onChange).not.toHaveBeenCalled();
    await expect.element(input).toBeVisible();
  }

  await userEvent.keyboard("{Enter}");
  expect(onChange).toHaveBeenCalledOnce();
});
