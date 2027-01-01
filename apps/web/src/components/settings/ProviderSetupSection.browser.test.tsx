import {
  EnvironmentId,
  ProviderDriverKind,
  ProviderInstanceId,
  type ProviderAuthState,
  type ProviderInstallState,
  type ServerProvider,
} from "@coop-code/contracts";
import { userEvent } from "vite-plus/test/browser";
import { describe, expect, it, vi } from "vite-plus/test";

import { act, render } from "../../../test/render";

const setup = vi.hoisted(() => ({
  auth: null as ProviderAuthState | null,
  installation: null as ProviderInstallState | null,
  authState: vi.fn(() => "auth"),
  installState: vi.fn(() => "installation"),
  authError: null as string | null,
  installError: null as string | null,
  refreshAuth: vi.fn(),
  refreshInstall: vi.fn(),
  startAuth: vi.fn(),
  completeAuth: vi.fn(),
  respondAuth: vi.fn(),
  cancelAuth: vi.fn(),
  logoutAuth: vi.fn(),
  startInstall: vi.fn(),
  cancelInstall: vi.fn(),
  removeInstall: vi.fn(),
  confirm: vi.fn(),
}));

vi.mock(import("../../state/server"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    serverEnvironment: {
      ...actual.serverEnvironment,
      providerAuthState: setup.authState as never,
      providerInstallState: setup.installState as never,
      startProviderAuth: setup.startAuth as never,
      completeProviderAuth: setup.completeAuth as never,
      respondProviderAuth: setup.respondAuth as never,
      cancelProviderAuth: setup.cancelAuth as never,
      logoutProviderAuth: setup.logoutAuth as never,
      startProviderInstall: setup.startInstall as never,
      cancelProviderInstall: setup.cancelInstall as never,
      removeProviderInstallation: setup.removeInstall as never,
    },
  };
});
vi.mock(import("../../state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: ((command: unknown) => command) as never,
}));
const queryListeners = vi.hoisted(() => new Set<() => void>());
vi.mock(import("../../state/query"), async (original) => {
  const { useSyncExternalStore } = await import("react");
  const subscribe = (listener: () => void) => {
    queryListeners.add(listener);
    return () => queryListeners.delete(listener);
  };
  return {
    ...(await original()),
    useEnvironmentQuery: ((atom: string | null) => ({
      data: useSyncExternalStore(atom ? subscribe : () => () => {}, () =>
        atom === "auth" ? setup.auth : atom === "installation" ? setup.installation : null,
      ),
      error:
        atom === "auth" ? setup.authError : atom === "installation" ? setup.installError : null,
      isPending: false,
      refresh: atom === "auth" ? setup.refreshAuth : setup.refreshInstall,
    })) as never,
  };
});
const publish = () =>
  act(async () => {
    for (const listener of queryListeners) listener();
  });
vi.mock(import("../../localApi"), async (original) => ({
  ...(await original()),
  ensureLocalApi: () => ({ dialogs: { confirm: setup.confirm } }) as never,
}));

import { ProviderSetupSection } from "./ProviderSetupSection";

const environmentId = EnvironmentId.make("remote-google");
const instanceId = ProviderInstanceId.make("antigravity_work");
const provider: ServerProvider = {
  instanceId,
  driver: ProviderDriverKind.make("antigravity"),
  installed: true,
  enabled: true,
  version: "test-version",
  status: "error",
  auth: { status: "unauthenticated" },
  checkedAt: "2026-09-02T00:00:00.000Z",
  models: [],
  skills: [],
  slashCommands: [],
  setup: { canAuthenticate: true, canInstall: true },
};

function authState(patch: Partial<ProviderAuthState> = {}): ProviderAuthState {
  return {
    instanceId,
    phase: "waiting",
    flowId: "flow-1",
    authorizationUrl: "https://accounts.google.com/o/oauth2/v2/auth?state=test-only",
    expiresAt: "2026-09-02T00:05:00.000Z",
    message: null,
    ...patch,
  };
}

interface SectionOptions {
  authMethod?: "gemini-api-key";
  readOnly?: boolean;
  provider?: ServerProvider;
  enabled?: boolean;
  binaryPath?: string;
}

function section(options: SectionOptions = {}) {
  return (
    <ProviderSetupSection
      environmentId={environmentId}
      environmentLabel="Remote Google device"
      instanceId={instanceId}
      provider={options.provider ?? provider}
      authMethod={options.authMethod}
      binaryPath={options.binaryPath}
      enabled={options.enabled ?? true}
      readOnly={options.readOnly ?? false}
      onEnable={vi.fn()}
    />
  );
}

async function renderSetup(options: SectionOptions = {}) {
  const screen = await render(section(options));
  const { container } = screen;
  const button = (label: string) =>
    [...container.querySelectorAll("button")].find(
      (element) => element.textContent === label || element.getAttribute("aria-label") === label,
    ) ?? null;
  return Object.assign(screen, {
    button,
    async click(label: string) {
      const target = button(label);
      expect(target, `button ${label}`).not.toBeNull();
      expect(target!.disabled, `${label} disabled`).toBe(false);
      await act(async () => target!.click());
    },
    occurrences: (text: string) => (container.textContent ?? "").split(text).length - 1,
    callbackInput: () =>
      container.querySelector<HTMLInputElement>(`[id="provider-callback-${instanceId}"]`)!,
  });
}

function resetSetup() {
  vi.clearAllMocks();
  setup.authError = null;
  setup.installError = null;
  setup.auth = authState();
  setup.installation = {
    driver: ProviderDriverKind.make("antigravity"),
    operationId: null,
    phase: "idle",
    downloadedBytes: 0,
    totalBytes: null,
    version: null,
    installedVersion: null,
    canRemove: false,
    message: null,
  };
  for (const command of [
    setup.startAuth,
    setup.completeAuth,
    setup.cancelAuth,
    setup.logoutAuth,
    setup.startInstall,
    setup.cancelInstall,
    setup.removeInstall,
  ]) {
    command.mockReset().mockResolvedValue({ _tag: "Success", value: undefined });
  }
  setup.confirm.mockReset().mockResolvedValue(false);
}

describe("Antigravity setup", () => {
  it("subscribes only to advertised capabilities and releases them when switching modes", async () => {
    resetSetup();
    const view = (canInstall: boolean, canAuthenticate: boolean) => ({
      provider: {
        ...provider,
        setup: { canInstall, canAuthenticate, documentationUrl: "https://example.org/setup" },
      },
    });
    await using screen = await renderSetup(view(false, false));
    expect(setup.authState).not.toHaveBeenCalled();
    expect(setup.installState).not.toHaveBeenCalled();
    expect(queryListeners.size).toBe(0);
    expect(screen.occurrences("Installed.")).toBe(1);
    await expect.element(screen.getByRole("link", { name: "Open docs" })).toBeVisible();
    await screen.rerender(section(view(true, false)));
    expect(setup.authState).not.toHaveBeenCalled();
    expect(queryListeners.size).toBe(1);
    await screen.click("Install managed runtime");
    expect(setup.startInstall).toHaveBeenCalledExactlyOnceWith({
      environmentId,
      input: { instanceId },
    });
    setup.installState.mockClear();
    await screen.rerender(section(view(false, true)));
    expect(setup.installState).not.toHaveBeenCalled();
    expect(queryListeners.size).toBe(1);
    expect(screen.button("Cancel sign-in")?.disabled).toBe(false);
    expect(screen.button("Install managed runtime")).toBeNull();
    await screen.rerender(section());
    expect(queryListeners.size).toBe(2);
    expect(screen.button("Install managed runtime")?.disabled).toBe(true);
    await screen.rerender(section({ readOnly: true }));
    expect(queryListeners.size).toBe(0);
    await screen.rerender(section({ provider: { ...provider, setup: undefined } }));
    expect(queryListeners.size).toBe(0);
  });

  it("reports a shared query failure once and retries only failed subscriptions", async () => {
    resetSetup();
    setup.authError = setup.installError = "Environment offline";
    await using screen = await renderSetup();
    expect(screen.occurrences("Environment offline")).toBe(1);
    await screen.click("Retry setup status");
    expect(setup.refreshAuth).toHaveBeenCalledTimes(1);
    expect(setup.refreshInstall).toHaveBeenCalledTimes(1);
    setup.installError = null;
    setup.auth = authState({ phase: "idle", authorizationUrl: null, flowId: null });
    await publish();
    expect(screen.button("Sign in with Google")?.disabled).toBe(true);
    await screen.click("Retry setup status");
    expect(setup.refreshAuth).toHaveBeenCalledTimes(2);
    expect(setup.refreshInstall).toHaveBeenCalledTimes(1);
    setup.authError = null;
    setup.auth = { ...setup.auth };
    await publish();
    expect(screen.container.querySelector("[role=alert]")).toBeNull();
    await screen.click("Sign in with Google");
  });

  it("announces the same server failure once across both status snapshots", async () => {
    resetSetup();
    const message = "Runtime unavailable";
    setup.auth = authState({ phase: "failed", message });
    setup.installation = { ...setup.installation!, phase: "failed", message };
    await using screen = await renderSetup();
    await expect.element(screen.getByRole("alert")).toHaveTextContent(message);
    expect(screen.occurrences(message)).toBe(1);
    expect(screen.button("Retry installation")?.disabled).toBe(false);
    expect(screen.button("Retry sign-in")?.disabled).toBe(false);
    expect(screen.button("Open browser")).toBeNull();
  });

  it("keeps credential actions in sync with runtime readiness and the enabled setting", async () => {
    resetSetup();
    setup.auth = authState({ phase: "idle", authorizationUrl: null, flowId: null });
    const options = {
      authMethod: "gemini-api-key" as const,
      provider: { ...provider, installed: false },
    };
    await using screen = await renderSetup(options);
    expect(screen.button("Connect")?.disabled).toBe(true);
    setup.installation = { ...setup.installation!, installedVersion: "1" };
    await publish();
    expect(screen.button("Connect")?.disabled).toBe(false);
    await screen.rerender(section({ ...options, enabled: false }));
    expect(screen.button("Connect")?.disabled).toBe(true);
    expect(screen.button("Enable Antigravity")?.disabled).toBe(false);
  });

  it("guides Google sign-in after the managed runtime finishes installing", async () => {
    resetSetup();
    setup.auth = authState({ phase: "idle", flowId: null, authorizationUrl: null });
    await using screen = await renderSetup({ provider: { ...provider, installed: false } });
    expect(screen.button("Sign in with Google")?.disabled).toBe(true);
    await screen.click("Install Antigravity");
    setup.installation = { ...setup.installation!, installedVersion: "test-version" };
    await publish();
    await screen.click("Sign in with Google");
    expect(setup.startAuth).toHaveBeenCalledExactlyOnceWith({
      environmentId,
      input: { instanceId },
    });

    setup.auth = authState();
    await publish();
    await expect.element(screen.getByRole("button", { name: "Open browser" })).toBeVisible();
    expect(screen.occurrences("If Google shows a code, paste it in the field below.")).toBe(1);
  });

  it("can start installation before the first install snapshot arrives", async () => {
    resetSetup();
    setup.auth = authState({ phase: "idle", flowId: null, authorizationUrl: null });
    const idleInstallation = setup.installation!;
    setup.installation = null;
    let resolveStart!: () => void;
    const command = new Promise<{ _tag: "Success"; value: undefined }>((resolve) => {
      resolveStart = () => resolve({ _tag: "Success", value: undefined });
    });
    setup.startInstall.mockReturnValueOnce(command);
    await using screen = await renderSetup({ provider: { ...provider, installed: false } });

    await screen.click("Install Antigravity");
    await expect
      .element(screen.getByRole("status").filter({ hasText: "Starting installation." }))
      .toBeVisible();

    setup.installation = {
      ...idleInstallation,
      operationId: "install-1",
      phase: "downloading",
      downloadedBytes: 1_000_000,
      totalBytes: 2_000_000,
    };
    await publish();
    await expect
      .element(screen.getByRole("button", { name: "Cancel installation" }))
      .toBeDisabled();
    await act(async () => resolveStart());
    await expect.element(screen.getByRole("button", { name: "Cancel installation" })).toBeEnabled();
    await expect
      .element(screen.getByRole("status").filter({ hasText: "Downloading 1.0 MB of 2.0 MB." }))
      .toBeVisible();
    await expect
      .element(screen.getByRole("progressbar", { name: "Antigravity download" }))
      .toHaveAttribute("value", "1000000");
    await screen.click("Cancel installation");
    expect(setup.cancelInstall).toHaveBeenCalledExactlyOnceWith({
      environmentId,
      input: { instanceId, operationId: "install-1" },
    });
  });

  it("waits for verified auth after submitting a callback to the selected environment", async () => {
    resetSetup();
    const callbackUrl = "http://127.0.0.1:5555/?state=test-only&code=test-only";
    await using screen = await renderSetup();
    await userEvent.fill(screen.callbackInput(), callbackUrl);
    await screen.click("Continue");

    expect(setup.completeAuth).toHaveBeenCalledWith({
      environmentId,
      input: { instanceId, flowId: "flow-1", callbackUrl },
    });
    expect(screen.occurrences("Signed in.")).toBe(0);
    expect(screen.callbackInput().value).toBe("");

    setup.auth = authState({ phase: "verifying", authorizationUrl: null });
    await publish();
    expect(screen.occurrences("Signed in.")).toBe(0);
    setup.auth = authState({ phase: "succeeded", authorizationUrl: null });
    await screen.rerender(
      section({
        provider: { ...provider, status: "ready", auth: { status: "authenticated" } },
      }),
    );
    expect(screen.occurrences("Signed in.")).toBe(1);
  });

  it("does not send a callback left over from a replaced sign-in flow", async () => {
    resetSetup();
    const interaction = {
      type: "browser" as const,
      id: "same-interaction",
      url: "https://example.com/login",
      requiresConsent: false,
      acceptsCallback: true,
    };
    setup.auth = authState({ interaction });
    await using screen = await renderSetup();
    await userEvent.fill(
      screen.callbackInput(),
      "http://127.0.0.1:5555/?state=old-flow&code=test-only",
    );
    setup.auth = authState({ flowId: "flow-2", interaction });
    await publish();
    expect(screen.callbackInput().value).toBe("");
    await act(async () => screen.callbackInput().form!.requestSubmit());

    expect(setup.completeAuth).not.toHaveBeenCalled();
    expect(setup.authState).toHaveBeenLastCalledWith({ environmentId, input: { instanceId } });
  });

  it("does not let a shared managed install hide an invalid custom binary path", async () => {
    resetSetup();
    setup.auth = authState({ phase: "idle", flowId: null, authorizationUrl: null });
    setup.installation = {
      ...setup.installation!,
      installedVersion: "test-version",
      canRemove: true,
    };
    await using screen = await renderSetup({
      provider: { ...provider, installed: false },
      binaryPath: "/missing/antigravity",
    });
    expect(screen.button("Sign in with Google")?.disabled).toBe(true);
    expect(screen.occurrences("The configured Antigravity runtime is unavailable.")).toBe(1);
    expect(screen.button("Reinstall Antigravity")?.disabled).toBe(false);
    await screen.rerender(
      section({ provider: { ...provider, installed: false }, binaryPath: "   " }),
    );
    expect(screen.button("Sign in with Google")?.disabled).toBe(false);
    expect(setup.startAuth).not.toHaveBeenCalled();
  });

  it("cancels an obsolete removal confirmation when installation capability is withdrawn", async () => {
    resetSetup();
    setup.auth = authState({ phase: "idle", authorizationUrl: null, flowId: null });
    setup.installation = {
      ...setup.installation!,
      installedVersion: "1",
      version: "2",
      canRemove: true,
    };
    const confirmation = Promise.withResolvers<boolean>();
    setup.confirm.mockReturnValueOnce(confirmation.promise);
    await using screen = await renderSetup();
    expect(screen.button("Update Antigravity")?.disabled).toBe(false);
    await screen.click("Remove downloaded runtime");
    expect(setup.confirm).toHaveBeenCalledTimes(1);
    await screen.rerender(
      section({ provider: { ...provider, setup: { canAuthenticate: true, canInstall: false } } }),
    );
    await act(() => confirmation.resolve(true));
    expect(setup.removeInstall).not.toHaveBeenCalled();
    expect(screen.button("Remove downloaded runtime")).toBeNull();
    expect(screen.button("Update Antigravity")).toBeNull();
    expect(screen.button("Sign in with Google")?.disabled).toBe(false);
  });
});
