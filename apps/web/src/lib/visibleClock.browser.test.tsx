import type { ClockStore } from "@coop-code/client-runtime/clock";
import { describe, expect, it, vi } from "vite-plus/test";

import { act, fakeTimers, render } from "../../test/render";
import { useNowSecond } from "../hooks/useNowSecond";
import { tickTextContent } from "./tickTextContent";
import { createVisibleClock } from "./visibleClock";

describe("visibleClock", () => {
  it("unsubscribes from the upstream clock when hidden and immediately catches up on visible", () => {
    let visibility: DocumentVisibilityState = "visible";
    using _visibility = vi
      .spyOn(document, "visibilityState", "get")
      .mockImplementation(() => visibility);

    let value = 1_000;
    const upstreamListeners = new Set<() => void>();
    const upstreamUnsubscribe = vi.fn();
    const upstreamSubscribe = vi.fn((listener: () => void) => {
      upstreamListeners.add(listener);
      return () => {
        upstreamListeners.delete(listener);
        upstreamUnsubscribe();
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
    expect(clock.getSnapshot()).toBe(1_000);

    value = 2_000;
    for (const cb of upstreamListeners) cb();
    expect(listener).toHaveBeenCalledTimes(1);
    expect(clock.getSnapshot()).toBe(2_000);

    visibility = "hidden";
    document.dispatchEvent(new Event("visibilitychange"));
    expect(upstreamUnsubscribe).toHaveBeenCalledTimes(1);
    expect(upstreamListeners.size).toBe(0);

    value = 9_000;
    expect(listener).toHaveBeenCalledTimes(1);

    visibility = "visible";
    document.dispatchEvent(new Event("visibilitychange"));
    expect(upstreamSubscribe).toHaveBeenCalledTimes(2);
    expect(upstreamListeners.size).toBe(1);
    expect(listener).toHaveBeenCalledTimes(2);
    expect(clock.getSnapshot()).toBe(9_000);

    unsubscribe();
    expect(upstreamUnsubscribe).toHaveBeenCalledTimes(2);
    expect(upstreamListeners.size).toBe(0);
  });

  it("does not subscribe upstream while initially hidden and catches up on first show", () => {
    let visibility: DocumentVisibilityState = "hidden";
    using _visibility = vi
      .spyOn(document, "visibilityState", "get")
      .mockImplementation(() => visibility);

    let value = 5_000;
    const upstreamSubscribe = vi.fn((_listener: () => void) => () => {});
    const clock = createVisibleClock({
      subscribe: upstreamSubscribe,
      getSnapshot: () => value,
    });

    const listener = vi.fn();
    const unsubscribe = clock.subscribe(listener);
    expect(upstreamSubscribe).not.toHaveBeenCalled();
    expect(clock.getSnapshot()).toBe(5_000);

    value = 12_000;
    visibility = "visible";
    document.dispatchEvent(new Event("visibilitychange"));
    expect(upstreamSubscribe).toHaveBeenCalledTimes(1);
    expect(listener).toHaveBeenCalledTimes(1);
    expect(clock.getSnapshot()).toBe(12_000);

    unsubscribe();
  });

  it("gates on desktopBridge.onWindowHiddenStateChange and requires both page and desktop visibility to resume", () => {
    let visibility: DocumentVisibilityState = "visible";
    using _visibility = vi
      .spyOn(document, "visibilityState", "get")
      .mockImplementation(() => visibility);

    let desktopHidden = false;
    const desktopListeners = new Set<(hidden: boolean) => void>();
    const unsubscribeDesktop = vi.fn();
    vi.stubGlobal("desktopBridge", {
      getWindowHiddenState: () => desktopHidden,
      onWindowHiddenStateChange: (listener: (hidden: boolean) => void) => {
        desktopListeners.add(listener);
        return () => {
          desktopListeners.delete(listener);
          unsubscribeDesktop();
        };
      },
    });
    try {
      let value = 1_000;
      const upstreamListeners = new Set<() => void>();
      const upstreamSubscribe = vi.fn((listener: () => void) => {
        upstreamListeners.add(listener);
        return () => {
          upstreamListeners.delete(listener);
        };
      });
      const clock = createVisibleClock({
        subscribe: upstreamSubscribe,
        getSnapshot: () => value,
      });

      const listener = vi.fn();
      const unsubscribe = clock.subscribe(listener);
      expect(upstreamSubscribe).toHaveBeenCalledTimes(1);
      expect(desktopListeners.size).toBe(1);

      desktopHidden = true;
      for (const cb of desktopListeners) cb(true);
      expect(upstreamListeners.size).toBe(0);

      visibility = "hidden";
      document.dispatchEvent(new Event("visibilitychange"));
      expect(upstreamListeners.size).toBe(0);

      value = 7_000;
      visibility = "visible";
      document.dispatchEvent(new Event("visibilitychange"));
      expect(upstreamSubscribe).toHaveBeenCalledTimes(1);
      expect(listener).not.toHaveBeenCalled();

      desktopHidden = false;
      for (const cb of desktopListeners) cb(false);
      expect(upstreamSubscribe).toHaveBeenCalledTimes(2);
      expect(listener).toHaveBeenCalledTimes(1);
      expect(clock.getSnapshot()).toBe(7_000);

      unsubscribe();
      expect(unsubscribeDesktop).toHaveBeenCalledTimes(1);
      expect(desktopListeners.size).toBe(0);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("defers initial subscription when desktopBridge reports window already hidden", async () => {
    using _timers = fakeTimers({ now: 30_250 });
    let visibility: DocumentVisibilityState = "visible";
    using _visibility = vi
      .spyOn(document, "visibilityState", "get")
      .mockImplementation(() => visibility);

    let desktopHidden = true;
    const desktopListeners = new Set<(hidden: boolean) => void>();
    vi.stubGlobal("desktopBridge", {
      getWindowHiddenState: () => desktopHidden,
      onWindowHiddenStateChange: (listener: (hidden: boolean) => void) => {
        desktopListeners.add(listener);
        return () => {
          desktopListeners.delete(listener);
        };
      },
    });
    try {
      function ClockProbe() {
        const now = useNowSecond(true);
        return <output data-testid="desktop-now">{now}</output>;
      }

      await using screen = await render(<ClockProbe />, { router: false });
      expect(screen.getByTestId("desktop-now").element().textContent).toBe("30000");
      expect(vi.getTimerCount()).toBe(0);

      await act(() => vi.advanceTimersByTime(4_500));
      expect(screen.getByTestId("desktop-now").element().textContent).toBe("30000");
      expect(vi.getTimerCount()).toBe(0);

      desktopHidden = false;
      await act(() => {
        for (const cb of desktopListeners) cb(false);
      });
      expect(screen.getByTestId("desktop-now").element().textContent).toBe("34000");
      expect(vi.getTimerCount()).toBeGreaterThan(0);

      await screen.unmount();
      expect(vi.getTimerCount()).toBe(0);
      expect(desktopListeners.size).toBe(0);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("useNowSecond", () => {
  it("pauses when hidden and catches up immediately when visibility returns", async () => {
    using _timers = fakeTimers({ now: 10_250 });
    let visibility: DocumentVisibilityState = "visible";
    using _visibility = vi
      .spyOn(document, "visibilityState", "get")
      .mockImplementation(() => visibility);

    function ClockProbe({ enabled = true }: { readonly enabled?: boolean }) {
      const now = useNowSecond(enabled);
      return <output data-testid="now">{now}</output>;
    }

    await using screen = await render(<ClockProbe />, { router: false });
    expect(screen.getByTestId("now").element().textContent).toBe("10000");

    await act(() => vi.advanceTimersByTime(750));
    expect(screen.getByTestId("now").element().textContent).toBe("11000");

    visibility = "hidden";
    await act(() => document.dispatchEvent(new Event("visibilitychange")));
    expect(vi.getTimerCount()).toBe(0);

    await act(() => vi.advanceTimersByTime(5_400));
    expect(screen.getByTestId("now").element().textContent).toBe("11000");
    expect(vi.getTimerCount()).toBe(0);

    visibility = "visible";
    await act(() => document.dispatchEvent(new Event("visibilitychange")));
    expect(screen.getByTestId("now").element().textContent).toBe("16000");
    expect(vi.getTimerCount()).toBeGreaterThan(0);

    await act(() => vi.advanceTimersByTime(600));
    expect(screen.getByTestId("now").element().textContent).toBe("17000");

    await screen.unmount();
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("tickTextContent", () => {
  it("stops DOM writes while hidden, catches up immediately on visible, and isolates secondary documents", async () => {
    using _timers = fakeTimers({ now: 20_250 });
    let visibility: DocumentVisibilityState = "visible";
    using _visibility = vi
      .spyOn(document, "visibilityState", "get")
      .mockImplementation(() => visibility);

    const format = vi.fn((nowMs: number) => `${Math.floor(nowMs / 1000)}s`);
    await using screen = await render(
      <span data-testid="ticker" ref={tickTextContent(format, true)} />,
      { router: false },
    );
    const node = screen.getByTestId("ticker").element();
    expect(node.textContent).toBe("20s");
    const callsBeforeHide = format.mock.calls.length;

    visibility = "hidden";
    document.dispatchEvent(new Event("visibilitychange"));
    vi.advanceTimersByTime(8_300);
    expect(format).toHaveBeenCalledTimes(callsBeforeHide);
    expect(node.textContent).toBe("20s");

    visibility = "visible";
    document.dispatchEvent(new Event("visibilitychange"));
    expect(node.textContent).toBe("28s");
    expect(format.mock.calls.length).toBeGreaterThan(callsBeforeHide);

    vi.advanceTimersByTime(450);
    expect(node.textContent).toBe("29s");

    const secondaryDoc = document.implementation.createHTMLDocument("popout");
    let secondaryVisibility: DocumentVisibilityState = "hidden";
    Object.defineProperty(secondaryDoc, "visibilityState", {
      configurable: true,
      get: () => secondaryVisibility,
    });
    const secondarySpan = secondaryDoc.createElement("span");
    secondaryDoc.body.appendChild(secondarySpan);
    const secondaryFormat = vi.fn((nowMs: number) => `sec:${Math.floor(nowMs / 1000)}s`);
    const stopSecondary = tickTextContent(secondaryFormat, true)(secondarySpan);

    expect(secondarySpan.textContent).toBe("sec:29s");
    const secondaryCallsWhileHidden = secondaryFormat.mock.calls.length;
    vi.advanceTimersByTime(3_000);
    expect(node.textContent).toBe("32s");
    expect(secondaryFormat).toHaveBeenCalledTimes(secondaryCallsWhileHidden);
    expect(secondarySpan.textContent).toBe("sec:29s");

    secondaryVisibility = "visible";
    secondaryDoc.dispatchEvent(new Event("visibilitychange"));
    expect(secondarySpan.textContent).toBe("sec:32s");

    stopSecondary?.();
    await screen.unmount();
    expect(vi.getTimerCount()).toBe(0);
  });
});
