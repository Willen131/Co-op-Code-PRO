import {
  DEFAULT_SERVER_SETTINGS,
  EnvironmentId,
  ProviderInstanceId,
  type ApiDelegationSettings,
  type ServerSettings,
} from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import { RegistryContext, useAtomValue } from "@effect/atom-react";
import { Atom, AtomRegistry } from "effect/reactivity";
import { page, userEvent } from "vite-plus/test/browser";
import { act, render, stubGlobal } from "../../../test/render";
import { ApiDelegationSettingsPage } from "./ApiDelegationSettings";
import { ComposerPickerFooter } from "../chat/ComposerModelEffort";
import "../../index.css";

const state = vi.hoisted(() => ({
  settings: null as unknown as Atom.Writable<ServerSettings>,
  mayManage: true,
  phone: false,
  authenticated: true,
  save: vi.fn(),
}));
const environmentId = EnvironmentId.make("remote");
function setup() {
  state.settings = Atom.make(DEFAULT_SERVER_SETTINGS);
  state.mayManage = true;
  state.phone = false;
  state.authenticated = true;
  state.save.mockReset().mockResolvedValue({ _tag: "Success" });
}
vi.mock(import("../../state/server"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    serverEnvironment: { ...actual.serverEnvironment, settingsValueAtom: () => state.settings },
  };
});
vi.mock(import("./SettingsScopeContext"), () => ({
  useSettingsScope: (() => ({
    connectedEnvironments: [
      { environmentId, serverConfig: { settings: useAtomValue(state.settings) } },
    ],
  })) as never,
  useOptionalSettingsScope: () => null,
}));
vi.mock(import("../../state/environments"), async (original) => ({
  ...(await original()),
  usePrimaryEnvironmentId: () => environmentId,
}));
vi.mock(import("../../state/session"), async (original) => ({
  ...(await original()),
  useEnvironmentScope: () => state.mayManage,
  useEnvironmentSessionState: () => ({
    data: {
      authenticated: state.authenticated,
      mobileAccess: state.phone,
      auth: {
        policy: "remote-reachable",
        bootstrapMethods: [],
        sessionMethods: [],
        sessionCookieName: "test",
      },
    },
    hasError: false,
    isPending: false,
  }),
}));
vi.mock(import("../../state/use-atom-command"), () => ({ useAtomCommand: () => state.save }));

it("selects the credential mode and shows the risk under the control for approved attachments", async () => {
  setup();
  const registry = AtomRegistry.make();
  using _registry = { [Symbol.dispose]: () => registry.dispose() };
  await using screen = await render(
    <RegistryContext value={registry}>
      <ApiDelegationSettingsPage />
    </RegistryContext>,
  );
  const select = screen.getByRole("combobox", { name: "Outbound credential protection" });
  await expect.element(select).toHaveTextContent("Redact suspected credentials (default)");
  await expect.element(screen.getByRole("alert")).not.toBeInTheDocument();
  await select.click();
  await expect
    .element(page.getByRole("option", { name: "Block all credential matches" }))
    .toBeVisible();
  await expect
    .element(page.getByRole("option", { name: "Block only sensitive files and configured keys" }))
    .toBeVisible();
  await page.getByRole("option", { name: "Allow sensitive attachments with approval" }).click();
  expect(state.save).toHaveBeenCalledWith({
    environmentId,
    input: { patch: { apiDelegation: { credentialGuardMode: "off" } } },
  });
  await act(() =>
    registry.set(state.settings, {
      ...DEFAULT_SERVER_SETTINGS,
      apiDelegation: { ...DEFAULT_SERVER_SETTINGS.apiDelegation, credentialGuardMode: "off" },
    }),
  );
  const warning = screen.getByRole("alert");
  await expect.element(warning).toBeVisible();
  expect(warning.element().textContent).toContain(
    "local .env files or real keys to the external model API",
  );
});

it("keeps the picker and an unsaved delegation rule in sync with the same environment", async () => {
  setup();
  const registry = AtomRegistry.make();
  using _registry = { [Symbol.dispose]: () => registry.dispose() };
  const target = ProviderInstanceId.make("test-api");
  state.save.mockImplementation(
    async ({ input }: { input: { patch: { apiDelegation: Partial<ApiDelegationSettings> } } }) => {
      const settings = registry.get(state.settings);
      registry.set(state.settings, {
        ...settings,
        apiDelegation: { ...settings.apiDelegation, ...input.patch.apiDelegation },
      });
      return { _tag: "Success" };
    },
  );
  const form = () => (
    <RegistryContext value={registry}>
      <ComposerPickerFooter
        environmentId={environmentId}
        traits={null}
        runtimeMode="full-access"
        runtimeModeOptions={[]}
        onRuntimeModeChange={() => {}}
      />
      <ApiDelegationSettingsPage />
    </RegistryContext>
  );
  await using screen = await render(form());
  const toggle = screen.getByRole("switch", { name: "API delegation", exact: true });
  const settingsToggle = screen.getByRole("switch", { name: "On-demand automatic delegation" });
  await expect.element(toggle).toBeDisabled();
  await act(() =>
    registry.set(state.settings, {
      ...DEFAULT_SERVER_SETTINGS,
      apiDelegation: {
        ...DEFAULT_SERVER_SETTINGS.apiDelegation,
        target: { instanceId: target, model: "example" },
      },
      textGenerators: {
        [target]: {
          enabled: true,
          kind: "openaiCompatible",
          baseUrl: "https://example.test",
          apiKey: "",
        },
      },
    }),
  );
  await userEvent.fill(
    screen.getByRole("textbox", { name: "When to delegate" }),
    "Review public code",
  );
  await expect.element(toggle).toBeEnabled();
  (toggle.element() as HTMLElement).focus();
  await userEvent.keyboard(" ");
  await expect.element(settingsToggle).toBeChecked();
  expect(state.save).toHaveBeenCalledWith({
    environmentId,
    input: { patch: { apiDelegation: { enabled: true } } },
  });
  await screen.getByRole("button", { name: "Save", exact: true }).click();
  expect(state.save).toHaveBeenLastCalledWith({
    environmentId,
    input: { patch: { apiDelegation: { rule: "Review public code" } } },
  });
  const configured = registry.get(state.settings);
  await act(() => registry.set(state.settings, { ...configured, textGenerators: {} }));
  await expect.element(toggle).toBeEnabled();
  await toggle.click();
  await expect.element(settingsToggle).not.toBeChecked();
  await expect.element(toggle).toBeDisabled();
  state.mayManage = false;
  await act(() => registry.set(state.settings, configured));
  await expect.element(toggle).toBeChecked();
  await expect.element(toggle).toBeDisabled();
});

it("does not grant the phone switch to an unauthenticated pairing request", async () => {
  setup();
  state.phone = true;
  state.authenticated = false;
  state.mayManage = false;
  state.settings = Atom.make<ServerSettings>({
    ...DEFAULT_SERVER_SETTINGS,
    apiDelegation: { ...DEFAULT_SERVER_SETTINGS.apiDelegation, enabled: true },
  });
  await using screen = await render(<ApiDelegationSettingsPage />);
  await expect
    .element(screen.getByRole("switch", { name: "On-demand automatic delegation" }))
    .toBeDisabled();
});

it("lets a paired phone change only the delegation switch", async () => {
  setup();
  state.phone = true;
  state.mayManage = false;
  state.settings = Atom.make<ServerSettings>({
    ...DEFAULT_SERVER_SETTINGS,
    apiDelegation: { ...DEFAULT_SERVER_SETTINGS.apiDelegation, enabled: true },
  });
  const send = vi.fn().mockResolvedValue(new Response(null, { status: 204 }));
  using _http = stubGlobal("fetch", send);
  await using screen = await render(<ApiDelegationSettingsPage />);
  await expect
    .element(screen.getByRole("combobox", { name: "Outbound credential protection" }))
    .toBeDisabled();
  await expect.element(screen.getByRole("textbox", { name: "When to delegate" })).toBeDisabled();
  await screen.getByRole("switch", { name: "On-demand automatic delegation" }).click();
  expect(send).toHaveBeenCalledWith(
    "/api/mobile/api-delegation",
    expect.objectContaining({ method: "POST", body: JSON.stringify({ enabled: false }) }),
  );
  expect(state.save).not.toHaveBeenCalled();
});
