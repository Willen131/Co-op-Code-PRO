import {
  DEFAULT_AGENT_PRESET_MAX_TOOL_CALLS,
  DEFAULT_SERVER_SETTINGS,
  DEFAULT_UNIFIED_SETTINGS,
  EnvironmentId,
  ProviderInstanceId,
  type AgentPreset,
  type McpToolLoadingMode,
  type ModelSelection,
  type UnifiedSettings,
} from "@coop-code/contracts";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "../../index.css";
import { render } from "../../../test/render";
import type { ScopedSettingsPatch } from "./scopedSettings";

const state = vi.hoisted(() => ({
  mode: "smart" as McpToolLoadingMode,
  updateSettings: vi.fn<(patch: ScopedSettingsPatch) => void>(),
}));

vi.mock(import("./useScopedSettings"), async (original) => ({
  ...(await original()),
  useScopedSettings: ((selector?: (settings: UnifiedSettings) => unknown) => {
    const merged: UnifiedSettings = {
      ...DEFAULT_UNIFIED_SETTINGS,
      mcpToolLoadingMode: state.mode,
    };
    return selector ? selector(merged) : merged;
  }) as never,
  useScopedSettingsMixed: () => false,
  useUpdateScopedSettings: () => state.updateSettings,
}));
vi.mock(import("./settingsLayout"), async (original) => ({
  ...(await original()),
  SettingsRow: ({ title, description, control, resetAction }) => (
    <div>
      <h3>{title}</h3>
      {description ? <div>{description}</div> : null}
      {control}
      {resetAction}
    </div>
  ),
}));

import { McpToolLoadingModeSetting } from "./McpToolLoadingModeSetting";
import { PresetEditorDialog } from "./PresetEditorDialog";
import { createEmptyPresetDraft, presetToDraft } from "./PresetsSettingsPanel.logic";

function setup() {
  state.mode = DEFAULT_SERVER_SETTINGS.mcpToolLoadingMode;
  state.updateSettings.mockReset().mockImplementation((patch) => {
    if (patch.mcpToolLoadingMode) {
      state.mode = patch.mcpToolLoadingMode;
    }
  });
}

describe("McpToolLoadingModeSetting", () => {
  it("shows smart mode by default, switches to eager, and resets back to smart", async () => {
    setup();
    await using screen = await render(<McpToolLoadingModeSetting />);

    const select = screen.getByRole("combobox", { name: "Built-in tool loading strategy" });
    const reset = screen.getByRole("button", {
      name: "Reset built-in tool loading strategy to default",
    });

    await expect
      .element(select)
      .toHaveTextContent("Smart on-demand loading (recommended, saves 80%+ context)");
    await expect.element(reset).not.toBeInTheDocument();

    await select.click();
    await page.getByRole("option", { name: "Always load all tools" }).click();

    expect(state.updateSettings).toHaveBeenCalledExactlyOnceWith({
      mcpToolLoadingMode: "eager",
    });
    await screen.rerender(<McpToolLoadingModeSetting />);

    await expect.element(select).toHaveTextContent("Always load all tools");
    await expect.element(reset).toBeVisible();

    await reset.click();

    expect(state.updateSettings).toHaveBeenLastCalledWith({
      mcpToolLoadingMode: "smart",
    });
    await screen.rerender(<McpToolLoadingModeSetting />);

    await expect
      .element(select)
      .toHaveTextContent("Smart on-demand loading (recommended, saves 80%+ context)");
    await expect.element(reset).not.toBeInTheDocument();
  });

  it("has 0px horizontal overflow at 1280px and 390px viewports for settings and preset editor", async () => {
    setup();
    const draft = createEmptyPresetDraft(null, []);
    for (const [width, height] of [
      [1280, 800],
      [390, 844],
    ] as const) {
      await page.viewport(width, height);
      {
        await using settingsScreen = await render(
          <div className="w-full max-w-full overflow-x-hidden p-4">
            <McpToolLoadingModeSetting />
          </div>,
        );
        await expect
          .element(settingsScreen.getByRole("combobox", { name: "Built-in tool loading strategy" }))
          .toBeVisible();
        expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
          document.documentElement.clientWidth,
        );
      }

      {
        await using _presetScreen = await render(
          <PresetEditorDialog
            environmentId={EnvironmentId.make("env-viewport-test")}
            initialDraft={draft}
            existingPresets={[]}
            instanceEntries={[]}
            enabledInstanceIds={new Set()}
            settings={DEFAULT_UNIFIED_SETTINGS}
            providers={[]}
            defaultCandidate={null}
            onSave={vi.fn()}
            onClose={vi.fn()}
          />,
        );
        await expect.element(page.getByText("Preload extension tools on first turn")).toBeVisible();
        await expect.element(page.getByRole("textbox", { name: "Max tool calls" })).toBeVisible();
        expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
          document.documentElement.clientWidth,
        );
      }
    }
  });

  it("edits max tool calls independently of the context token cap switch and restores default when cleared", async () => {
    setup();
    const model: ModelSelection = {
      instanceId: ProviderInstanceId.make("codex"),
      model: "gpt-5",
    };
    const onSave = vi.fn<(preset: AgentPreset, originalId: string | null) => void>();
    const initialDraft = {
      ...createEmptyPresetDraft(model, []),
      name: "Tool Budget Preset",
      id: "tool-budget-preset",
      limitContextTokens: false,
    };

    await using screen = await render(
      <PresetEditorDialog
        key="create"
        environmentId={EnvironmentId.make("env-max-tool-calls")}
        initialDraft={initialDraft}
        existingPresets={[]}
        instanceEntries={[]}
        enabledInstanceIds={new Set([model.instanceId])}
        settings={DEFAULT_UNIFIED_SETTINGS}
        providers={[]}
        defaultCandidate={model}
        onSave={onSave}
        onClose={vi.fn()}
      />,
    );

    const contextSwitch = page.getByRole("switch", { name: "Custom context token cap" });
    await expect.element(contextSwitch).not.toBeChecked();
    await expect
      .element(page.getByRole("spinbutton", { name: /Max context tokens/ }))
      .not.toBeInTheDocument();

    const maxToolCallsInput = page.getByRole("textbox", { name: "Max tool calls" });
    await expect.element(maxToolCallsInput).toBeVisible();
    await expect.element(maxToolCallsInput).toHaveValue("");
    await expect
      .element(maxToolCallsInput)
      .toHaveAttribute("placeholder", `Default (${DEFAULT_AGENT_PRESET_MAX_TOOL_CALLS})`);

    const saveButton = page.getByRole("button", { name: "Create preset" });
    await userEvent.fill(maxToolCallsInput, "1e2");
    await expect.element(saveButton).toBeDisabled();
    await expect
      .element(
        page.getByText(
          "Max tool calls must be a positive integer, or leave blank to use the default.",
        ),
      )
      .toBeVisible();

    await userEvent.fill(maxToolCallsInput, "250");
    await expect.element(saveButton).toBeEnabled();
    await saveButton.click();

    expect(onSave).toHaveBeenCalledTimes(1);
    const savedPreset = onSave.mock.calls[0]![0];
    expect(savedPreset.maxContextTokens).toBeNull();
    expect(savedPreset.maxToolCalls).toBe(250);

    await screen.rerender(
      <PresetEditorDialog
        key="edit"
        environmentId={EnvironmentId.make("env-max-tool-calls")}
        initialDraft={presetToDraft(savedPreset)}
        existingPresets={[savedPreset]}
        instanceEntries={[]}
        enabledInstanceIds={new Set([model.instanceId])}
        settings={DEFAULT_UNIFIED_SETTINGS}
        providers={[]}
        defaultCandidate={model}
        onSave={onSave}
        onClose={vi.fn()}
      />,
    );

    await expect.element(maxToolCallsInput).toHaveValue("250");
    await userEvent.clear(maxToolCallsInput);
    const updateButton = page.getByRole("button", { name: "Save preset" });
    await expect.element(updateButton).toBeEnabled();
    await updateButton.click();

    expect(onSave).toHaveBeenCalledTimes(2);
    const resetPreset = onSave.mock.calls[1]![0];
    expect(resetPreset.maxToolCalls).toBeUndefined();
    expect("maxToolCalls" in resetPreset).toBe(false);
  });
});
