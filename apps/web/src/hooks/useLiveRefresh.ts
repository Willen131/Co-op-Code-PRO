import { useEffect, useEffectEvent, useId } from "react";

export const LIVE_REFRESH_MIN_INTERVAL_MS = 10_000;

const LIVE_REFRESH_INTERVAL_MS = 5 * 60_000;

const LIVE_REFRESH_IDLE_AFTER_MS = 6 * 60_000;

function shouldLiveRefresh(input: {
  readonly visible: boolean;
  readonly now: number;
  readonly lastRefreshedAt: number;
}): boolean {
  return input.visible && input.now - input.lastRefreshedAt >= LIVE_REFRESH_MIN_INTERVAL_MS;
}

// Retain recent reads across remounts without keeping every visited route alive.
const MAX_RECENT_VIEWS = 512;
type RefreshClock = { lastRead?: number };
const recentViews = new Map<string, RefreshClock>();

function clockFor(viewId: string) {
  const clock = recentViews.get(viewId) ?? {};
  recentViews.delete(viewId);
  recentViews.set(viewId, clock);
  if (recentViews.size > MAX_RECENT_VIEWS) {
    const oldest = recentViews.keys().next().value;
    if (oldest !== undefined) recentViews.delete(oldest);
  }
  return clock;
}

let lastInteractedAt = 0;
const interactionWatchers = new Set<() => void>();
const INTERACTION_EVENTS = ["pointerdown", "pointermove", "keydown", "wheel"] as const;
const noteInteraction = () => {
  const now = Date.now();
  const wasIdle = now - lastInteractedAt >= LIVE_REFRESH_IDLE_AFTER_MS;
  lastInteractedAt = now;
  if (wasIdle) for (const resume of interactionWatchers) resume();
};

function watchInteraction(resume: () => void): () => void {
  if (interactionWatchers.size === 0) {
    lastInteractedAt = Date.now();
    for (const event of INTERACTION_EVENTS) {
      document.addEventListener(event, noteInteraction, { passive: true });
    }
  }
  interactionWatchers.add(resume);
  return () => {
    interactionWatchers.delete(resume);
    if (interactionWatchers.size > 0) return;
    for (const event of INTERACTION_EVENTS) {
      document.removeEventListener(event, noteInteraction);
    }
  };
}

export function useLiveRefresh(
  refresh: (() => void) | null,
  options: {
    readonly enabled?: boolean;
    readonly key?: string;
    /** `null` turns off the periodic refresh, for a read too costly to repeat unasked. */
    readonly intervalMs?: number | null;
    /**
     * Refresh every time the view is enabled unless it read within the floor, skipping the
     * first-read rule: for a view that stays mounted while hidden, so its mount-time read can be
     * long stale when shown.
     */
    readonly refreshOnShow?: boolean;
  } = {},
): void {
  const {
    enabled = true,
    key,
    intervalMs = LIVE_REFRESH_INTERVAL_MS,
    refreshOnShow = false,
  } = options;
  const runRefresh = useEffectEvent(() => refresh?.());
  const active = enabled && refresh !== null;
  const fallbackViewId = useId();
  const viewId = key ?? fallbackViewId;

  useEffect(() => {
    if (!active) return;
    const clock = clockFor(viewId);
    const read = (now: number) => {
      clock.lastRead = now;
      runRefresh();
    };
    const bridge = window.desktopBridge;
    let desktopHidden = bridge?.getWindowHiddenState?.() ?? false;
    const visible = () => document.visibilityState === "visible" && !desktopHidden;
    const onArrival = () => {
      const now = Date.now();
      if (!visible() || now - lastInteractedAt >= LIVE_REFRESH_IDLE_AFTER_MS) return;
      const lastRefreshedAt = clock.lastRead;
      // A newly mounted query starts its own read unless the caller explicitly refreshes on show.
      if (lastRefreshedAt === undefined && !refreshOnShow) {
        clock.lastRead = now;
        return;
      }
      if (lastRefreshedAt === undefined || now - lastRefreshedAt >= LIVE_REFRESH_MIN_INTERVAL_MS)
        read(now);
    };
    let timer: ReturnType<typeof setTimeout> | undefined;
    let disposed = false;
    const onInterval = () => {
      const now = Date.now();
      if (now - lastInteractedAt >= LIVE_REFRESH_IDLE_AFTER_MS) {
        clearTimeout(timer);
        return;
      }
      const lastRefreshedAt = clock.lastRead ?? now;
      if (shouldLiveRefresh({ visible: visible(), now, lastRefreshedAt })) {
        read(now);
      }
      syncTimer();
    };

    const syncTimer = () => {
      clearTimeout(timer);
      timer =
        !disposed &&
        visible() &&
        intervalMs !== null &&
        intervalMs > 0 &&
        Date.now() - lastInteractedAt < LIVE_REFRESH_IDLE_AFTER_MS
          ? setTimeout(onInterval, intervalMs)
          : undefined;
    };
    const onVisibilityChange = () => {
      onArrival();
      syncTimer();
    };

    const stopWatchingInteraction = watchInteraction(() => {
      onArrival();
      syncTimer();
    });
    onArrival();
    syncTimer();
    window.addEventListener("focus", onArrival);
    document.addEventListener("visibilitychange", onVisibilityChange);
    const unsubscribe = bridge?.onWindowHiddenStateChange?.((hidden) => {
      if (desktopHidden === hidden) return;
      desktopHidden = hidden;
      onVisibilityChange();
    });
    return () => {
      disposed = true;
      unsubscribe?.();
      clearTimeout(timer);
      window.removeEventListener("focus", onArrival);
      document.removeEventListener("visibilitychange", onVisibilityChange);
      stopWatchingInteraction();
    };
  }, [active, viewId, intervalMs, refreshOnShow]);
}
