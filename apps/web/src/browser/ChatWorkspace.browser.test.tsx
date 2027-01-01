import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";
import { DEFAULT_CLIENT_SETTINGS } from "@coop-code/contracts/settings";
import { act, fakeTimers, render, stubGlobal } from "../../test/render";
import "../index.css";
import { DualWorkspace, ModeSwitch } from "./ChatWorkspace";
import { closeAllChatTabs } from "./chatStorage";
import { registerCommands } from "../shortcuts/dispatcher";
import {
  __resetClientSettingsPersistenceForTests,
  __setClientSettingsForTests,
  getClientSettings,
} from "../hooks/useSettings";

it("keeps the selected guest and restores an expired background page", async () => {
  const setChatWorkspace = vi.fn();
  const zoomChatTab = vi.fn();
  const zoomListeners = new Set<(guestId: number, level: number) => void>();
  const popupListeners = new Set<(open: boolean) => void>();
  using _desktop = stubGlobal("desktopBridge", {
    getClientPlatform: () => "win32",
    setChatWorkspace,
    zoomChatTab,
    onChatPopupChanged: (listener: (open: boolean) => void) => {
      popupListeners.add(listener);
      return () => popupListeners.delete(listener);
    },
    onChatZoomChanged: (listener: (guestId: number, level: number) => void) => {
      zoomListeners.add(listener);
      return () => zoomListeners.delete(listener);
    },
  });
  const key = "coop.chat.tabs.v1";
  const previous = localStorage.getItem(key);
  using _storage = {
    [Symbol.dispose]() {
      if (previous === null) localStorage.removeItem(key);
      else localStorage.setItem(key, previous);
    },
  };
  localStorage.setItem(
    key,
    JSON.stringify([
      { id: "a", name: "First", url: "https://first.invalid/" },
      { id: "b", name: "Second", url: "https://second.invalid/" },
    ]),
  );
  await using screen = await render(
    <DualWorkspace>
      <ModeSwitch />
    </DualWorkspace>,
    {
      // The workspace switch is independent of app routes.
      router: false,
    },
  );
  const guests = () => Array.from(document.querySelectorAll("webview"));
  expect(guests()).toHaveLength(0);
  await screen.getByRole("button", { name: "Chat", exact: true }).click();
  expect(guests()).toHaveLength(1);
  expect(setChatWorkspace).toHaveBeenLastCalledWith(true, null, true);
  const first = guests()[0]!;
  Object.assign(first, {
    getURL: () => "https://first.invalid/research",
    getWebContentsId: () => 101,
    canGoBack: () => true,
    canGoForward: () => false,
  });
  using _timers = fakeTimers();
  await act(() => first.dispatchEvent(new Event("dom-ready")));
  expect(first.getAttribute("src")).toBe("https://first.invalid/");
  expect(setChatWorkspace).toHaveBeenLastCalledWith(true, 101, true);
  setChatWorkspace.mockClear();
  await screen.getByRole("button", { name: "First", exact: true }).click();
  expect(setChatWorkspace).toHaveBeenLastCalledWith(true, 101, true);
  using warning = vi.spyOn(console, "warn").mockImplementation(() => {});
  await act(() =>
    first.dispatchEvent(
      Object.assign(new Event("did-fail-load"), {
        isMainFrame: true,
        errorCode: -105,
        errorDescription: "ERR_NAME_NOT_RESOLVED",
      }),
    ),
  );
  await expect.element(screen.getByText("The page could not be loaded.")).toBeVisible();
  await expect.element(screen.getByText("ERR_NAME_NOT_RESOLVED")).not.toBeInTheDocument();
  expect(warning).toHaveBeenCalledWith(
    "Chat page navigation failed",
    -105,
    "ERR_NAME_NOT_RESOLVED",
  );
  await act(() => first.dispatchEvent(new Event("did-start-loading")));
  await act(() => zoomListeners.forEach((listener) => listener(101, 0.5)));
  await expect
    .element(screen.getByRole("button", { name: "Zoom", exact: true }))
    .toHaveTextContent("110%");
  await act(() => vi.advanceTimersByTime(300));
  expect(JSON.parse(localStorage.getItem(key)!)[0].url).toBe("https://first.invalid/research");
  expect(JSON.parse(localStorage.getItem(key)!)[0].zoomLevel).toBe(0.5);
  await screen.getByRole("button", { name: "Second", exact: true }).click();
  const second = guests()[1]!;
  expect(setChatWorkspace).toHaveBeenLastCalledWith(true, null, true);
  Object.assign(second, {
    getURL: () => "https://second.invalid/",
    getWebContentsId: () => 102,
    canGoBack: () => false,
    canGoForward: () => false,
  });
  await act(() => second.dispatchEvent(new Event("dom-ready")));
  await act(() => first.dispatchEvent(new Event("dom-ready")));
  expect(setChatWorkspace).toHaveBeenLastCalledWith(true, 102, true);
  await screen.getByRole("button", { name: "Code", exact: true }).click();
  expect(setChatWorkspace).toHaveBeenLastCalledWith(false, null);
  await act(() => vi.advanceTimersByTime(60_000));
  await screen.getByRole("button", { name: "Chat", exact: true }).click();
  expect(setChatWorkspace).toHaveBeenLastCalledWith(true, 102, true);
  expect(guests()).toContain(second);
  await act(() => popupListeners.forEach((listener) => listener(true)));
  await screen.getByRole("button", { name: "Code", exact: true }).click();
  await act(() => vi.advanceTimersByTime(5 * 60_000));
  expect(guests()).toContain(second);
  await act(() => popupListeners.forEach((listener) => listener(false)));
  await act(() => vi.advanceTimersByTime(5 * 60_000));
  expect(guests()).toHaveLength(0);
  await screen.getByRole("button", { name: "Chat", exact: true }).click();
  expect(guests()).toHaveLength(1);
  expect(guests()[0]?.getAttribute("src")).toBe("https://second.invalid/");
  await screen.getByRole("button", { name: "First", exact: true }).click();
  expect(setChatWorkspace).toHaveBeenLastCalledWith(true, null, true);
  const restored = guests()[0]!;
  expect(restored.getAttribute("src")).toBe("https://first.invalid/research");
  const setZoomLevel = vi.fn();
  Object.assign(restored, {
    getURL: () => "https://first.invalid/research",
    getWebContentsId: () => 103,
    canGoBack: () => false,
    canGoForward: () => false,
    setZoomLevel,
  });
  await act(() => restored.dispatchEvent(new Event("dom-ready")));
  expect(setZoomLevel).toHaveBeenCalledWith(0.5);
  await screen.getByRole("button", { name: "Zoom", exact: true }).click();
  await screen.getByRole("button", { name: "Zoom in", exact: true }).click();
  expect(zoomChatTab).toHaveBeenCalledWith(103, "in");
  await screen.getByRole("button", { name: "Reset", exact: true }).click();
  expect(zoomChatTab).toHaveBeenLastCalledWith(103, "reset");

  await act(() => restored.dispatchEvent(new Event("render-process-gone")));
  expect(setChatWorkspace).toHaveBeenLastCalledWith(true, null, false);
  await expect.element(screen.getByRole("alert")).toBeVisible();
  await screen.getByRole("button", { name: "Retry", exact: true }).click();
  expect(guests()[0]).not.toBe(restored);
  expect(guests()[0]?.getAttribute("src")).toBe("https://first.invalid/research");
});

it("opens AWS Quick inside the desktop window with existing site preferences", async () => {
  const bookmark = {
    id: "custom-00000000-0000-0000-0000-000000000001",
    name: "Saved research",
    url: "https://saved.test/",
  } as const;
  __setClientSettingsForTests({ ...DEFAULT_CLIENT_SETTINGS, webChat: { customSites: [bookmark] } });
  using _settings = { [Symbol.dispose]: __resetClientSettingsPersistenceForTests };
  const persist = vi.fn(async () => {
    expect(JSON.parse(localStorage.getItem("coop.chat.sites.v3")!)).toContainEqual(bookmark);
  });
  using _desktop = stubGlobal("desktopBridge", {
    getClientPlatform: () => "win32",
    setChatWorkspace: vi.fn(),
    setClientSettings: persist,
  });
  const keys = [
    "coop.chat.sites.v1",
    "coop.chat.sites.v2",
    "coop.chat.sites.v3",
    "coop.chat.tabs.v1",
  ];
  const previous = keys.map((key) => localStorage.getItem(key));
  using _storage = {
    [Symbol.dispose]() {
      keys.forEach((key, i) => {
        const old = previous[i];
        if (old == null) localStorage.removeItem(key);
        else localStorage.setItem(key, old);
      });
    },
  };
  keys.forEach((key) => localStorage.removeItem(key));
  localStorage.setItem(
    "coop.chat.sites.v1",
    JSON.stringify([{ id: "custom", name: "My site", url: "https://example.test/" }]),
  );
  await using screen = await render(
    <DualWorkspace>
      <ModeSwitch />
    </DualWorkspace>,
    {
      // This workspace has no route dependencies.
      router: false,
    },
  );
  await screen.getByRole("button", { name: "Chat", exact: true }).click();
  const rail = screen.getByRole("complementary");
  await expect.element(rail.getByRole("button", { name: "My site", exact: true })).toBeVisible();
  await expect
    .element(rail.getByRole("button", { name: bookmark.name, exact: true }))
    .toBeVisible();
  await vi.waitFor(() =>
    expect(persist).toHaveBeenCalledExactlyOnceWith({
      ...DEFAULT_CLIENT_SETTINGS,
      webChat: { customSites: [] },
    }),
  );
  expect(JSON.parse(localStorage.getItem("coop.chat.sites.v3")!)).toContainEqual({
    id: "custom",
    name: "My site",
    url: "https://example.test/",
  });
  expect(localStorage.getItem("coop.chat.sites.v1")).toBeNull();
  expect(document.querySelectorAll("webview")).toHaveLength(0);
  expect(document.querySelector(".coop-rail")?.textContent).not.toContain("Remote Control");
  const guest = () => document.querySelector('.coop-guest-tab[data-active="true"] webview');
  await rail.getByRole("button", { name: "AWS Quick", exact: true }).click();
  expect(guest()?.getAttribute("src")).toBe(
    "https://profile.aws.amazon.com/#/discovery/quicksight?autologin=true",
  );
  expect(guest()?.getAttribute("partition")).toBe("persist:coop-chat-browser");
});

it("preserves the source bookmarks when local storage is full", async () => {
  const bookmark = {
    id: "custom-00000000-0000-0000-0000-000000000002",
    name: "Offline",
    url: "https://offline.test/",
  } as const;
  __setClientSettingsForTests({ ...DEFAULT_CLIENT_SETTINGS, webChat: { customSites: [bookmark] } });
  using _settings = { [Symbol.dispose]: __resetClientSettingsPersistenceForTests };
  const persist = vi.fn();
  using _desktop = stubGlobal("desktopBridge", {
    getClientPlatform: () => "win32",
    setChatWorkspace: vi.fn(),
    setClientSettings: persist,
  });
  await using screen = await render(
    <DualWorkspace>
      <ModeSwitch />
    </DualWorkspace>,
    {
      // Bookmark migration is triggered by mounting the Chat workspace.
      router: false,
    },
  );
  const write = Storage.prototype.setItem;
  using _full = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
    this: Storage,
    key,
    value,
  ) {
    if (key === "coop.chat.sites.v3") throw new DOMException("full", "QuotaExceededError");
    write.call(this, key, value);
  });
  using warning = vi.spyOn(console, "warn").mockImplementation(() => {});
  await screen.getByRole("button", { name: "Chat", exact: true }).click();
  await vi.waitFor(() =>
    expect(warning).toHaveBeenCalledWith(
      "Could not migrate device Chat bookmarks",
      expect.any(Error),
    ),
  );
  expect(persist).not.toHaveBeenCalled();
  expect(getClientSettings().webChat.customSites).toEqual([bookmark]);
});

it("keeps a background guest sized and preserves a draft address during navigation", async () => {
  const setChatWorkspace = vi.fn();
  using _desktop = stubGlobal("desktopBridge", {
    getClientPlatform: () => "win32",
    setChatWorkspace,
  });
  const key = "coop.chat.tabs.v1";
  const previous = localStorage.getItem(key);
  using _storage = {
    [Symbol.dispose]() {
      if (previous === null) localStorage.removeItem(key);
      else localStorage.setItem(key, previous);
    },
  };
  localStorage.setItem(
    key,
    JSON.stringify([
      { id: "a", name: "First", url: "https://first.invalid/" },
      { id: "b", name: "Second", url: "https://second.invalid/" },
    ]),
  );
  await using screen = await render(
    <DualWorkspace>
      <ModeSwitch />
    </DualWorkspace>,
    {
      // This workspace has no route dependencies.
      router: false,
    },
  );
  await screen.getByRole("button", { name: "Chat", exact: true }).click();
  const first = document.querySelector("webview")!;
  const address = screen.getByRole("textbox", { name: "URL", exact: true });
  const loadURL = vi.fn(async () => {});
  Object.assign(first, {
    getURL: () => "https://first.invalid/loaded",
    getWebContentsId: () => 101,
    canGoBack: () => false,
    canGoForward: () => false,
    loadURL,
  });
  await address.fill("localhost:4173/demo");
  await userEvent.keyboard("{Enter}");
  expect(loadURL).not.toHaveBeenCalled();
  expect(first.getAttribute("src")).toBe("http://localhost:4173/demo");

  await act(() =>
    first.dispatchEvent(
      Object.assign(new Event("did-fail-load"), {
        isMainFrame: true,
        errorCode: -100,
        errorDescription: "ERR_CONNECTION_CLOSED",
      }),
    ),
  );
  await expect
    .element(
      screen
        .getByRole("alert")
        .getByText("The connection was closed before the page loaded.", { exact: true }),
    )
    .toBeVisible();
  await screen.getByRole("button", { name: "Retry", exact: true }).click();
  const retry = document.querySelector("webview")!;
  expect(retry).not.toBe(first);
  expect(retry.getAttribute("src")).toBe("http://localhost:4173/demo");
  Object.assign(retry, {
    getURL: () => "https://first.invalid/loaded",
    getWebContentsId: () => 102,
    canGoBack: () => false,
    canGoForward: () => false,
  });
  await address.fill("https://first.invalid/draft");
  await act(() => {
    retry.dispatchEvent(new Event("dom-ready"));
    retry.dispatchEvent(new Event("did-stop-loading"));
  });
  await expect.element(address).toHaveValue("https://first.invalid/draft");
  expect(setChatWorkspace).toHaveBeenLastCalledWith(true, 102, false);
  expect(document.activeElement).toBe(address.element());

  await screen.getByRole("button", { name: "Second", exact: true }).click();
  const container = retry.closest(".coop-guest-tab")!;
  expect(container.hasAttribute("inert")).toBe(true);
  expect(getComputedStyle(container).display).toBe("flex");
  expect(retry.getBoundingClientRect().width).toBeGreaterThan(0);
  using _timers = fakeTimers();
  await act(() => {
    Object.assign(retry, { getURL: () => "https://first.invalid/pending" });
    retry.dispatchEvent(new Event("did-stop-loading"));
  });
  await act(closeAllChatTabs);
  expect(document.querySelectorAll("webview")).toHaveLength(0);
  using writes = vi.spyOn(Storage.prototype, "setItem");
  await act(() => vi.advanceTimersByTime(5 * 60_000));
  expect(writes.mock.calls.filter(([storageKey]) => storageKey === key)).toEqual([]);
});

it("handles Chat tab shortcuts without dispatching Code commands when the body has focus", async () => {
  using _desktop = stubGlobal("desktopBridge", {
    getClientPlatform: () => "win32",
    setChatWorkspace: vi.fn(),
  });
  const observe = vi.fn();
  const capture = vi.fn();
  const disposeObserve = registerCommands({}, { observe });
  const disposeCapture = registerCommands({}, { onKeyDown: capture, capture: true });
  using _commands = {
    [Symbol.dispose]() {
      disposeObserve();
      disposeCapture();
    },
  };
  await using screen = await render(
    <DualWorkspace>
      <ModeSwitch />
    </DualWorkspace>,
    {
      // The workspace shortcuts do not depend on app routes.
      router: false,
    },
  );
  await screen.getByRole("button", { name: "Chat", exact: true }).click();
  await screen
    .getByRole("complementary")
    .getByRole("button", { name: "AWS Quick", exact: true })
    .click();
  await act(() => {
    (document.activeElement as HTMLElement | null)?.blur();
    document.body.dispatchEvent(
      new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true }),
    );
    document.body.dispatchEvent(
      new KeyboardEvent("keydown", { key: "n", ctrlKey: true, bubbles: true }),
    );
  });
  expect(observe).not.toHaveBeenCalled();
  expect(capture).not.toHaveBeenCalled();
  await act(() => {
    document.body.dispatchEvent(
      new KeyboardEvent("keydown", { key: "w", ctrlKey: true, metaKey: true, bubbles: true }),
    );
  });
  expect(document.querySelector("webview")).not.toBeNull();
  await userEvent.keyboard("{Control>}w{/Control}");
  await expect.element(screen.getByRole("heading", { name: "Open an AI site" })).toBeVisible();
});
