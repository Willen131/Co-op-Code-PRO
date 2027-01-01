import {
  BUILT_IN_BROWSER_PROFILES,
  DEFAULT_BROWSER_PROFILE_ID,
  DEFAULT_PREVIEW_APPEARANCE,
  DEFAULT_PREVIEW_ZOOM_FACTOR,
  EnvironmentId,
  FILL_PREVIEW_VIEWPORT,
  ThreadId,
} from "@coop-code/contracts";
import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { type ComponentProps } from "react";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { act, render } from "../../../test/render";

import type { PreviewableServer } from "./useDiscoveredLocalServers";

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(async (_tabId: string, _url: string): Promise<void> => undefined),
  rememberPreviewUrl: vi.fn(),
  readPreparedConnection: vi.fn(() => ({ httpBaseUrl: "http://172.25.85.75:3773" })),
  readEnvironmentScope: vi.fn((_environmentId?: unknown, _scope?: unknown) => true),
  setAnnotationSendEnabled: vi.fn(async (_tabId: string, _enabled: boolean): Promise<void> => {}),
  cancelPickElement: vi.fn(async (_tabId: string) => undefined),
  openPictureInPicture: vi.fn(async (_tabId: string): Promise<void> => undefined),
  closePictureInPicture: vi.fn(async (_tabId: string): Promise<void> => undefined),
  pickElement: vi.fn(),
  remotePickElement: vi.fn(),
  remoteCancelPickElement: vi.fn(async (_target: unknown) => undefined),
  addPreviewAnnotation: vi.fn(),
  addImage: vi.fn(),
  pictureInPicture: false,
  showEmptyState: false,
  idleServerTab: false,
  idleDesktopTab: false,
  idleDesktopOverlay: false,
  loading: false,
  nativeServerTab: false,
  streamedServerTab: false,
  serverUrl: "http://example.com/",
  serverEpoch: null as string | null,
  servers: [] as PreviewableServer[],
  recordingTabIds: new Set<string>(),
  recordingRuntimeTabId: null as string | null,
  recordVisitForThread: vi.fn(),
}));

const STUB_BROWSER_DEFAULTS = {
  viewport: FILL_PREVIEW_VIEWPORT,
  zoomFactor: DEFAULT_PREVIEW_ZOOM_FACTOR,
  appearance: DEFAULT_PREVIEW_APPEARANCE,
  autoShowFloatingPreview: true,
  profiles: BUILT_IN_BROWSER_PROFILES,
  profileId: DEFAULT_BROWSER_PROFILE_ID,
};

// The desktop bridge only exists inside Electron; the view reads it once at import.
vi.mock(import("./previewBridge"), async (original) => ({
  ...(await original()),
  previewBridge: {
    navigate: mocks.navigate,
    pickElement: mocks.pickElement,
    annotationVoice: { onEvent: () => () => {}, update: async () => {} },
    setAnnotationSendEnabled: mocks.setAnnotationSendEnabled,
    cancelPickElement: mocks.cancelPickElement,
    refresh: vi.fn(async () => undefined),
    goBack: vi.fn(async () => undefined),
    goForward: vi.fn(async () => undefined),
    hardReload: vi.fn(async () => undefined),
    openDevTools: vi.fn(async () => undefined),
    setColorScheme: vi.fn(async () => undefined),
    zoomIn: vi.fn(async () => undefined),
    zoomOut: vi.fn(async () => undefined),
    resetZoom: vi.fn(async () => undefined),
    clearCookies: vi.fn(async () => undefined),
    clearCache: vi.fn(async () => undefined),
    pictureInPicture: {
      open: mocks.openPictureInPicture,
      close: mocks.closePictureInPicture,
    },
    findInPage: vi.fn(async () => undefined),
    stopFindInPage: vi.fn(async () => undefined),
    onFindResult: vi.fn(() => () => undefined),
  } as never,
}));
vi.mock(import("~/browserHistoryStore"), async (original) => ({
  ...(await original()),
  recordVisitForThread: mocks.recordVisitForThread,
}));
vi.mock(import("~/state/session"), async (original) => ({
  ...(await original()),
  readPreparedConnection: mocks.readPreparedConnection as never,
  readEnvironmentScope: mocks.readEnvironmentScope,
  useEnvironmentScope: mocks.readEnvironmentScope,
}));
vi.mock(import("~/browser/browserDefaults"), async (original) => ({
  ...(await original()),
  useBrowserDefaults: () => STUB_BROWSER_DEFAULTS,
  getBrowserDefaults: () => STUB_BROWSER_DEFAULTS,
}));
vi.mock(import("~/previewStateStore"), async (original) => ({
  ...(await original()),
  rememberPreviewUrl: mocks.rememberPreviewUrl,
  useThreadPreviewState: (() => ({
    activeTabId: "tab-1",
    serverEpoch: mocks.serverEpoch,
    desktopByTabId: {
      "tab-1": {
        hasWebContents: true,
        navStatus: mocks.idleDesktopOverlay
          ? { _tag: "Idle" }
          : { _tag: "Success", url: "http://example.com/", title: "Example" },
        canGoBack: false,
        canGoForward: false,
        loading: mocks.loading,
        zoomFactor: 1,
        pictureInPicture: mocks.pictureInPicture,
        colorScheme: "system",
        audioMuted: false,
        audible: false,
        controller: "none",
      },
    },
    recentlySeenUrls: [],
    sessions: mocks.showEmptyState
      ? {}
      : mocks.idleServerTab || mocks.idleDesktopTab
        ? {
            "tab-1": {
              threadId: "thread-1",
              tabId: "tab-1",
              runtime: mocks.idleDesktopTab ? "desktop" : "server",
              navStatus: { _tag: "Idle" },
              canGoBack: false,
              canGoForward: false,
              updatedAt: "2026-07-13T00:00:00.000Z",
            },
          }
        : {
            "tab-1": {
              threadId: "thread-1",
              tabId: "tab-1",
              runtime: mocks.nativeServerTab || mocks.streamedServerTab ? "server" : "desktop",
              navStatus: { _tag: "Success", url: mocks.serverUrl, title: "Example" },
              canGoBack: false,
              canGoForward: false,
              updatedAt: "2026-07-13T00:00:00.000Z",
            },
          },
  })) as never,
}));
vi.mock(import("~/state/environments"), async (original) => ({
  ...(await original()),
  useEnvironment: (() => ({ label: "WSL" })) as never,
  useEnvironmentHttpBaseUrl: () => "http://172.25.85.75:3773",
  usePrimaryEnvironmentId: () => null,
}));
vi.mock(import("~/browser/browserRecording"), async (original) => ({
  ...(await original()),
  findActiveBrowserRecordingRuntimeTabId: () => mocks.recordingRuntimeTabId,
  useActiveBrowserRecordingTabIds: () => mocks.recordingTabIds,
}));
vi.mock(import("./useDiscoveredLocalServers"), async (original) => ({
  ...(await original()),
  useDiscoveredLocalServers: () => mocks.servers,
}));
vi.mock(import("./usePreviewSession"), async (original) => ({
  ...(await original()),
  usePreviewSession: () => {},
}));

vi.mock(import("~/browser/previewRuntime"), async (original) => ({
  ...(await original()),
  useRendersServerTabNatively: () => mocks.nativeServerTab,
}));

class RemotePickTestError extends Schema.TaggedError<RemotePickTestError>()("RemotePickTestError", {
  message: Schema.String,
}) {}

vi.mock(import("~/state/preview"), async (original) => {
  const mod = await original();
  return {
    ...mod,
    previewEnvironment: {
      ...mod.previewEnvironment,
      pickElement: {
        ...mod.previewEnvironment.pickElement,
        run: (_registry: unknown, target: unknown) =>
          Effect.tryPromise({
            try: () => mocks.remotePickElement(target),
            catch: (error) =>
              new RemotePickTestError({
                message: error instanceof Error ? error.message : String(error),
              }),
          }),
      },
      cancelPickElement: {
        ...mod.previewEnvironment.cancelPickElement,
        run: (_registry: unknown, target: unknown) =>
          Effect.tryPromise({
            try: () => mocks.remoteCancelPickElement(target),
            catch: (error) =>
              new RemotePickTestError({
                message: error instanceof Error ? error.message : String(error),
              }),
          }),
      },
    } as never,
  };
});
vi.mock(import("~/browser/browserViewportActions"), { spy: true });
// The real surface opens a preview stream to the server; only its box matters here.
vi.mock(import("~/browser/ServerBrowserSurface"), async (original) => ({
  ...(await original()),
  ServerBrowserSurface: ((props: { className?: string }) => (
    <div data-testid="server-browser-surface" className={props.className} />
  )) as never,
}));

import { DEFAULT_RESOLVED_KEYBINDINGS } from "@coop-code/shared/keybindings";
import { useComposerDraftStore } from "~/composerDraftStore";
import { useDictationShortcut } from "~/speech/useDictationShortcut";
import { commitBrowserViewportChange } from "~/browser/browserViewportActions";
import { resolveResponsiveBrowserViewportSize } from "~/browser/browserViewportLayout";
import { useBrowserPointerStore } from "~/browser/browserPointerStore";
import { previewRuntimeTabId } from "~/browser/previewRuntimeTabId";
import { usePreviewMiniPlayerStore } from "~/previewMiniPlayerStore";
import { resetPreviewStateForTests } from "~/previewStateStore";
import { dispatchPreviewAction } from "./previewActionBus";
import { PreviewView } from "./PreviewView";
import { ToastProvider } from "~/components/ui/toast";

const TEST_THREAD_REF = {
  environmentId: EnvironmentId.make("environment-1"),
  threadId: ThreadId.make("thread-1"),
} as const;
const TEST_RUNTIME_TAB_ID = previewRuntimeTabId(TEST_THREAD_REF, null, "tab-1");

function view(onSendAnnotation?: ComponentProps<typeof PreviewView>["onSendAnnotation"]) {
  return (
    <PreviewView
      threadRef={TEST_THREAD_REF}
      tabId="tab-1"
      visible
      {...(onSendAnnotation ? { onSendAnnotation } : {})}
    />
  );
}

function annotation(id: string, screenshot: unknown = null) {
  return {
    id,
    pageUrl: "https://example.com/dashboard",
    pageTitle: "Dashboard",
    comment: "Tighten this spacing",
    elements: [],
    regions: [],
    strokes: [],
    styleChanges: [],
    screenshot,
    createdAt: "2026-07-27T00:00:00.000Z",
  };
}

// The mocked modules and stores are shared by the whole file, so every test starts by
// resetting them.
function setup() {
  vi.clearAllMocks();
  mocks.readEnvironmentScope.mockReset().mockReturnValue(true);
  mocks.setAnnotationSendEnabled.mockReset().mockResolvedValue(undefined);
  mocks.pickElement.mockReset();
  mocks.remotePickElement.mockReset();
  mocks.remoteCancelPickElement.mockReset().mockResolvedValue(undefined);
  resetPreviewStateForTests();
  mocks.pictureInPicture = false;
  mocks.showEmptyState = false;
  mocks.idleServerTab = false;
  mocks.idleDesktopTab = false;
  mocks.idleDesktopOverlay = false;
  mocks.loading = false;
  mocks.nativeServerTab = false;
  mocks.streamedServerTab = false;
  mocks.serverUrl = "http://example.com/";
  mocks.serverEpoch = null;
  mocks.servers = [];
  mocks.recordingTabIds = new Set();
  mocks.recordingRuntimeTabId = null;
  useComposerDraftStore.setState({
    addPreviewAnnotation: mocks.addPreviewAnnotation,
    addImage: mocks.addImage,
  });
  usePreviewMiniPlayerStore.setState({ byThreadKey: {} });
  useBrowserPointerStore.setState({ byTabId: {} });
}

describe("PreviewView", () => {
  it.each(["mailto:alice@example.com", "http://"])(
    "reports rejected address %s without navigating or recording it",
    async (address) => {
      setup();
      await using _screen = await render(<ToastProvider timeout={0}>{view()}</ToastProvider>);
      const input = page.getByPlaceholder("Search or enter URL");
      await input.fill(address);
      await userEvent.keyboard("{Enter}");

      await expect.element(page.getByText("Could not open this address")).toBeVisible();
      await expect.element(page.getByText("Enter an http or https URL.")).toBeVisible();
      expect(mocks.navigate).not.toHaveBeenCalled();
      expect(mocks.recordVisitForThread).not.toHaveBeenCalled();
      await userEvent.click(page.getByRole("button", { name: "Dismiss notification" }));
    },
  );

  it("shows a desktop navigation before its backend status echo arrives", async () => {
    setup();
    mocks.idleDesktopTab = true;
    await using _screen = await render(view());
    await expect
      .element(page.getByPlaceholder("Search or enter URL"))
      .toHaveValue("http://example.com/");
    await expect.element(page.getByText("No preview yet")).not.toBeInTheDocument();
    await expect.element(page.getByRole("button", { name: "Annotate preview" })).toBeVisible();
  });

  it("keeps the server navigation while the new desktop tab is still idle", async () => {
    setup();
    mocks.idleDesktopOverlay = true;
    await using _screen = await render(view());
    await expect
      .element(page.getByPlaceholder("Search or enter URL"))
      .toHaveValue("http://example.com/");
    await expect.element(page.getByText("No preview yet")).not.toBeInTheDocument();
  });

  it("keeps the address in the bar when Enter commits an IME composition", async () => {
    setup();
    await using _screen = await render(view());
    const input = page.getByPlaceholder("Search or enter URL");
    await input.fill("https://example.com/pinyin");

    const enter = new KeyboardEvent("keydown", {
      key: "Enter",
      code: "Enter",
      isComposing: true,
      bubbles: true,
      cancelable: true,
    });
    Object.defineProperty(enter, "keyCode", { value: 229 });
    await act(() => {
      input.element().dispatchEvent(enter);
    });

    await expect.element(input).toHaveFocus();
    await expect.element(input).toHaveValue("https://example.com/pinyin");
    expect(mocks.navigate).not.toHaveBeenCalled();
    expect(enter.defaultPrevented).toBe(true);
  });

  it("retains the annotation locally when its own environment loses access during capture", async () => {
    setup();
    const picked = annotation("annotation-revoked");
    const onSendAnnotation = vi.fn();
    let submitPick: (() => void) | undefined;
    mocks.pickElement.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          submitPick = () => resolve({ annotation: picked, submission: "send" });
        }),
    );
    await using screen = await render(view(onSendAnnotation));
    await userEvent.click(page.getByRole("button", { name: "Annotate preview" }));
    await vi.waitFor(() => expect(submitPick).toBeDefined());
    expect(mocks.setAnnotationSendEnabled).toHaveBeenLastCalledWith(TEST_RUNTIME_TAB_ID, true);

    mocks.readEnvironmentScope.mockImplementation(
      (environmentId?: unknown) => environmentId !== TEST_THREAD_REF.environmentId,
    );
    await screen.rerender(view(onSendAnnotation));
    expect(mocks.setAnnotationSendEnabled).toHaveBeenLastCalledWith(TEST_RUNTIME_TAB_ID, false);
    await act(async () => submitPick!());
    await vi.waitFor(() =>
      expect(mocks.addPreviewAnnotation).toHaveBeenCalledWith(TEST_THREAD_REF, picked),
    );
    expect(onSendAnnotation).not.toHaveBeenCalled();

    mocks.readEnvironmentScope.mockReturnValue(true);
    mocks.pickElement.mockResolvedValue({ annotation: picked, submission: "send" });
    await screen.rerender(view(onSendAnnotation));
    await userEvent.click(page.getByRole("button", { name: "Annotate preview" }));
    await vi.waitFor(() => expect(onSendAnnotation).toHaveBeenCalledWith(picked, null));
    expect(mocks.setAnnotationSendEnabled).toHaveBeenLastCalledWith(TEST_RUNTIME_TAB_ID, true);
  });

  it("still sends annotation text when the picked element's crop is malformed", async () => {
    setup();
    const picked = annotation("annotation-2", {
      dataUrl: "data:image/png;base64,%%%",
      width: 10,
      height: 10,
      cropRect: { x: 0, y: 0, width: 10, height: 10 },
    });
    const onSendAnnotation = vi.fn();
    mocks.pickElement.mockResolvedValue({ annotation: picked, submission: "send" });
    await using _screen = await render(view(onSendAnnotation));
    await userEvent.click(page.getByRole("button", { name: "Annotate preview" }));

    const sent = { ...picked, screenshot: null };
    await vi.waitFor(() => expect(onSendAnnotation).toHaveBeenCalledWith(sent, null));
    expect(mocks.addPreviewAnnotation).toHaveBeenCalledWith(TEST_THREAD_REF, sent);
    expect(mocks.addImage).not.toHaveBeenCalled();
  });

  it("lets the pointer reach a local server card above an idle server-rendered tab", async () => {
    setup();
    mocks.idleServerTab = true;
    mocks.servers = [
      {
        host: "localhost",
        port: 8081,
        url: "http://localhost:8081/",
        requestedUrl: "http://localhost:8081/",
        processName: "python3",
        pid: 4242,
        terminal: null,
        source: "scanner",
      },
    ];
    await using _screen = await render(<ToastProvider timeout={0}>{view()}</ToastProvider>);
    const card = page.getByRole("button", { name: /localhost:8081/ });
    await expect.element(card).toBeVisible();

    const rect = card.element().getBoundingClientRect();
    const hit = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
    expect(card.element().contains(hit)).toBe(true);
  });

  it("sizes the first device viewport of a streamed tab to its panel", async () => {
    setup();
    mocks.streamedServerTab = true;
    await using _screen = await render(<ToastProvider timeout={0}>{view()}</ToastProvider>);
    const surface = page.getByTestId("server-browser-surface");
    await expect.element(surface).toBeInTheDocument();
    const rect = surface.element().getBoundingClientRect();

    await userEvent.click(page.getByRole("button", { name: "Preview menu" }));
    await userEvent.click(page.getByRole("menuitem", { name: "Show device toolbar" }));

    expect(commitBrowserViewportChange).toHaveBeenCalledWith(expect.anything(), {
      _tag: "freeform",
      ...resolveResponsiveBrowserViewportSize(rect, 1),
    });
  });

  it("focuses and selects the address from forwarded desktop actions only while visible", async () => {
    setup();
    using stack = new DisposableStack();
    const previousBridge = window.desktopBridge;
    stack.defer(() => {
      if (previousBridge) window.desktopBridge = previousBridge;
      else delete window.desktopBridge;
    });
    const listeners = new Set<(action: string) => void>();
    window.desktopBridge = {
      getWindowZoomFactor: () => 1,
      onMenuAction: (listener: (action: string) => void) => {
        listeners.add(listener);
        return () => {
          listeners.delete(listener);
        };
      },
    } as NonNullable<typeof window.desktopBridge>;
    await using screen = await render(view());
    const address = page.getByRole("textbox");
    const input = address.element() as HTMLInputElement;
    const forward = () =>
      act(() => {
        listeners.forEach((listener) => listener("preview.focusUrl"));
      });

    await forward();
    await expect.element(address).toHaveFocus();
    expect(input.selectionStart).toBe(0);
    expect(input.selectionEnd).toBe(input.value.length);
    await act(() => input.blur());
    await forward();
    await expect.element(address).toHaveFocus();

    await act(() => input.blur());
    await screen.rerender(
      <PreviewView threadRef={TEST_THREAD_REF} tabId="tab-1" visible={false} />,
    );
    await forward();
    await expect.element(address).not.toHaveFocus();
    expect(listeners.size).toBe(0);
  });

  it("focuses the address bar each time the focus-url shortcut fires", async () => {
    setup();
    await using _screen = await render(view());
    const address = page.getByRole("textbox");

    await act(() => dispatchPreviewAction("focus-url"));
    await expect.element(address).toHaveFocus();

    (address.element() as HTMLInputElement).blur();
    await expect.element(address).not.toHaveFocus();
    await act(() => dispatchPreviewAction("focus-url"));
    await expect.element(address).toHaveFocus();
  });

  it("does not reopen find when the user returns to a tab they left with find open", async () => {
    setup();
    const tabView = (tabId: string) => (
      <PreviewView threadRef={TEST_THREAD_REF} tabId={tabId} visible />
    );
    await using screen = await render(tabView("tab-1"));
    const findBar = page.getByRole("search", { name: "Find in page" });

    await act(() => dispatchPreviewAction("find"));
    await expect.element(findBar).toBeInTheDocument();

    await screen.rerender(tabView("tab-2"));
    await expect.element(findBar).not.toBeInTheDocument();
    await screen.rerender(tabView("tab-1"));
    await expect.element(findBar).not.toBeInTheDocument();
  });

  it("attaches includeDiagnostics to desktop picks only when diagnostic mode is enabled", async () => {
    setup();
    const picked = annotation("annotation-diag");
    const onSendAnnotation = vi.fn();
    mocks.pickElement.mockResolvedValue({ annotation: picked, submission: "send" });
    await using _screen = await render(view(onSendAnnotation));

    await userEvent.click(page.getByRole("button", { name: "Enable diagnostic mode" }));
    await expect
      .element(page.getByRole("button", { name: "Disable diagnostic mode" }))
      .toHaveAttribute("aria-pressed", "true");
    await userEvent.click(page.getByRole("button", { name: "Annotate preview" }));

    const expected = { ...picked, includeDiagnostics: true };
    await vi.waitFor(() => expect(onSendAnnotation).toHaveBeenCalledWith(expected, null));
    expect(mocks.addPreviewAnnotation).toHaveBeenCalledWith(TEST_THREAD_REF, expected);
  });

  it("supports remote server-tab element picking with voice note fusion and diagnostics", async () => {
    setup();
    mocks.streamedServerTab = true;
    const picked = { ...annotation("annotation-remote"), comment: "" };
    const onSendAnnotation = vi.fn();
    let resolveRemotePick: ((value: unknown) => void) | undefined;
    mocks.remotePickElement.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveRemotePick = resolve;
        }),
    );
    await using _screen = await render(
      <ToastProvider timeout={0}>{view(onSendAnnotation)}</ToastProvider>,
    );

    await userEvent.click(page.getByRole("button", { name: "Annotate preview" }));
    await vi.waitFor(() => expect(resolveRemotePick).toBeDefined());
    expect(mocks.remotePickElement).toHaveBeenCalledWith({
      environmentId: TEST_THREAD_REF.environmentId,
      input: { threadId: TEST_THREAD_REF.threadId, tabId: "tab-1" },
    });

    const bar = page.getByRole("region", { name: "Remote element picker" });
    await expect.element(bar).toBeVisible();
    await bar
      .getByRole("textbox", { name: "Annotation voice note" })
      .fill("Fix broken checkout button");
    await bar.getByRole("button", { name: "Enable diagnostic mode" }).click();

    await act(async () => resolveRemotePick!({ annotation: picked, submission: "send" }));
    const expected = {
      ...picked,
      comment: "Fix broken checkout button",
      includeDiagnostics: true,
    };
    await vi.waitFor(() => expect(onSendAnnotation).toHaveBeenCalledWith(expected, null));
    expect(mocks.addPreviewAnnotation).toHaveBeenCalledWith(TEST_THREAD_REF, expected);
    await expect.element(bar).not.toBeInTheDocument();
  });

  it("cancels remote picking via preview.cancelPickElement and reports RPC failures", async () => {
    setup();
    mocks.streamedServerTab = true;
    let resolvePending: ((value: unknown) => void) | undefined;
    mocks.remotePickElement.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolvePending = resolve;
        }),
    );
    await using _screen = await render(<ToastProvider timeout={0}>{view()}</ToastProvider>);

    await userEvent.click(page.getByRole("button", { name: "Annotate preview" }));
    const bar = page.getByRole("region", { name: "Remote element picker" });
    await expect.element(bar).toBeVisible();

    await bar.getByRole("button", { name: "Cancel annotation" }).click();
    expect(mocks.remoteCancelPickElement).toHaveBeenCalledWith({
      environmentId: TEST_THREAD_REF.environmentId,
      input: { threadId: TEST_THREAD_REF.threadId, tabId: "tab-1" },
    });
    await expect.element(bar).not.toBeInTheDocument();
    await act(async () =>
      resolvePending!({ annotation: annotation("late"), submission: "attach" }),
    );
    expect(mocks.addPreviewAnnotation).not.toHaveBeenCalled();

    mocks.remotePickElement.mockRejectedValueOnce(new Error("Remote browser unavailable"));
    await userEvent.click(page.getByRole("button", { name: "Annotate preview" }));
    await expect.element(page.getByText("Could not annotate preview")).toBeVisible();
    await expect.element(page.getByText("Remote browser unavailable")).toBeVisible();
  });

  it("rewrites remote server-tab localhost URLs when opening in the system browser", async () => {
    setup();
    mocks.streamedServerTab = true;
    mocks.serverUrl = "http://localhost:5173/checkout?tab=1";
    using openSpy = vi.spyOn(window, "open").mockReturnValue(null);
    await using _screen = await render(<ToastProvider timeout={0}>{view()}</ToastProvider>);

    const openBtn = page.getByRole("button", { name: "Open in system browser" }).element();
    if (!(openBtn instanceof HTMLButtonElement)) {
      throw new Error("expected Open in system browser button");
    }
    await act(() => openBtn.click());
    await vi.waitFor(() =>
      expect(openSpy).toHaveBeenCalledWith(
        "http://172.25.85.75:5173/checkout?tab=1",
        "_blank",
        "noopener,noreferrer",
      ),
    );
  });

  it("scopes remote pick Escape and dictation shortcut ownership to preview focus", async () => {
    setup();
    mocks.streamedServerTab = true;
    const pendingPick = Promise.withResolvers<unknown>();
    mocks.remotePickElement.mockReturnValueOnce(pendingPick.promise);
    const submissions: string[] = [];
    const composerSpeech = {
      available: true,
      state: { phase: "idle" as const, error: null, errorAction: null },
      start: vi.fn(async () => {}),
      stop: vi.fn(async () => {}),
      cancel: vi.fn(),
    };
    function PeerComposer() {
      useDictationShortcut({
        keybindings: DEFAULT_RESOLVED_KEYBINDINGS,
        speech: composerSpeech,
        disabled: false,
        terminalOpen: false,
        modelPickerOpen: false,
      });
      return <textarea aria-label="Peer composer" />;
    }
    await using _screen = await render(
      <ToastProvider timeout={0}>
        <PeerComposer />
        {view((picked) => {
          submissions.push(picked.id);
        })}
      </ToastProvider>,
    );

    await userEvent.click(page.getByRole("button", { name: "Annotate preview" }));
    const bar = page.getByRole("region", { name: "Remote element picker" });
    await expect.element(bar).toBeVisible();

    const peer = page.getByRole("textbox", { name: "Peer composer" }).element();
    if (!(peer instanceof HTMLTextAreaElement)) throw new Error("expected peer composer");
    await act(() => {
      peer.focus();
      peer.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Escape",
          code: "Escape",
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(mocks.remoteCancelPickElement).not.toHaveBeenCalled();
    await expect.element(bar).toBeVisible();

    await act(() => {
      peer.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "D",
          code: "KeyD",
          ctrlKey: !/Mac/i.test(navigator.platform),
          metaKey: /Mac/i.test(navigator.platform),
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(composerSpeech.start).toHaveBeenCalledOnce();

    const noteInput = bar.getByRole("textbox", { name: "Annotation voice note" }).element();
    if (!(noteInput instanceof HTMLInputElement)) throw new Error("expected note input");
    await act(() => {
      noteInput.focus();
      noteInput.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Escape",
          code: "Escape",
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    await vi.waitFor(() =>
      expect(mocks.remoteCancelPickElement).toHaveBeenCalledWith({
        environmentId: TEST_THREAD_REF.environmentId,
        input: { threadId: TEST_THREAD_REF.threadId, tabId: "tab-1" },
      }),
    );
    await act(async () =>
      pendingPick.resolve({ annotation: annotation("late"), submission: "send" }),
    );
    expect(submissions).toHaveLength(0);
    await expect.element(bar).not.toBeInTheDocument();
  });
});
