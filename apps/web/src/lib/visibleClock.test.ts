import { secondTick, type ClockStore } from "@coop-code/client-runtime/clock";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import { createVisibleClock, getVisibleSecondTick } from "./visibleClock";

function makeFakeDocument(initial: DocumentVisibilityState = "visible") {
  const target = new EventTarget();
  let visibilityState: DocumentVisibilityState = initial;
  const doc = {
    defaultView: null,
    get visibilityState() {
      return visibilityState;
    },
    addEventListener: target.addEventListener.bind(target),
    removeEventListener: target.removeEventListener.bind(target),
    dispatchEvent: target.dispatchEvent.bind(target),
  } as unknown as Document;
  return {
    doc,
    setVisibility(next: DocumentVisibilityState) {
      visibilityState = next;
      target.dispatchEvent(new Event("visibilitychange"));
    },
  };
}

describe("visibleClock desktop & page visibility gating", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it("pauses on desktopBridge.onWindowHiddenStateChange even when document stays visible and recovers when both are visible", () => {
    const page = makeFakeDocument("visible");
    vi.stubGlobal("document", page.doc);

    let desktopHidden = false;
    const desktopListeners = new Set<(hidden: boolean) => void>();
    const unsubscribeDesktop = vi.fn();
    vi.stubGlobal("window", {
      desktopBridge: {
        getWindowHiddenState: () => desktopHidden,
        onWindowHiddenStateChange: (listener: (hidden: boolean) => void) => {
          desktopListeners.add(listener);
          return () => {
            desktopListeners.delete(listener);
            unsubscribeDesktop();
          };
        },
      },
    });

    let value = 1_000;
    const upstreamListeners = new Set<() => void>();
    const upstreamSubscribe = vi.fn((listener: () => void) => {
      upstreamListeners.add(listener);
      return () => {
        upstreamListeners.delete(listener);
      };
    });
    const source: ClockStore<number> = {
      subscribe: upstreamSubscribe,
      getSnapshot: () => value,
    };

    const clock = createVisibleClock(source);
    const listener = vi.fn();
    const unsubscribe = clock.subscribe(listener);
    expect(upstreamSubscribe).toHaveBeenCalledTimes(1);
    expect(upstreamListeners.size).toBe(1);

    desktopHidden = true;
    for (const cb of desktopListeners) cb(true);
    expect(upstreamListeners.size).toBe(0);

    page.setVisibility("hidden");
    value = 8_000;
    page.setVisibility("visible");
    expect(upstreamListeners.size).toBe(0);
    expect(listener).not.toHaveBeenCalled();

    desktopHidden = false;
    for (const cb of desktopListeners) cb(false);
    expect(upstreamSubscribe).toHaveBeenCalledTimes(2);
    expect(upstreamListeners.size).toBe(1);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(clock.getSnapshot()).toBe(8_000);

    unsubscribe();
    expect(unsubscribeDesktop).toHaveBeenCalledTimes(1);
    expect(desktopListeners.size).toBe(0);
  });

  it("stops secondTick timers when desktopBridge reports window hidden and isolates secondary documents", () => {
    vi.useFakeTimers({ now: 20_250 });
    const page = makeFakeDocument("visible");
    vi.stubGlobal("document", page.doc);

    let desktopHidden = true;
    const desktopListeners = new Set<(hidden: boolean) => void>();
    vi.stubGlobal("window", {
      desktopBridge: {
        getWindowHiddenState: () => desktopHidden,
        onWindowHiddenStateChange: (listener: (hidden: boolean) => void) => {
          desktopListeners.add(listener);
          return () => {
            desktopListeners.delete(listener);
          };
        },
      },
    });

    const primary = createVisibleClock(secondTick);
    const primaryListener = vi.fn();
    const unsubPrimary = primary.subscribe(primaryListener);
    expect(vi.getTimerCount()).toBe(0);

    vi.advanceTimersByTime(5_400);
    expect(primaryListener).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);

    // Secondary popout document without its own defaultView desktopBridge still ticks while visible.
    const secondary = makeFakeDocument("visible");
    const secondaryClock = getVisibleSecondTick(secondary.doc);
    const secondaryListener = vi.fn();
    const unsubSecondary = secondaryClock.subscribe(secondaryListener);
    expect(vi.getTimerCount()).toBe(1);
    vi.advanceTimersByTime(500);
    expect(secondaryListener).toHaveBeenCalledTimes(1);
    expect(primaryListener).not.toHaveBeenCalled();

    desktopHidden = false;
    for (const cb of desktopListeners) cb(false);
    expect(primaryListener).toHaveBeenCalledTimes(1);
    expect(primary.getSnapshot()).toBe(26_000);

    unsubSecondary();
    unsubPrimary();
    expect(vi.getTimerCount()).toBe(0);
    expect(desktopListeners.size).toBe(0);
  });
});
