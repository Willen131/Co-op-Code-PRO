import { RegistryContext } from "@effect/atom-react";
import { type CacheStorageItem, EnvironmentId } from "@coop-code/contracts";
import { type ReactNode } from "react";
import { expect, it, vi } from "vite-plus/test";
import { render } from "../../../test/render";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { CacheSettings } from "./CacheSettings";

const state = vi.hoisted(() => ({
  items: [] as readonly CacheStorageItem[],
  allowed: true,
  clear: vi.fn(),
  confirm: vi.fn(),
  open: vi.fn(),
  hasFileManager: false,
  canOperate: false,
}));

vi.mock(import("../../state/server"), async (original) => {
  const actual = await original();
  const { AsyncResult, Atom } = await import("effect/reactivity");
  const caches = Atom.make(() => AsyncResult.success(state.items));
  const permission = Atom.make(() => state.allowed);
  return {
    ...actual,
    serverEnvironment: {
      ...actual.serverEnvironment,
      cacheStorage: (() => caches) as never,
      clearCacheStorage: {
        ...actual.serverEnvironment.clearCacheStorage,
        permissionAtom: () => permission,
      },
    },
  };
});
vi.mock(import("../../state/use-atom-command"), async () => {
  const { shellEnvironment: shell } = await import("../../state/shell");
  return {
    useAtomCommand: ((command: unknown) =>
      command === shell.openInEditor ? state.open : state.clear) as never,
  };
});
vi.mock(import("../../state/session"), async (original) => ({
  ...(await original()),
  useEnvironmentScope: () => state.canOperate,
}));
vi.mock(import("../../localApi"), async (original) => ({
  ...(await original()),
  ensureLocalApi: (() => ({ dialogs: { confirm: state.confirm } })) as never,
}));
vi.mock(import("./SettingsScopeContext"), async (original) => ({
  ...(await original()),
  useSettingsScope: (() => ({
    connectedEnvironments: [
      {
        environmentId: EnvironmentId.make("local"),
        label: "This PC",
        serverConfig: { availableEditors: state.hasFileManager ? ["file-manager"] : [] },
      },
    ],
  })) as never,
}));
vi.mock(import("./settingsLayout"), async (original) => ({
  ...(await original()),
  SettingsPageContainer: ({ children }: { children: ReactNode }) => <>{children}</>,
  SettingsRow: ({ title, description, control }) => (
    <div>
      <h3>{title}</h3>
      {description}
      {control}
    </div>
  ),
}));

function setup(allowed = true) {
  appAtomRegistry.reset();
  state.items = [{ id: "modelPrices", directory: "/isolated/userdata", bytes: 2048 }];
  state.allowed = allowed;
  state.confirm.mockReset();
  state.clear.mockReset();
  state.open.mockReset().mockResolvedValue({ _tag: "Success" });
  state.hasFileManager = false;
  state.canOperate = false;
}

const panel = () => (
  <RegistryContext.Provider value={appAtomRegistry}>
    <CacheSettings />
  </RegistryContext.Provider>
);

it("shows the cache location and reloads its size after a confirmed clear", async () => {
  setup();
  state.confirm.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  state.clear.mockImplementationOnce(async () => {
    state.items = state.items.map((item) => ({ ...item, bytes: 0 }));
    return { _tag: "Success" };
  });
  await using screen = await render(panel());
  const clear = screen.getByRole("button", { name: "Clear Model price cache" });
  await expect.element(screen.getByText("/isolated/userdata")).toBeVisible();
  await expect.element(screen.getByText("2.00 KB")).toBeVisible();

  await clear.click();
  await expect.element(clear).toBeEnabled();
  expect(state.clear).not.toHaveBeenCalled();
  await clear.click();

  await expect.element(screen.getByText("0 B")).toBeVisible();
  await expect.element(clear).toBeDisabled();
  expect(state.clear).toHaveBeenCalledExactlyOnceWith({
    environmentId: "local",
    input: { id: "modelPrices" },
  });
});

it("shows cache sizes with a read-only grant", async () => {
  setup(false);
  await using screen = await render(panel());
  await expect.element(screen.getByText("2.00 KB")).toBeVisible();
  await expect
    .element(screen.getByRole("button", { name: "Clear Model price cache" }))
    .toBeDisabled();
});

it("opens the selected environment's cache directory without an edit grant", async () => {
  setup(false);
  state.hasFileManager = true;
  state.canOperate = true;
  state.items = [{ ...state.items[0]!, bytes: 0, directoryAvailable: true }];
  await using screen = await render(panel());
  await screen.getByRole("button", { name: "Open folder" }).click();
  expect(state.open).toHaveBeenCalledExactlyOnceWith({
    environmentId: "local",
    input: { editor: "file-manager", cwd: "/isolated/userdata" },
  });
});

it("offers to copy the path when a cache directory does not exist", async () => {
  setup();
  state.hasFileManager = true;
  state.canOperate = true;
  state.items = [{ ...state.items[0]!, bytes: 0, directoryAvailable: false }];
  await using screen = await render(panel());
  using write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
  await screen.getByRole("button", { name: "Copy path" }).click();
  expect(write).toHaveBeenCalledWith("/isolated/userdata");
  expect(state.open).not.toHaveBeenCalled();
});

it("keeps checkpoint totals separate from the scratch folder and offers no path actions", async () => {
  setup();
  state.items = [
    { id: "scratchSessions", directory: "/isolated/scratch", bytes: 1024 },
    {
      id: "scratchSessions",
      directory: "coop-checkpoint-indexes",
      bytes: 4096,
      directoryAvailable: false,
    },
  ];
  await using screen = await render(panel());
  await expect.element(screen.getByText("Git checkpoint indexes")).toBeVisible();
  await expect.element(screen.getByText("No-project session cache")).toBeVisible();
  await expect.element(screen.getByText("coop-checkpoint-indexes")).not.toBeInTheDocument();
  await expect.element(screen.getByRole("button", { name: "Copy path" })).toBeVisible();
});

it("renders only Copy path and Open folder for No-project session cache", async () => {
  setup();
  state.hasFileManager = true;
  state.canOperate = true;
  state.items = [
    {
      id: "scratchSessions",
      directory: "/isolated/scratch",
      bytes: 1024,
      directoryAvailable: true,
    },
  ];
  await using screen = await render(panel());
  await expect.element(screen.getByText("No-project session cache")).toBeVisible();
  await expect.element(screen.getByText("/isolated/scratch")).toBeVisible();
  await expect.element(screen.getByRole("button", { name: "Copy path" })).toBeVisible();
  await expect.element(screen.getByRole("button", { name: "Open folder" })).toBeEnabled();
  await expect
    .element(screen.getByRole("button", { name: "Clear No-project session cache" }))
    .not.toBeInTheDocument();

  using write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
  await screen.getByRole("button", { name: "Copy path" }).click();
  expect(write).toHaveBeenCalledWith("/isolated/scratch");

  await screen.getByRole("button", { name: "Open folder" }).click();
  expect(state.open).toHaveBeenCalledExactlyOnceWith({
    environmentId: "local",
    input: { editor: "file-manager", cwd: "/isolated/scratch" },
  });
});
