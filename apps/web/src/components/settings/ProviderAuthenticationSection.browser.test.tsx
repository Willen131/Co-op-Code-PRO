import {
  EnvironmentId,
  ProviderDriverKind,
  ProviderInstanceId,
  type ProviderAuthState,
  type ServerProvider,
} from "@coop-code/contracts";
import { RegistryContext } from "@effect/atom-react";
import * as Cause from "effect/Cause";
import { AsyncResult, Atom } from "effect/reactivity";
import { describe, expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { act, render } from "../../../test/render";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { ProviderAuthenticationSection } from "./ProviderAuthenticationSection";

const api = vi.hoisted(() => ({
  authState: vi.fn(),
  start: vi.fn(),
  cancel: vi.fn(),
  logout: vi.fn(),
  confirm: vi.fn(),
}));

vi.mock(import("../../state/server"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    serverEnvironment: {
      ...actual.serverEnvironment,
      providerAuthState: api.authState,
      startProviderAuth: api.start as never,
      cancelProviderAuth: api.cancel as never,
      logoutProviderAuth: api.logout as never,
    },
  };
});
vi.mock(import("../../state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: ((command: unknown) => command) as never,
}));
vi.mock(import("../../localApi"), async (original) => ({
  ...(await original()),
  ensureLocalApi: () => ({ dialogs: { confirm: api.confirm } }) as never,
}));

const environmentId = EnvironmentId.make("remote");
const instanceId = ProviderInstanceId.make("cursor_work");
const provider: ServerProvider = {
  instanceId,
  driver: ProviderDriverKind.make("cursor"),
  installed: true,
  enabled: true,
  version: null,
  status: "ready",
  auth: { status: "unauthenticated" },
  checkedAt: "2026-09-02T00:00:00.000Z",
  models: [],
  skills: [],
  slashCommands: [],
  setup: { canAuthenticate: true, canInstall: false },
};

function snapshot(patch: Partial<ProviderAuthState> = {}) {
  const state: ProviderAuthState = {
    instanceId,
    phase: "idle",
    flowId: null,
    authorizationUrl: null,
    expiresAt: null,
    message: null,
    ...patch,
  };
  return AsyncResult.success(state);
}

function section(
  patch: Partial<ServerProvider> = {},
  readOnly = false,
  environment = environmentId,
) {
  return (
    <RegistryContext.Provider value={appAtomRegistry}>
      <ProviderAuthenticationSection
        environmentId={environment}
        environmentLabel="Work device"
        instanceId={patch.instanceId ?? instanceId}
        provider={{ ...provider, ...patch }}
        readOnly={readOnly}
      />
    </RegistryContext.Provider>
  );
}

function resetApi(initial: AsyncResult.AsyncResult<ProviderAuthState, Error> = snapshot()) {
  vi.resetAllMocks();
  const atom = Atom.make(initial);
  api.authState.mockReturnValue(atom);
  for (const command of [api.start, api.cancel, api.logout]) {
    command.mockResolvedValue(AsyncResult.success(undefined));
  }
  return (patch: Partial<ProviderAuthState> = {}) =>
    act(() => appAtomRegistry.set(atom, snapshot(patch)));
}

describe("Provider authentication", () => {
  it("does not subscribe when read-only, unsupported or externally configured", async () => {
    resetApi();
    await using screen = await render(section({}, true));
    await expect.element(screen.getByRole("button", { name: "Sign in" })).toBeDisabled();
    await screen.rerender(section({ setup: undefined }));
    expect(screen.container.querySelector("button")).toBeNull();
    const setup = {
      canAuthenticate: false,
      canInstall: true,
      documentationUrl: "https://example.org/docs",
    };
    await screen.rerender(section({ setup }));
    await expect
      .element(screen.getByRole("link", { name: "Open docs" }))
      .toHaveAttribute("href", setup.documentationUrl);
    await screen.rerender(section({ setup, auth: { status: "authenticated", canLogout: false } }));
    await expect.element(screen.getByRole("status")).toHaveTextContent("Signed in.");
    expect(screen.container.querySelector("button, a")).toBeNull();
    expect(api.authState).not.toHaveBeenCalled();
    expect(api.start).not.toHaveBeenCalled();
  });

  it("keeps sign-in disabled until discovery completes and uses docs for empty methods", async () => {
    const publish = resetApi();
    const acp = {
      driver: ProviderDriverKind.make("acpRegistry"),
      setup: {
        canAuthenticate: true,
        canInstall: false,
        documentationUrl: "https://example.org/acp",
      },
    };
    await using screen = await render(section(acp));
    await expect
      .element(screen.getByRole("status"))
      .toHaveTextContent("Discovering sign-in methods…");
    await expect.element(screen.getByRole("button", { name: "Sign in" })).toBeDisabled();
    await publish({ methods: [] });
    await expect.element(screen.getByRole("link", { name: "Open docs" })).toBeVisible();
    expect(screen.container.querySelector("button")).toBeNull();
    await publish({
      methods: [{ id: "browser", name: "Browser", description: null, type: "agent" }],
    });
    await screen.rerender(section({ ...acp, installed: false }));
    await expect.element(screen.getByRole("button", { name: "Sign in" })).toBeDisabled();
    await screen.rerender(section(acp));
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
    expect(api.start).toHaveBeenCalledExactlyOnceWith({ environmentId, input: { instanceId } });
  });

  it("only offers browser actions while waiting and respects logout capability", async () => {
    const flow = { flowId: "flow-1", authorizationUrl: "https://example.org/auth" };
    const publish = resetApi(snapshot({ ...flow, phase: "waiting" }));
    await using screen = await render(section());
    await expect.element(screen.getByRole("button", { name: "Open browser" })).toBeEnabled();
    await expect.element(screen.getByRole("button", { name: "Copy sign-in link" })).toBeEnabled();
    await expect.element(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    await userEvent.click(screen.getByRole("button", { name: "Cancel sign-in" }));
    expect(api.cancel).toHaveBeenCalledExactlyOnceWith({
      environmentId,
      input: { instanceId, flowId: flow.flowId },
    });
    await publish({ ...flow, phase: "verifying" });
    expect(screen.container.querySelector("input")).toBeNull();
    expect(screen.container.querySelectorAll("button")).toHaveLength(1);
    await publish({ ...flow, phase: "succeeded" });
    await screen.rerender(section({ auth: { status: "authenticated", canLogout: false } }));
    await expect.element(screen.getByRole("button", { name: "Change account" })).toBeEnabled();
    expect(screen.container.querySelectorAll("button")).toHaveLength(1);
    await screen.rerender(section({ auth: { status: "authenticated", canLogout: true } }));
    api.confirm.mockResolvedValue(true);
    await userEvent.click(screen.getByRole("button", { name: "Sign out" }));
    expect(api.logout).toHaveBeenCalledExactlyOnceWith({ environmentId, input: { instanceId } });
  });

  it("discards pending state and late failures when switching environment and instance", async () => {
    const publish = resetApi();
    const first = Promise.withResolvers<void>();
    api.start.mockReturnValueOnce(first.promise);
    await using screen = await render(section());
    const signIn = screen.getByRole("button", { name: "Sign in" });
    await userEvent.click(signIn);
    await expect.element(signIn).toBeDisabled();
    const otherId = ProviderInstanceId.make("cursor_personal");
    const otherEnvironment = EnvironmentId.make("personal");
    await screen.rerender(section({ instanceId: otherId }, false, otherEnvironment));
    await expect.element(signIn).toBeDisabled();
    await publish({ instanceId: otherId });
    await userEvent.click(signIn);
    expect(api.start).toHaveBeenLastCalledWith({
      environmentId: otherEnvironment,
      input: { instanceId: otherId },
    });
    await act(() => first.reject(new Error("old request failed")));
    expect(screen.container.querySelector("[role=alert]")).toBeNull();
    await expect.element(signIn).toBeEnabled();
  });

  it("ignores a sign-out confirmation after the environment changes", async () => {
    resetApi();
    const confirmation = Promise.withResolvers<boolean>();
    api.confirm.mockReturnValueOnce(confirmation.promise);
    const account = { auth: { status: "authenticated" as const, canLogout: true } };
    await using screen = await render(section(account));
    await userEvent.click(screen.getByRole("button", { name: "Sign out" }));
    expect(api.confirm).toHaveBeenCalledTimes(1);
    await screen.rerender(section(account, false, EnvironmentId.make("new-device")));
    await act(() => confirmation.resolve(true));
    expect(api.logout).not.toHaveBeenCalled();
  });

  it("recovers from a subscription error and reports a failed command only once", async () => {
    const publish = resetApi(AsyncResult.failure(Cause.fail(new Error("Offline"))));
    await using screen = await render(section());
    await expect.element(screen.getByRole("alert")).toBeVisible();
    await expect.element(screen.getByRole("button", { name: "Sign in" })).toBeDisabled();
    await userEvent.click(screen.getByRole("button", { name: "Retry setup status" }));
    await publish();
    expect(screen.container.querySelector("[role=alert]")).toBeNull();
    await expect.element(screen.getByRole("button", { name: "Sign in" })).toBeEnabled();
    const message = "Provider sign-in failed. Try again.";
    await publish({ phase: "failed", message });
    await expect.element(screen.getByRole("alert")).toHaveTextContent(message);
    api.start.mockRejectedValueOnce(new Error("failed"));
    const retry = screen.getByRole("button", { name: "Retry sign-in" });
    await userEvent.click(retry);
    await expect.element(screen.getByRole("alert")).toHaveTextContent(message);
    expect(screen.container.textContent?.split(message)).toHaveLength(2);
    await userEvent.click(retry);
    await publish({ phase: "starting" });
    expect(screen.container.textContent).not.toContain(message);
    expect(api.start).toHaveBeenCalledTimes(2);
  });
});
