import { EnvironmentId, type DesktopBridge } from "@coop-code/contracts";
import type { EnvironmentConnectionPresentation } from "@coop-code/client-runtime/connection";
import { AsyncResult } from "effect/reactivity";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

const state = vi.hoisted(() => ({
  onRetry: null as null | ((environmentId: unknown) => Promise<unknown>),
  useRealDelay: false,
}));

vi.mock(import("../../hooks/useEnvironmentDisconnectDelay"), async (importOriginal) => {
  const actual = await importOriginal();
  return {
    ...actual,
    useEnvironmentDisconnectDelay: (environmentId: EnvironmentId | null) =>
      state.useRealDelay ? actual.useEnvironmentDisconnectDelay(environmentId) : true,
    useEnvironmentStateHeldFor: (environmentId: EnvironmentId | null, delayMs: number) =>
      state.useRealDelay ? actual.useEnvironmentStateHeldFor(environmentId, delayMs) : true,
  };
});

vi.mock(import("../../state/use-atom-command"), () => ({
  useAtomCommand: (() => async (arg: unknown) =>
    state.onRetry ? state.onRetry(arg) : AsyncResult.success(undefined)) as never,
}));

vi.mock(import("../settings/ConnectionDiagnosisDetails"), () => ({
  ConnectionDiagnosisHeadline: (() => <span>Offline detail</span>) as never,
}));

vi.mock(import("./useAutoBalanceUpdateBanner"), () => ({
  useAutoBalanceUpdateBanner: () => null,
}));

import "~/index.css";

import { act, fakeTimers, render, stubGlobal } from "../../../test/render";
import {
  __resetDesktopPrimaryAuthForTests,
  peekCachedDesktopPrimaryBearerToken,
  readDesktopPrimaryBearerToken,
} from "../../environments/primary/desktopAuth";
import { ENVIRONMENT_RECONNECT_WARNING_GRACE_MS } from "../ChatView.logic";
import type { EnvironmentPresentation } from "../../state/environments";
import { ComposerBannerStack } from "./ComposerBannerStack";
import { useSystemComposerBanners } from "./useSystemComposerBanners";

function useBannerTestState(options?: { readonly useRealDelay?: boolean }): Disposable {
  state.onRetry = null;
  state.useRealDelay = options?.useRealDelay ?? false;
  return {
    [Symbol.dispose]() {
      state.onRetry = null;
      state.useRealDelay = false;
      __resetDesktopPrimaryAuthForTests();
    },
  };
}

function makeEnvironment(
  phase: EnvironmentConnectionPresentation["phase"],
  options?: { readonly targetTag?: "RemoteConnectionTarget" | "PrimaryConnectionTarget" },
): EnvironmentPresentation {
  return {
    environmentId: EnvironmentId.make("env-remote"),
    label: "Box",
    entry: {
      enabled: true,
      target: { _tag: options?.targetTag ?? "RemoteConnectionTarget" },
    },
    connection: { phase, awaitingApproval: false, error: null },
  } as unknown as EnvironmentPresentation;
}

function Harness({
  phase,
  targetTag,
}: {
  readonly phase: EnvironmentConnectionPresentation["phase"];
  readonly targetTag?: "RemoteConnectionTarget" | "PrimaryConnectionTarget";
}) {
  const environment = makeEnvironment(phase, targetTag ? { targetTag } : undefined);
  const items = useSystemComposerBanners({
    activeEnvironment: environment,
    activeEnvironmentUnavailable: true,
    activeEnvironmentUnavailableState: {
      environmentId: environment.environmentId,
      label: environment.label,
      connection: environment.connection,
    },
    autoUpdateEnvironments: [],
  });
  return (
    <div data-testid="banner-frame" style={{ width: 480 }}>
      <ComposerBannerStack items={items} />
    </div>
  );
}

it("keeps reconnect button width and adjacent button position stable across loading and connecting phases", async () => {
  using _state = useBannerTestState();
  let resolveRetry!: (value: unknown) => void;
  const retrySpy = vi.fn(
    () =>
      new Promise((resolve) => {
        resolveRetry = resolve;
      }),
  );
  state.onRetry = retrySpy;

  await using screen = await render(<Harness phase="error" />);

  const frame = screen.getByTestId("banner-frame").element();
  const reconnectButton = page.getByRole("button", { name: "Reconnect" });
  const disconnectButton = page.getByRole("button", { name: "Disconnect server" });
  await expect.element(reconnectButton).toBeEnabled();
  await expect.element(disconnectButton).toBeVisible();

  const measure = (actionButton: Element) => {
    const frameRect = frame.getBoundingClientRect();
    const actionRect = actionButton.getBoundingClientRect();
    const disconnectRect = disconnectButton.element().getBoundingClientRect();
    return {
      actionLeft: Math.round(actionRect.left - frameRect.left),
      actionWidth: Math.round(actionRect.width),
      disconnectLeft: Math.round(disconnectRect.left - frameRect.left),
      disconnectTop: Math.round(disconnectRect.top - frameRect.top),
    };
  };

  // The visible banner aligns text on the font baseline. Compare the same
  // loaded fonts across phases rather than measuring a fallback font first.
  await document.fonts.ready;
  const initialMetrics = measure(reconnectButton.element());

  await reconnectButton.click();
  await expect.element(reconnectButton).toBeDisabled();
  await expect.element(reconnectButton).toHaveAttribute("aria-busy", "true");
  expect(retrySpy).toHaveBeenCalledTimes(1);

  expect(measure(reconnectButton.element())).toEqual(initialMetrics);

  await screen.rerender(<Harness phase="connecting" />);
  const connectingButton = page.getByRole("button", { name: "Retry now" });
  await expect.element(connectingButton).toBeDisabled();
  expect(measure(connectingButton.element())).toEqual(initialMetrics);

  await act(async () => {
    resolveRetry(AsyncResult.success(undefined));
    await Promise.resolve();
  });
  await screen.rerender(<Harness phase="reconnecting" />);
  const retryNowButton = page.getByRole("button", { name: "Retry now" });
  await expect.element(retryNowButton).toBeEnabled();
  expect(measure(retryNowButton.element())).toEqual(initialMetrics);
});

it("suppresses the reconnecting banner during a fresh grace window after onNativeResume", async () => {
  using _state = useBannerTestState({ useRealDelay: true });
  const resumeListeners = new Set<(reason: "suspend" | "power") => void>();
  using _desktop = stubGlobal("desktopBridge", {
    onNativeResume: (listener: (reason: "suspend" | "power") => void) => {
      resumeListeners.add(listener);
      return () => resumeListeners.delete(listener);
    },
  } as unknown as DesktopBridge);

  using _timers = fakeTimers();
  await using screen = await render(<Harness phase="reconnecting" />);

  await expect.element(page.getByText("Box is reconnecting")).not.toBeInTheDocument();
  await act(() => vi.advanceTimersByTime(ENVIRONMENT_RECONNECT_WARNING_GRACE_MS));
  await expect.element(page.getByText("Box is reconnecting")).toBeVisible();

  await act(() => {
    for (const l of resumeListeners) l("suspend");
  });
  await expect.element(page.getByText("Box is reconnecting")).not.toBeInTheDocument();

  await act(() => vi.advanceTimersByTime(ENVIRONMENT_RECONNECT_WARNING_GRACE_MS - 1));
  await expect.element(page.getByText("Box is reconnecting")).not.toBeInTheDocument();
  await act(() => vi.advanceTimersByTime(3000 - ENVIRONMENT_RECONNECT_WARNING_GRACE_MS));
  await expect.element(page.getByText("Box is reconnecting")).not.toBeInTheDocument();
  await act(() => vi.advanceTimersByTime(1));
  await expect.element(page.getByText("Box is reconnecting")).toBeVisible();

  // After the full three seconds real errors are actionable again.
  await screen.rerender(<Harness phase="error" />);
  await expect.element(page.getByText("Box is offline")).toBeVisible();
});

it("invalidates cached desktop primary bearer token when manually reconnecting primary", async () => {
  using _state = useBannerTestState();
  using _desktop = stubGlobal("desktopBridge", {
    getLocalEnvironmentBearerToken: async () => "cached-primary-token",
  } as unknown as DesktopBridge);
  await readDesktopPrimaryBearerToken();
  expect(peekCachedDesktopPrimaryBearerToken()).toBe("cached-primary-token");

  const retrySpy = vi.fn(async () => AsyncResult.success(undefined));
  state.onRetry = retrySpy;

  await using _screen = await render(<Harness phase="error" targetTag="PrimaryConnectionTarget" />);
  await page.getByRole("button", { name: "Reconnect" }).click();

  expect(peekCachedDesktopPrimaryBearerToken()).toBeNull();
  expect(retrySpy).toHaveBeenCalledTimes(1);
});

it("hides an already offline banner for three seconds after BFCache restoration", async () => {
  using _state = useBannerTestState({ useRealDelay: true });
  using _timers = fakeTimers();
  await using _screen = await render(<Harness phase="error" />);
  const banner = page.getByText("Box is offline");
  await expect.element(banner).toBeVisible();
  await act(() => window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true })));
  await expect.element(banner).not.toBeInTheDocument();
  await act(() => vi.advanceTimersByTime(2999));
  await expect.element(banner).not.toBeInTheDocument();
  await act(() => vi.advanceTimersByTime(1));
  await expect.element(banner).toBeVisible();
});
