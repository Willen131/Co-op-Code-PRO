import { ProviderInstanceId, type AgentPreset } from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { ComposerPresetMentionsPicker } from "./composerPresetMentionsPicker";

const CANDIDATES: readonly AgentPreset[] = [
  {
    id: "ro-claude",
    name: "只读代码体检",
    modelSelection: {
      instanceId: ProviderInstanceId.make("claude"),
      model: "claude-sonnet-4-6",
    },
    readOnly: true,
    maxContextTokens: 64_000,
    maxTurnsFallback: 15,
    instructions: "",
  },
  {
    id: "ro-codex",
    name: "只读代码体检",
    modelSelection: {
      instanceId: ProviderInstanceId.make("codex"),
      model: "gpt-5.4",
    },
    readOnly: false,
    maxContextTokens: null,
    maxTurnsFallback: 15,
    instructions: "",
  },
];

it("lists duplicate preset candidates with model and read-only badge, and dispatches selection or cancel", async () => {
  const onSelect = vi.fn();
  const onCancel = vi.fn();
  await using screen = await render(
    <ComposerPresetMentionsPicker
      presetName="只读代码体检"
      candidates={CANDIDATES}
      onSelect={onSelect}
      onCancel={onCancel}
    />,
  );

  await expect
    .element(screen.getByText('Multiple presets match "只读代码体检". Choose one to send:'))
    .toBeVisible();
  await expect.element(screen.getByText("claude/claude-sonnet-4-6")).toBeVisible();
  await expect.element(screen.getByText("codex/gpt-5.4")).toBeVisible();
  await expect.element(screen.getByText("Read only")).toBeVisible();

  await userEvent.click(screen.getByText("codex/gpt-5.4"));
  expect(onSelect).toHaveBeenCalledTimes(1);
  expect(onSelect).toHaveBeenCalledWith(CANDIDATES[1]);

  await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(onCancel).toHaveBeenCalledTimes(1);
});
