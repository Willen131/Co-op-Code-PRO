import { secondTick, type ClockStore } from "@coop-code/client-runtime/clock";

interface DesktopHiddenStateBridge {
  readonly getWindowHiddenState?: () => boolean;
  readonly onWindowHiddenStateChange?: (listener: (hidden: boolean) => void) => (() => void) | void;
}

function resolveDocument(targetDoc?: Document): Document | null {
  if (targetDoc !== undefined) return targetDoc;
  return typeof document !== "undefined" ? document : null;
}

function resolveView(doc: Document | null, targetDoc?: Document): Window | null {
  if (doc !== null && doc.defaultView !== null) return doc.defaultView;
  if (targetDoc === undefined || (typeof document !== "undefined" && targetDoc === document)) {
    return typeof window !== "undefined" ? window : null;
  }
  return null;
}

function readDesktopHiddenBridge(
  doc: Document | null,
  targetDoc?: Document,
): DesktopHiddenStateBridge | null {
  const view = resolveView(doc, targetDoc);
  if (view === null) return null;
  const candidate = (view as Window & { readonly desktopBridge?: unknown }).desktopBridge;
  if (candidate === null || typeof candidate !== "object") return null;
  return candidate as DesktopHiddenStateBridge;
}

function isDocumentVisible(doc: Document | null): boolean {
  return doc === null || doc.visibilityState === "visible";
}

/**
 * Wraps a `ClockStore` so it unsubscribes from its upstream source while the
 * document or desktop window is hidden and immediately resubscribes + notifies
 * listeners when visibility returns.
 */
export function createVisibleClock<A>(source: ClockStore<A>, targetDoc?: Document): ClockStore<A> {
  const listeners = new Set<() => void>();
  let snapshot: A = source.getSnapshot();
  let unsubscribeSource: (() => void) | null = null;
  let attachedDoc: Document | null = null;
  let attachedDesktopBridge: DesktopHiddenStateBridge | null = null;
  let unsubscribeDesktopHidden: (() => void) | null = null;
  let desktopHidden = false;
  let notifiedDuringAttach = false;

  const currentDoc = () => attachedDoc ?? resolveDocument(targetDoc);
  const isVisible = () => isDocumentVisible(currentDoc()) && !desktopHidden;

  const notifyListeners = () => {
    for (const listener of Array.from(listeners)) {
      if (listeners.has(listener)) listener();
    }
  };

  const handleSourceTick = () => {
    if (!isVisible()) return;
    notifiedDuringAttach = true;
    snapshot = source.getSnapshot();
    notifyListeners();
  };

  const detachSource = () => {
    if (unsubscribeSource === null) return;
    const stop = unsubscribeSource;
    unsubscribeSource = null;
    stop();
  };

  const attachSource = (): boolean => {
    if (unsubscribeSource !== null || listeners.size === 0) return false;
    if (!isVisible()) return false;
    notifiedDuringAttach = false;
    const stop = source.subscribe(handleSourceTick);
    if (listeners.size === 0 || !isVisible()) {
      stop();
      return false;
    }
    unsubscribeSource = stop;
    snapshot = source.getSnapshot();
    return !notifiedDuringAttach;
  };

  const handleVisibilityChange = () => {
    if (listeners.size === 0) return;
    if (!isVisible()) {
      detachSource();
      return;
    }
    if (attachSource()) {
      notifyListeners();
    }
  };

  const attachVisibility = () => {
    const doc = attachedDoc ?? resolveDocument(targetDoc);
    if (attachedDoc === null && doc !== null) {
      doc.addEventListener("visibilitychange", handleVisibilityChange);
      attachedDoc = doc;
    }
    if (attachedDesktopBridge === null) {
      const bridge = readDesktopHiddenBridge(doc, targetDoc);
      if (bridge !== null) {
        desktopHidden =
          typeof bridge.getWindowHiddenState === "function"
            ? Boolean(bridge.getWindowHiddenState())
            : false;
        attachedDesktopBridge = bridge;
        if (typeof bridge.onWindowHiddenStateChange === "function") {
          let initializing = true;
          const stop = bridge.onWindowHiddenStateChange((hidden) => {
            const nextHidden = Boolean(hidden);
            if (desktopHidden === nextHidden) return;
            desktopHidden = nextHidden;
            if (!initializing) handleVisibilityChange();
          });
          initializing = false;
          unsubscribeDesktopHidden = typeof stop === "function" ? stop : null;
        }
      } else {
        desktopHidden = false;
      }
    }
  };

  const detachVisibility = () => {
    if (attachedDoc !== null) {
      attachedDoc.removeEventListener("visibilitychange", handleVisibilityChange);
      attachedDoc = null;
    }
    if (unsubscribeDesktopHidden !== null) {
      const stop = unsubscribeDesktopHidden;
      unsubscribeDesktopHidden = null;
      stop();
    }
    attachedDesktopBridge = null;
    desktopHidden = false;
  };

  return {
    subscribe: (listener) => {
      const wasEmpty = listeners.size === 0;
      listeners.add(listener);
      if (wasEmpty) {
        snapshot = source.getSnapshot();
        attachVisibility();
        attachSource();
      }
      return () => {
        if (!listeners.delete(listener) || listeners.size > 0) return;
        detachSource();
        detachVisibility();
      };
    },
    getSnapshot: () => {
      if (listeners.size === 0) {
        snapshot = source.getSnapshot();
      }
      return snapshot;
    },
  };
}

export const visibleSecondTick: ClockStore<number> = createVisibleClock(secondTick);

const secondaryDocumentClocks = new WeakMap<Document, ClockStore<number>>();

export function getVisibleSecondTick(doc?: Document | null): ClockStore<number> {
  if (!doc || (typeof document !== "undefined" && doc === document)) {
    return visibleSecondTick;
  }
  let clock = secondaryDocumentClocks.get(doc);
  if (!clock) {
    clock = createVisibleClock(secondTick, doc);
    secondaryDocumentClocks.set(doc, clock);
  }
  return clock;
}
