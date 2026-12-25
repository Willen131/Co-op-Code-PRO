import { EnvironmentId, ProjectId, type DesktopWslState } from "@coop-code/contracts";
import { BearerConnectionTarget } from "@coop-code/client-runtime/connection";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { DraftId } from "~/composerDraftStore";
import * as session from "~/state/session";
import type { EnvironmentPresentation } from "~/state/environments";
import type { EnvironmentOption } from "../BranchToolbar.logic";
import { DraftEnvironmentPicker, useDraftEnvironmentPicker } from "./DraftEnvironmentPicker";

vi.mock("~/state/session", { spy: true });
vi.mock("~/state/waitForAtomValue", () => ({ waitForAtomValue: async () => true }));

it("offers an installed WSL distro and switches the draft after its environment connects", async () => {
  using _scope = vi.spyOn(session, "useEnvironmentScope").mockReturnValue(true);
  const previousBridge = window.desktopBridge;
  using _bridge = {
    [Symbol.dispose]: () => {
      if (previousBridge) window.desktopBridge = previousBridge;
      else delete window.desktopBridge;
    },
  };
  const installed: DesktopWslState = {
    available: true,
    distro: null,
    enabled: false,
    wslOnly: false,
    preflightError: null,
    distros: [{ name: "Ubuntu-22.04", isDefault: true, version: 2 }],
  };
  const enable = vi.fn(async () => ({ ...installed, enabled: true, distro: "Ubuntu-22.04" }));
  const setDistro = vi.fn(async () => installed);
  const setOnly = vi.fn(async () => installed);
  window.desktopBridge = {
    getClientPlatform: () => "win32",
    getLocalEnvironmentEnabled: () => true,
    getWslState: async () => installed,
    setWslBackendEnabled: enable,
    setWslDistro: setDistro,
    setWslOnly: setOnly,
  } as never;

  const windows = EnvironmentId.make("windows");
  const wsl = EnvironmentId.make("ubuntu");
  const change = vi.fn();
  const common = {
    draftId: DraftId.make("pick-wsl"),
    environmentId: windows,
    primaryEnvironmentId: windows,
    onChange: change,
  };
  const windowsOption: EnvironmentOption = {
    environmentId: windows,
    projectId: null,
    label: "This computer",
    isPrimary: true,
    machine: "desktop",
  };
  function BothPickers(props: Parameters<typeof useDraftEnvironmentPicker>[0]) {
    const picker = useDraftEnvironmentPicker(props);
    return (
      <>
        <section aria-label="Draft card">
          <DraftEnvironmentPicker picker={picker} card />
        </section>
        <section aria-label="Draft footer">
          <DraftEnvironmentPicker picker={picker} />
        </section>
      </>
    );
  }
  await using screen = await render(
    <BothPickers
      {...common}
      environments={new Map()}
      options={[{ ...windowsOption, projectId: ProjectId.make("windows-project") }]}
    />,
  );
  const card = screen.getByRole("region", { name: "Draft card" });
  const footer = screen.getByRole("region", { name: "Draft footer" });
  await card.getByRole("button", { name: "Choose environment" }).click();
  await page.getByRole("menuitem", { name: "Enable WSL (Ubuntu-22.04)" }).click();
  await expect.element(footer.getByText("Starting WSL…")).toBeVisible();
  await vi.waitFor(() => expect(enable).toHaveBeenCalledExactlyOnceWith(true));
  expect(setOnly).toHaveBeenCalledExactlyOnceWith(false);
  expect(setDistro).toHaveBeenCalledExactlyOnceWith("Ubuntu-22.04");
  expect(change).not.toHaveBeenCalled();

  const wslEnvironment = {
    entry: {
      target: new BearerConnectionTarget({
        environmentId: wsl,
        label: "Ubuntu-22.04",
        connectionId: "local:wsl:Ubuntu-22.04",
      }),
    },
  } as EnvironmentPresentation;
  await screen.rerender(
    <BothPickers
      {...common}
      environments={new Map([[wsl, wslEnvironment]])}
      options={[
        windowsOption,
        {
          environmentId: wsl,
          projectId: null,
          label: "Ubuntu-22.04",
          isPrimary: false,
          machine: "linux",
        },
      ]}
    />,
  );
  expect(change).toHaveBeenCalledExactlyOnceWith(wsl);
});
