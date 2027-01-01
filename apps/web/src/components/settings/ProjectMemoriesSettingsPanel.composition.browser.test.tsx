import { DEFAULT_UNIFIED_SETTINGS, EnvironmentId } from "@coop-code/contracts";
import { Atom } from "effect/reactivity";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { act, render } from "../../../test/render";
import { ProjectMemoriesSettingsPanel } from "./ProjectMemoriesSettingsPanel";

const envId = EnvironmentId.make("local");
const savePermissionAtom = Atom.make(true);
const promotePermissionAtom = Atom.make(true);

vi.mock(import("./SettingsScopeContext"), async (original) => ({
  ...(await original()),
  useSettingsScope: (() => ({
    scope: { kind: "global" },
    environment: {
      environmentId: envId,
      connection: { phase: "connected" },
      serverConfig: {},
    },
  })) as never,
}));

vi.mock(import("../../hooks/useSettings"), async (original) => ({
  ...(await original()),
  useEnvironmentSettings: (() => DEFAULT_UNIFIED_SETTINGS) as never,
  useUpdateEnvironmentSettings: (() => vi.fn()) as never,
}));

vi.mock(import("../../state/session"), async (original) => ({
  ...(await original()),
  useEnvironmentScope: () => true,
}));

vi.mock(import("../../state/entities"), async (original) => ({
  ...(await original()),
  useProjects: () => [],
}));

vi.mock(import("../../state/projectMemories"), async (original) => ({
  ...(await original()),
  projectMemoriesEnvironment: {
    save: { permissionAtom: () => savePermissionAtom },
    promoteToGlobal: { permissionAtom: () => promotePermissionAtom },
  } as never,
  useProjectMemory: (() => ({
    data: { content: "", updatedAt: null },
    isLoading: false,
    error: null,
  })) as never,
  useSaveProjectMemory: (() => vi.fn()) as never,
  usePromoteProjectMemoryToGlobal: (() => vi.fn()) as never,
}));

it("ignores IME composing Enter before adding a memory entry card", async () => {
  await using _screen = await render(<ProjectMemoriesSettingsPanel />);
  const input = page.getByPlaceholder("Add a single-line project lesson or rule…");
  await input.fill("中文记忆条目");

  for (const composition of [
    { isComposing: true, keyCode: 13 },
    { isComposing: false, keyCode: 229 },
  ]) {
    const event = new KeyboardEvent("keydown", {
      key: "Enter",
      bubbles: true,
      cancelable: true,
      ...composition,
    });
    await act(() => input.element().dispatchEvent(event));
    expect(event.defaultPrevented, JSON.stringify(composition)).toBe(false);
    await expect.element(input).toHaveValue("中文记忆条目");
  }

  await userEvent.keyboard("{Enter}");
  await expect.element(input).toHaveValue("");
  await expect
    .element(page.getByRole("textbox", { name: "Memory entry 1" }))
    .toHaveValue("中文记忆条目");
});
