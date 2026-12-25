import { CHAT_BROWSER_PARTITION, resolveChatShortcut } from "@coop-code/contracts";
import { useLocalStorage, writeLocalStorageValue } from "../hooks/useLocalStorage";
import { previewBridge } from "../components/preview/previewBridge";
import { BrowserSurfaceSlot } from "./BrowserSurfaceSlot";
import { acquireDesktopTab, navigateDesktopTab, withDesktopTab } from "./desktopTabLifetime";
import { getNativeSurfaceBridge } from "./nativeSurface";
import { ChatSiteDialog } from "./ChatSiteDialog";
import { isWebUrl } from "./webUrl";
import {
  chatTabList,
  EMPTY_CHAT_TABS,
  NEW_CHAT_SITE,
  normalizeChatSiteUrl,
  TAB_STORAGE_KEY,
  useChatSites,
  type ChatSite,
  type ChatTab,
} from "./chatStorage";
import {
  memo,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useState,
  type ComponentProps,
  type FormEvent,
  type ReactNode,
} from "react";
import {
  ArrowLeft,
  ArrowRight,
  Code2,
  ExternalLink,
  Globe,
  MessageCircle,
  Minus,
  Pencil,
  Plus,
  RotateCw,
  X,
  ZoomIn,
} from "lucide-react";
import { useGT, useLocale } from "gt-react";
import { Popover, PopoverPopup, PopoverTrigger } from "../components/ui/popover";
import { useStableCallback } from "../hooks/useStableCallback";
import { randomUUID } from "../lib/utils";
import { registerMenuAction } from "../shortcuts/dispatcher";

import {
  resetWorkspaceMode,
  setChatWorkspaceActive,
  useChatWorkspaceMode,
  useChatWorkspaceVisited,
} from "./workspaceModeStore";
export function ModeSwitch() {
  const gt = useGT();
  const chat = useChatWorkspaceMode();
  if (!window.desktopBridge?.setChatWorkspace) return null;
  return (
    <div className="coop-mode" role="group" aria-label={gt("Chat") + " / " + gt("Code")}>
      <button type="button" aria-pressed={chat} onClick={() => setChatWorkspaceActive(true)}>
        <MessageCircle /> {gt("Chat")}
      </button>
      <button type="button" aria-pressed={!chat} onClick={() => setChatWorkspaceActive(false)}>
        <Code2 /> {gt("Code")}
      </button>
    </div>
  );
}
export function DualWorkspace({ children }: { children: ReactNode }) {
  const chatMode = useChatWorkspaceMode();
  const chatVisited = useChatWorkspaceVisited();
  const available = !!window.desktopBridge?.setChatWorkspace;
  const chat = available && chatMode;
  const visited = available && chatVisited;
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Give native menu commands back to the host after Chat is hidden.
  useLayoutEffect(() => {
    if (!chat) window.desktopBridge?.setChatWorkspace?.(false, null);
  }, [chat]);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Reset app-wide mode when this workspace is unmounted.
  useEffect(
    () => () => {
      resetWorkspaceMode();
      window.desktopBridge?.setChatWorkspace?.(false, null);
    },
    [],
  );
  return (
    <>
      <div
        className={chat ? "coop-code-layer coop-away" : "coop-code-layer"}
        inert={chat}
        aria-hidden={chat || undefined}
      >
        {children}
      </div>
      {visited && (
        <section
          className={chat ? "coop-browser" : "coop-browser coop-away"}
          data-native-chat={getNativeSurfaceBridge() ? "" : undefined}
          inert={!chat}
          aria-hidden={!chat || undefined}
        >
          <ChatBrowser chat={chat} />
        </section>
      )}
    </>
  );
}
interface Guest extends HTMLElement {
  goBack(): void;
  goForward(): void;
  reload(): void;
  reloadIgnoringCache(): void;
  loadURL(url: string): Promise<void>;
  canGoBack(): boolean;
  canGoForward(): boolean;
  getURL(): string;
  getWebContentsId(): number;
  setZoomLevel(level: number): void;
}
type GuestControls = {
  focusAddress: () => void;
  focusGuest: () => void;
  reload: (force: boolean) => void;
};

function selectChatGuest(guest: Guest | null, focusGuest = true) {
  const guestId = guest?.getWebContentsId?.() ?? null;
  if (guestId !== null && focusGuest) guest?.focus();
  window.desktopBridge?.setChatWorkspace?.(true, guestId, focusGuest);
}

const GuestTab = memo(function GuestTab({
  tab,
  active,
  foreground,
  onNavigate,
  onZoomChange,
  setGuestControls,
}: {
  tab: ChatTab;
  active: boolean;
  foreground: boolean;
  onNavigate: (id: string, url: string) => void;
  onZoomChange: (id: string, level: number) => void;
  setGuestControls: (controls: GuestControls | null) => void;
}) {
  const gt = useGT();
  const locale = useLocale();
  const [initialUrl, setInitialUrl] = useState(tab.url);
  const [loadAttempt, setLoadAttempt] = useState(0);
  const native = getNativeSurfaceBridge() ? previewBridge : null;
  const nativeId = "webchat:" + tab.id;
  const reportNavigation = useEffectEvent(onNavigate);
  const reportZoom = useEffectEvent(onZoomChange);
  const [guest, setGuest] = useState<Guest | null>(null);
  const setGuestNode = useStableCallback((element: HTMLElement | null) => {
    setGuest(element as Guest | null);
  });
  const ready = useRef<Guest | null>(null);
  const navigationRequest = useRef(0);
  const addressField = useRef<HTMLInputElement | null>(null);
  const [address, setAddress] = useState(tab.url);
  const [location, setLocation] = useState(tab.url);
  const [back, setBack] = useState(false),
    [forward, setForward] = useState(false);
  const [error, setError] = useState("");
  const zoomLevel = tab.zoomLevel ?? 0;
  const [initialZoomFactor] = useState(() => 1.2 ** zoomLevel);
  const zoomPercent = new Intl.NumberFormat(locale, { style: "percent" }).format(1.2 ** zoomLevel);
  const selectReadyGuest = useEffectEvent((guest: Guest) => {
    guest.setZoomLevel?.(zoomLevel);
    if (!foreground) return;
    selectChatGuest(guest, !document.activeElement?.matches("input, textarea, [contenteditable]"));
  });
  const clearSelectedGuest = useEffectEvent(() => {
    if (foreground) selectChatGuest(null, false);
  });
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Tell Electron which guest is visible after the workspace or tab commits.
  useLayoutEffect(() => {
    if (foreground) selectChatGuest(ready.current === guest ? guest : null);
  }, [foreground, guest]);
  const connectionClosed = useEffectEvent(() =>
    gt("The connection was closed before the page loaded."),
  );
  const pageCouldNotLoad = useEffectEvent(() => gt("The page could not be loaded."));
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Keep the native chat tab alive for the retained guest's lifetime.
  useEffect(() => {
    if (!native) return;
    const lease = acquireDesktopTab(nativeId, undefined, initialZoomFactor);
    const unsubscribe = native.onStateChange((id, state) => {
      if (id !== nativeId || !state?.navStatus) return;
      setBack(state.canGoBack);
      setForward(state.canGoForward);
      const status = state.navStatus;
      if (status.kind === "Idle") return;
      setError(status.kind === "LoadFailed" ? pageCouldNotLoad() : "");
      const url = normalizeChatSiteUrl(status.url);
      if (!url) return;
      reportNavigation(tab.id, url);
      if (document.activeElement !== addressField.current) setAddress(url);
      setLocation(url);
      if (Number.isFinite(state.zoomFactor) && state.zoomFactor > 0) {
        reportZoom(tab.id, Math.log(state.zoomFactor) / Math.log(1.2));
      }
    });
    let disposed = false;
    void navigateDesktopTab(nativeId, initialUrl, true).catch(() => {
      if (!disposed) setError(pageCouldNotLoad());
    });
    return () => {
      disposed = true;
      unsubscribe();
      lease.release();
    };
  }, [native, nativeId, tab.id, initialUrl, initialZoomFactor]);

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Subscribe to navigation and load events from the native webview.
  useEffect(() => {
    const g = guest;
    if (!g) return;
    const sync = () => {
      if (ready.current !== g) return;
      const url = g.getURL();
      if (normalizeChatSiteUrl(url)) {
        reportNavigation(tab.id, url);
        if (document.activeElement !== addressField.current) setAddress(url);
        setLocation(url);
      }
      setBack(g.canGoBack());
      setForward(g.canGoForward());
    };
    const failure = (event: Event) => {
      const e = event as Event & {
        isMainFrame: boolean;
        errorCode: number;
        errorDescription: string;
      };
      if (e.isMainFrame && e.errorCode !== -3) {
        if (e.errorCode !== -100)
          console.warn("Chat page navigation failed", e.errorCode, e.errorDescription);
        setError(e.errorCode === -100 ? connectionClosed() : pageCouldNotLoad());
      }
    };
    const reset = () => setError("");
    const onReady = () => {
      const firstLoad = ready.current !== g;
      ready.current = g;
      sync();
      if (firstLoad) selectReadyGuest(g);
    };
    const onGone = () => {
      ready.current = null;
      setBack(false);
      setForward(false);
      setError(pageCouldNotLoad());
      clearSelectedGuest();
    };
    const unsubscribeZoom = window.desktopBridge?.onChatZoomChanged?.((guestId, level) => {
      if (ready.current === g && guestId === g.getWebContentsId() && Number.isFinite(level)) {
        reportZoom(tab.id, level);
      }
    });
    const events = ["did-navigate", "did-navigate-in-page", "did-stop-loading"];
    g.addEventListener("dom-ready", onReady);
    events.forEach((e) => g.addEventListener(e, sync));
    g.addEventListener("did-fail-load", failure);
    g.addEventListener("did-start-loading", reset);
    g.addEventListener("render-process-gone", onGone);
    return () => {
      if (ready.current === g) ready.current = null;
      unsubscribeZoom?.();
      g.removeEventListener("dom-ready", onReady);
      events.forEach((e) => g.removeEventListener(e, sync));
      g.removeEventListener("did-fail-load", failure);
      g.removeEventListener("did-start-loading", reset);
      g.removeEventListener("render-process-gone", onGone);
    };
  }, [tab.id, guest]);
  const reload = useStableCallback((force: boolean) => {
    navigationRequest.current += 1;
    if (native) {
      setError("");
      withDesktopTab(nativeId, () =>
        force ? native.hardReload(nativeId) : native.refresh(nativeId),
      );
    } else if (!guest || ready.current !== guest) {
      setInitialUrl(location);
      setError("");
      setLoadAttempt((attempt) => attempt + 1);
    } else if (force) {
      guest.reloadIgnoringCache();
    } else {
      guest.reload();
    }
  });
  const focusGuest = useStableCallback(() => {
    if (guest && ready.current === guest) selectChatGuest(guest);
  });
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Expose controls only for the selected native guest.
  useEffect(() => {
    if (!active) return;
    setGuestControls({ focusAddress: () => addressField.current?.focus(), focusGuest, reload });
    return () => setGuestControls(null);
  }, [active, focusGuest, reload, setGuestControls]);

  function navigate(e: FormEvent) {
    e.preventDefault();
    const url = normalizeChatSiteUrl(address.trim());
    if (!url) {
      setError(gt("Invalid URL"));
      return;
    }
    setAddress(url);
    setLocation(url);
    const request = ++navigationRequest.current;
    if (native) {
      setError("");
      void navigateDesktopTab(nativeId, url).catch(() => {
        if (request === navigationRequest.current) setError(gt("The page could not be loaded."));
      });
    } else if (guest && ready.current === guest) {
      void guest.loadURL(url).catch((cause: unknown) => {
        if (request !== navigationRequest.current || ready.current !== guest) return;
        const code = cause instanceof Error && "code" in cause ? cause.code : undefined;
        if (code === "ERR_ABORTED") return;
        if (code === "ERR_CONNECTION_CLOSED") {
          setError(gt("The connection was closed before the page loaded."));
        } else {
          console.warn("Chat page navigation failed", cause);
          setError(gt("The page could not be loaded."));
        }
      });
    } else setInitialUrl(url);
  }
  function zoom(direction: "in" | "out" | "reset") {
    if (native) {
      const operation =
        direction === "in"
          ? native.zoomIn
          : direction === "out"
            ? native.zoomOut
            : native.resetZoom;
      withDesktopTab(nativeId, () => operation(nativeId));
      return;
    }
    if (guest === null || ready.current !== guest) return;
    window.desktopBridge?.zoomChatTab?.(guest.getWebContentsId(), direction);
  }
  return (
    <div className="coop-guest-tab" data-active={active} inert={!active}>
      <form className="coop-nav" onSubmit={navigate}>
        <button
          type="button"
          aria-label={gt("Back")}
          disabled={!back}
          onClick={() =>
            native ? withDesktopTab(nativeId, () => native.goBack(nativeId)) : guest?.goBack()
          }
        >
          <ArrowLeft />
        </button>
        <button
          type="button"
          aria-label={gt("Forward")}
          disabled={!forward}
          onClick={() =>
            native ? withDesktopTab(nativeId, () => native.goForward(nativeId)) : guest?.goForward()
          }
        >
          <ArrowRight />
        </button>
        <button type="button" aria-label={gt("Reload")} onClick={() => reload(false)}>
          <RotateCw />
        </button>
        <input
          aria-label={gt("URL")}
          ref={addressField}
          value={address}
          onChange={(e) => setAddress(e.target.value)}
          onFocus={(e) => e.target.select()}
          onBlur={() => setAddress(location)}
        />
        {foreground && (
          <div className="coop-zoom-trigger">
            <Popover>
              <PopoverTrigger type="button" aria-label={gt("Zoom")}>
                <ZoomIn />
                <span>{zoomPercent}</span>
              </PopoverTrigger>
              <PopoverPopup align="end" padding="compact" aria-label={gt("Zoom")}>
                <div className="coop-zoom-controls">
                  <output>{zoomPercent}</output>
                  <button type="button" aria-label={gt("Zoom out")} onClick={() => zoom("out")}>
                    <Minus />
                  </button>
                  <button type="button" aria-label={gt("Zoom in")} onClick={() => zoom("in")}>
                    <Plus />
                  </button>
                  <button type="button" onClick={() => zoom("reset")} disabled={zoomLevel === 0}>
                    {gt("Reset")}
                  </button>
                </div>
              </PopoverPopup>
            </Popover>
          </div>
        )}
        <button
          type="button"
          aria-label={gt("Open in browser")}
          onClick={() => void window.desktopBridge?.openExternal(location)}
        >
          <ExternalLink />
        </button>
      </form>
      {error && (
        <div role="alert" className="coop-error">
          <span>{error}</span>
          <button type="button" onClick={() => reload(false)}>
            {gt("Retry")}
          </button>
        </div>
      )}
      {native ? (
        <BrowserSurfaceSlot
          tabId={nativeId}
          workspace="chat"
          visible={foreground}
          zIndex={40}
          className="min-h-0 flex-1"
        />
      ) : (
        <webview
          key={loadAttempt}
          ref={setGuestNode}
          src={initialUrl}
          partition={CHAT_BROWSER_PARTITION}
          {...({ allowpopups: "true" } as unknown as { allowpopups?: boolean })}
        />
      )}
    </div>
  );
});

const BACKGROUND_TAB_TTL_MS = 5 * 60_000;

function RetainedGuestTab({
  popupOpen,
  ...props
}: ComponentProps<typeof GuestTab> & { popupOpen: boolean }) {
  const { foreground } = props;
  const [retained, setRetained] = useState(foreground);
  if (foreground && !retained) setRetained(true);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Cancel native guest expiry on reactivation or tab removal.
  useEffect(() => {
    if (foreground || popupOpen || !retained) return;
    const timer = window.setTimeout(() => setRetained(false), BACKGROUND_TAB_TTL_MS);
    return () => window.clearTimeout(timer);
  }, [foreground, popupOpen, retained]);
  return retained ? <GuestTab {...props} /> : null;
}

function isSiteActive(site: ChatSite, activeTab: ChatTab | undefined): boolean {
  if (!activeTab) return false;
  if (activeTab.url === site.url) return true;
  if (activeTab.name !== site.name) return false;
  try {
    return new URL(activeTab.url).origin === new URL(site.url).origin;
  } catch {
    return false;
  }
}

function ChatBrowser({ chat }: { chat: boolean }) {
  const gt = useGT();
  const desktop = Boolean(window.desktopBridge);
  const [popupOpen, setPopupOpen] = useState(false);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Unmounting a native guest also destroys its login popups.
  useEffect(() => window.desktopBridge?.onChatPopupChanged?.(setPopupOpen), []);
  const { sites, saveSite, removeSite } = useChatSites();
  const [tabs, setTabs] = useLocalStorage(TAB_STORAGE_KEY, EMPTY_CHAT_TABS, chatTabList);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Keep desktop bookmarks across loopback port changes.
  useEffect(() => {
    const surface = getNativeSurfaceBridge();
    if (!surface?.saveChatLayout) return;
    void surface
      .saveChatLayout({ "coop.chat.sites.v3": sites, [TAB_STORAGE_KEY]: tabs })
      .catch((error) => console.warn("Could not persist browser layout", error));
  }, [sites, tabs]);
  const [selectedTabId, setSelectedTabId] = useState<string | null>(tabs[0]?.id ?? null);
  const active = tabs.some((tab) => tab.id === selectedTabId) ? selectedTabId : null;
  const activeTab = active === null ? undefined : tabs.find((tab) => tab.id === active);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Release native tab controls on the Chat start page.
  useLayoutEffect(() => {
    if (chat && active === null) selectChatGuest(null);
  }, [chat, active]);
  const pending = useRef(new Map<string, string>());
  const writeTimer = useRef<number | undefined>(undefined);
  const guestControls = useRef<GuestControls | null>(null);
  const setGuestControls = useStableCallback((controls: GuestControls | null) => {
    guestControls.current = controls;
  });
  const flushNavigation = useStableCallback(() => {
    if (writeTimer.current !== undefined) window.clearTimeout(writeTimer.current);
    writeTimer.current = undefined;
    if (pending.current.size === 0) return;
    const urls = new Map(pending.current);
    pending.current.clear();
    writeLocalStorageValue(
      TAB_STORAGE_KEY,
      (list) =>
        list.map((tab) => {
          const url = urls.get(tab.id);
          return url === undefined || tab.url === url ? tab : { ...tab, url };
        }),
      EMPTY_CHAT_TABS,
      chatTabList,
    );
  });
  const saveZoom = useStableCallback((id: string, zoomLevel: number) => {
    setTabs((list) =>
      list.map((tab) =>
        tab.id === id && (tab.zoomLevel ?? 0) !== zoomLevel ? { ...tab, zoomLevel } : tab,
      ),
    );
  });
  const scheduleNavigation = useStableCallback((id: string, url: string) => {
    if (pending.current.get(id) === url) return;
    if (tabs.find((tab) => tab.id === id)?.url === url) {
      pending.current.delete(id);
      return;
    }
    pending.current.set(id, url);
    if (writeTimer.current !== undefined) window.clearTimeout(writeTimer.current);
    writeTimer.current = window.setTimeout(flushNavigation, 300);
  });
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Discard pending navigation for tabs removed through Settings or another window.
  useEffect(() => {
    if (pending.current.size === 0) return;
    const live = new Set(tabs.map((tab) => tab.id));
    for (const id of pending.current.keys()) if (!live.has(id)) pending.current.delete(id);
    if (pending.current.size === 0) {
      window.clearTimeout(writeTimer.current);
      writeTimer.current = undefined;
    }
  }, [tabs]);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Persist the last visited URL before the workspace closes.
  useEffect(() => {
    window.addEventListener("pagehide", flushNavigation);
    return () => {
      window.removeEventListener("pagehide", flushNavigation);
      flushNavigation();
    };
  }, [flushNavigation]);

  function activate(id: string | null) {
    if (id === active) {
      if (id !== null) guestControls.current?.focusGuest();
      return;
    }
    setSelectedTabId(id);
  }
  const [editing, setEditing] = useState<ChatSite | null>(null);

  function open(site: ChatSite, force = false) {
    if (!desktop) {
      if (isWebUrl(site.url)) window.open(site.url, "_blank", "noopener,noreferrer");
      return;
    }
    const existing = !force && tabs.find((t) => t.url === site.url);
    if (existing) {
      activate(existing.id);
      return;
    }
    const tab = { ...site, id: randomUUID() };
    setTabs((t) => [...t, tab]);
    activate(tab.id);
  }
  function close(id: string) {
    const i = tabs.findIndex((t) => t.id === id);
    if (active === id) activate(tabs[i + 1]?.id ?? tabs[i - 1]?.id ?? null);
    setTabs((t) => t.filter((v) => v.id !== id));
  }
  const chatShortcut = useEffectEvent((action: string) => {
    if (!chat || !desktop) return;
    if (action === "chat.close-tab" && active !== null) close(active);
    else if (action === "chat.new-tab") activate(null);
    else if (action === "chat.focus-address") guestControls.current?.focusAddress();
    else if (action === "chat.reload") guestControls.current?.reload(false);
    else if (action === "chat.force-reload") guestControls.current?.reload(true);
  });
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Bridge Chat-tab shortcuts from either the host or an Electron webview.
  useEffect(() => {
    if (!chat || !desktop) return;
    const unsubscribes = [
      "chat.close-tab",
      "chat.new-tab",
      "chat.focus-address",
      "chat.reload",
      "chat.force-reload",
    ].map((action) => registerMenuAction(action, () => chatShortcut(action)));
    const handleKeyDown = (event: KeyboardEvent) => {
      const mac = window.desktopBridge?.getClientPlatform() === "darwin";
      if (
        event.defaultPrevented ||
        event.altKey ||
        (mac ? !event.metaKey || event.ctrlKey : !event.ctrlKey || event.metaKey)
      )
        return;
      const action = resolveChatShortcut(event.key, event.shiftKey);
      if (!action) return;
      event.preventDefault();
      if (!event.repeat) chatShortcut(action);
    };
    window.addEventListener("keydown", handleKeyDown, true);
    return () => {
      for (const unsubscribe of unsubscribes) unsubscribe();
      window.removeEventListener("keydown", handleKeyDown, true);
    };
  }, [chat, desktop]);

  const newSite = () => setEditing(NEW_CHAT_SITE);
  return (
    <>
      <aside
        className="coop-rail"
        data-macos={window.desktopBridge?.getClientPlatform() === "darwin" || undefined}
      >
        <header>
          <img src="/apple-touch-icon.png" alt="Co-op Code" />
          <ModeSwitch />
        </header>
        <div className="coop-rail-label">
          {gt("AI sites")}
          <button aria-label={gt("Add")} onClick={newSite}>
            <Plus />
          </button>
        </div>
        {sites.map((s) => (
          <div className="coop-site" key={s.id} data-active={isSiteActive(s, activeTab)}>
            <button aria-label={s.name} onClick={() => open(s)}>
              <span>{s.name.slice(0, 1)}</span>
              {s.name}
            </button>
            <button aria-label={gt("Edit") + " " + s.name} onClick={() => setEditing(s)}>
              <Pencil />
            </button>
          </div>
        ))}
      </aside>
      <div className="coop-stage">
        {desktop && (
          <div className="coop-tabs">
            {tabs.map((t) => (
              <div key={t.id} data-active={t.id === active}>
                <button onClick={() => activate(t.id)}>{t.name}</button>
                <button aria-label={gt("Close tab") + " " + t.name} onClick={() => close(t.id)}>
                  <X />
                </button>
              </div>
            ))}
            <button aria-label={gt("New tab")} onClick={() => activate(null)}>
              <Plus />
            </button>
          </div>
        )}
        <div className="coop-pages">
          {(!desktop || active === null) && (
            <div className="coop-home">
              <Globe />
              <h1>{gt("Open an AI site")}</h1>
              {!desktop && (
                <p>
                  {gt(
                    "Sites open in a new tab. Use the desktop window for the built-in browser and saved logins.",
                  )}
                </p>
              )}
              <div>
                {sites.map((s) => (
                  <button key={s.id} onClick={() => open(s, true)}>
                    {s.name}
                  </button>
                ))}
                <button onClick={newSite}>
                  <Plus />
                  {gt("Add")}
                </button>
              </div>
            </div>
          )}
          {desktop &&
            tabs.map((tab) => (
              <RetainedGuestTab
                key={tab.id}
                popupOpen={popupOpen}
                tab={tab}
                active={tab.id === active}
                foreground={chat && tab.id === active}
                onNavigate={scheduleNavigation}
                onZoomChange={saveZoom}
                setGuestControls={setGuestControls}
              />
            ))}
        </div>
      </div>
      {editing && (
        <ChatSiteDialog
          site={editing}
          onSave={saveSite}
          onDelete={removeSite}
          onClose={() => setEditing(null)}
        />
      )}
    </>
  );
}
