import { scopedThreadKey } from "@coop-code/client-runtime/environment";
import type { ScopedThreadRef } from "@coop-code/contracts";
import { create } from "zustand";

import { isElectron } from "./env";

interface ThreadPopoutDesktopBridge {
  readonly allowThreadPopout?: (name: string) => Promise<void>;
  readonly revealThreadPopout?: (name: string) => Promise<void>;
}

function popoutBridge(): ThreadPopoutDesktopBridge | undefined {
  if (typeof window === "undefined") return undefined;
  return window.desktopBridge as
    | (typeof window.desktopBridge & ThreadPopoutDesktopBridge)
    | undefined;
}

export interface ThreadPopout {
  readonly key: string;
  /** The window's name, which is how the desktop app finds it. */
  readonly name: string;
  readonly threadRef: ScopedThreadRef;
  readonly window: Window;
  /** Where React draws the chat. */
  readonly chat: HTMLElement;
  /** Where the chat's menus, popovers, tooltips and dialogs mount. */
  readonly popups: HTMLElement;
  readonly stopMirroringStyles: () => void;
}

/**
 * Threads shown in their own window. The window is an empty document this page draws into, so a
 * pop-out shares this page's connections, drafts and thread state instead of starting a client.
 */
export const useThreadPopoutStore = create<{ readonly popouts: ReadonlyArray<ThreadPopout> }>(
  () => ({ popouts: [] }),
);

export const threadPopoutsSupported = isElectron;

// `window.open` reuses a window that has the same name, and a closing window keeps its name for a
// moment. A fresh name for each pop-out always makes a new window.
let openedPopouts = 0;

function findThreadPopout(threadRef: ScopedThreadRef): ThreadPopout | undefined {
  const key = scopedThreadKey(threadRef);
  return useThreadPopoutStore.getState().popouts.find((popout) => popout.key === key);
}

export function useThreadPopout(threadRef: ScopedThreadRef | null): ThreadPopout | undefined {
  const key = threadRef === null ? null : scopedThreadKey(threadRef);
  return useThreadPopoutStore((state) => state.popouts.find((popout) => popout.key === key));
}

export function isThreadPoppedOut(threadRef: ScopedThreadRef): boolean {
  return findThreadPopout(threadRef) !== undefined;
}

/** Whether the user is looking at the thread in its own window. */
export function isThreadPopoutFocused(threadRef: ScopedThreadRef): boolean {
  return findThreadPopout(threadRef)?.window.document.hasFocus() ?? false;
}

/**
 * The clipboard of the window the user is working in. A document can write to the clipboard only
 * while it has focus, and a click in a pop-out leaves this page's document without it.
 */
export function focusedClipboard(): Clipboard {
  const focused = useThreadPopoutStore
    .getState()
    .popouts.find((popout) => popout.window.document.hasFocus());
  return (focused?.window.navigator ?? navigator).clipboard;
}

/** Raises the thread's window, and says whether it has one. */
export function revealThreadPopout(threadRef: ScopedThreadRef): boolean {
  const popout = findThreadPopout(threadRef);
  if (popout) {
    const bridge = popoutBridge();
    if (bridge?.revealThreadPopout) void bridge.revealThreadPopout(popout.name);
    else popout.window.focus();
  }
  return popout !== undefined;
}

function serializeAdoptedStyleSheets(): string {
  const sheets = document.adoptedStyleSheets;
  if (!sheets?.length) return "";
  const chunks: string[] = [];
  for (const sheet of sheets) {
    try {
      for (const rule of Array.from(sheet.cssRules)) {
        chunks.push(rule.cssText);
      }
    } catch {
      // Skip non-readable stylesheets cleanly.
    }
  }
  return chunks.join("\n");
}

/** Copies this page's styles and root attributes into `child`, and keeps them current. */
function mirrorDocumentStyles(child: Document): () => void {
  const copies = new Map<Node, Node>();
  const view = child.defaultView;
  let themeCopy: CSSStyleSheet | null = null;
  if (view && "CSSStyleSheet" in view) {
    try {
      themeCopy = new view.CSSStyleSheet();
      child.adoptedStyleSheets = [themeCopy];
    } catch {
      themeCopy = null;
    }
  }
  const syncThemeCss = () => {
    if (!themeCopy) return;
    try {
      themeCopy.replaceSync(serializeAdoptedStyleSheets());
    } catch {
      // Ignore in test environments where CSSStyleSheet.replaceSync is unavailable.
    }
  };
  const syncHead = () => {
    const sources = document.head.querySelectorAll('style, link[rel="stylesheet"]');
    const live = new Set<Node>(sources);
    for (const [source, copy] of copies) {
      if (live.has(source)) continue;
      copy.parentNode?.removeChild(copy);
      copies.delete(source);
    }
    for (const source of sources) {
      const previous = copies.get(source);
      if (previous?.textContent === source.textContent) continue;
      const copy = child.importNode(source, true);
      if (previous) previous.parentNode?.replaceChild(copy, previous);
      else child.head.appendChild(copy);
      copies.set(source, copy);
    }
    syncThemeCss();
  };
  const syncRoot = () => {
    const source = document.documentElement;
    for (const name of child.documentElement.getAttributeNames()) {
      if (!source.hasAttribute(name)) child.documentElement.removeAttribute(name);
    }
    for (const name of source.getAttributeNames()) {
      child.documentElement.setAttribute(name, source.getAttribute(name) ?? "");
    }
    syncThemeCss();
  };
  syncHead();
  syncRoot();
  const headObserver = new MutationObserver(syncHead);
  headObserver.observe(document.head, { childList: true, subtree: true, characterData: true });
  const rootObserver = new MutationObserver(syncRoot);
  rootObserver.observe(document.documentElement, { attributes: true });
  return () => {
    headObserver.disconnect();
    rootObserver.disconnect();
  };
}

/**
 * A node made by another window's document is not an instance of this page's `Element`, which
 * breaks `instanceof` checks across the app and its libraries. The pop-out's document creates
 * nodes with this page's document instead and adopts them on insertion.
 */
function makeNodesWithThisDocument(child: Document): void {
  Object.defineProperties(child, {
    createElement: { value: document.createElement.bind(document), configurable: true },
    createElementNS: { value: document.createElementNS.bind(document), configurable: true },
    createTextNode: { value: document.createTextNode.bind(document), configurable: true },
    createComment: { value: document.createComment.bind(document), configurable: true },
    createDocumentFragment: {
      value: document.createDocumentFragment.bind(document),
      configurable: true,
    },
  });
}

function createPopoutContainer(child: Document): HTMLElement {
  const container = document.createElement("div");
  child.body.appendChild(container);
  return container;
}

function stylesLoaded(child: Document): Promise<unknown> {
  const pending = [
    ...child.head.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]'),
  ].filter((link) => link.sheet === null);
  return Promise.all(
    pending.map(
      (link) =>
        new Promise((resolve) => {
          link.addEventListener("load", resolve, { once: true });
          link.addEventListener("error", resolve, { once: true });
        }),
    ),
  );
}

const opening = new Set<string>();
const cancelPendingOpens = new Set<() => void>();

/** Opens the thread in its own window, or raises the one it already has. */
export async function openThreadPopout(threadRef: ScopedThreadRef): Promise<void> {
  if (revealThreadPopout(threadRef)) return;
  const key = scopedThreadKey(threadRef);
  if (opening.has(key)) return;
  opening.add(key);
  let cancelled = false;
  let pendingWindow: Window | null = null;
  const cancel = () => {
    cancelled = true;
    pendingWindow?.close();
  };
  cancelPendingOpens.add(cancel);
  try {
    openedPopouts += 1;
    const name = `coop-thread-popout:${openedPopouts}`;
    await popoutBridge()?.allowThreadPopout?.(name);
    if (cancelled) return;
    const child = window.open("about:blank", name, "popup");
    if (child === null) return;
    pendingWindow = child;
    makeNodesWithThisDocument(child.document);
    const stopMirroringStyles = mirrorDocumentStyles(child.document);
    const closed = new Promise<"closed">((resolve) => {
      child.addEventListener("pagehide", () => resolve("closed"), { once: true });
    });
    const loaded = await Promise.race([stylesLoaded(child.document), closed]);
    if (loaded === "closed" || cancelled || child.closed) {
      stopMirroringStyles();
      return;
    }
    const popout: ThreadPopout = {
      key,
      name,
      threadRef,
      window: child,
      chat: createPopoutContainer(child.document),
      popups: createPopoutContainer(child.document),
      stopMirroringStyles,
    };
    child.addEventListener("pagehide", () => closeThreadPopout(threadRef));
    useThreadPopoutStore.setState((state) => ({ popouts: [...state.popouts, popout] }));
  } finally {
    opening.delete(key);
    cancelPendingOpens.delete(cancel);
  }
}

/** Closes every pop-out. Nothing draws into them once the part of the app that does is gone. */
export function closeAllThreadPopouts(): void {
  for (const cancel of cancelPendingOpens) cancel();
  for (const popout of useThreadPopoutStore.getState().popouts) closeThreadPopout(popout.threadRef);
}

/** Closes the thread's window, which returns the thread to the main window. */
export function closeThreadPopout(threadRef: ScopedThreadRef): void {
  const popout = findThreadPopout(threadRef);
  if (!popout) return;
  useThreadPopoutStore.setState((state) => ({
    popouts: state.popouts.filter((entry) => entry !== popout),
  }));
  popout.stopMirroringStyles();
  popout.window.close();
}
