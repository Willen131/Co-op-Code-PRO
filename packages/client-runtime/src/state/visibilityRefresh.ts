import * as Clock from "effect/Clock";

interface DesktopVisibility {
  readonly getWindowHiddenState?: () => boolean;
  readonly onWindowHiddenStateChange?: (listener: (hidden: boolean) => void) => (() => void) | void;
}

function desktopVisibility() {
  const root = globalThis as {
    window?: { desktopBridge?: DesktopVisibility };
    desktopBridge?: DesktopVisibility;
  };
  return root.window?.desktopBridge ?? root.desktopBridge;
}

const clock = Clock.Clock.defaultValue();

/** Keep the original deadline while hidden. A late restore triggers one refresh. */
export function scheduleVisibilityGatedRefresh(delayMs: number, onRefresh: () => void): () => void {
  const page = typeof document === "undefined" ? undefined : document;
  const desktop = desktopVisibility();
  const deadline = clock.currentTimeMillisUnsafe() + delayMs;
  let windowHidden = desktop?.getWindowHiddenState?.() ?? false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;
  let initializing = true;

  const visible = () => (!page || page.visibilityState === "visible") && !windowHidden;
  function cancelTimer() {
    if (timer === undefined) return;
    clearTimeout(timer);
    timer = undefined;
  }
  function dispose() {
    if (disposed) return;
    disposed = true;
    cancelTimer();
    page?.removeEventListener("visibilitychange", sync);
    unsubscribe?.();
  }
  function refresh() {
    if (disposed || !visible()) return;
    dispose();
    onRefresh();
  }
  function sync() {
    if (disposed || initializing) return;
    if (!visible()) return cancelTimer();
    const remaining = deadline - clock.currentTimeMillisUnsafe();
    if (remaining <= 0) return refresh();
    if (timer !== undefined) return;
    // @effect-diagnostics-next-line globalTimers:off - The atom owns and clears this one-shot timer outside an Effect runtime.
    timer = setTimeout(() => {
      timer = undefined;
      refresh();
    }, remaining);
  }

  page?.addEventListener("visibilitychange", sync);
  const unsubscribe = desktop?.onWindowHiddenStateChange?.((hidden) => {
    windowHidden = hidden;
    sync();
  });
  initializing = false;
  sync();
  return dispose;
}
