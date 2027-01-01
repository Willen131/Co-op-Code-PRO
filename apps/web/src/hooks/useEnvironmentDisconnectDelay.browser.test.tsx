import { Wakeups } from "@coop-code/client-runtime/connection";
import { EnvironmentId, type DesktopBridge } from "@coop-code/contracts";
import { describe, expect, it, vi } from "vite-plus/test";

import { act, fakeTimers, render, stubGlobal } from "../../test/render";
import { useEnvironmentStateHeldFor } from "./useEnvironmentDisconnectDelay";

const first = EnvironmentId.make("env-first");
const second = EnvironmentId.make("env-second");

function Probe(props: { environmentId: EnvironmentId | null }) {
  const held = useEnvironmentStateHeldFor(props.environmentId, 1_000);
  return <output>{held ? "held" : "waiting"}</output>;
}

function stubVisibilityState(initial: DocumentVisibilityState) {
  let current = initial;
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    get: () => current,
  });
  return {
    set(next: DocumentVisibilityState) {
      current = next;
      document.dispatchEvent(new Event("visibilitychange"));
    },
    [Symbol.dispose]() {
      Reflect.deleteProperty(document, "visibilityState");
    },
  };
}

describe("useEnvironmentStateHeldFor", () => {
  it("restarts the delay whenever the environment changes", async () => {
    await using screen = await render(<Probe environmentId={first} />, {
      // A bare hook probe; nothing here navigates.
      router: false,
    });
    using _timers = fakeTimers();
    await screen.rerender(<Probe environmentId={second} />);
    await expect.element(screen.getByText("waiting")).toBeInTheDocument();

    await act(() => vi.advanceTimersByTime(999));
    await expect.element(screen.getByText("waiting")).toBeInTheDocument();

    await act(() => vi.advanceTimersByTime(1));
    await expect.element(screen.getByText("held")).toBeInTheDocument();

    await screen.rerender(<Probe environmentId={null} />);
    await expect.element(screen.getByText("waiting")).toBeInTheDocument();
    await screen.rerender(<Probe environmentId={second} />);
    await expect.element(screen.getByText("waiting")).toBeInTheDocument();
    await act(() => vi.advanceTimersByTime(1_000));
    await expect.element(screen.getByText("held")).toBeInTheDocument();
  });

  it("pauses unfinished countdowns while hidden, preserves held on short hide, and resets on long hide", async () => {
    using visibility = stubVisibilityState("hidden");
    using _timers = fakeTimers();
    await using screen = await render(<Probe environmentId={first} />, { router: false });

    await act(() => vi.advanceTimersByTime(60_000));
    await expect.element(screen.getByText("waiting")).toBeInTheDocument();

    await act(() => visibility.set("visible"));
    await act(() => vi.advanceTimersByTime(999));
    await expect.element(screen.getByText("waiting")).toBeInTheDocument();
    await act(() => vi.advanceTimersByTime(1));
    await expect.element(screen.getByText("held")).toBeInTheDocument();

    // Short hide keeps an already-held state without flickering.
    await act(() => visibility.set("hidden"));
    await act(() => vi.advanceTimersByTime(5_000));
    await act(() => visibility.set("visible"));
    await expect.element(screen.getByText("held")).toBeInTheDocument();

    // Long hide resets to waiting for a fresh grace window.
    await act(() => visibility.set("hidden"));
    await act(() => vi.advanceTimersByTime(Wakeups.LONG_RESUME_HIDDEN_THRESHOLD_MS));
    await act(() => visibility.set("visible"));
    await expect.element(screen.getByText("waiting")).toBeInTheDocument();
    await act(() => vi.advanceTimersByTime(999));
    await expect.element(screen.getByText("waiting")).toBeInTheDocument();
    await act(() => vi.advanceTimersByTime(1));
    await expect.element(screen.getByText("held")).toBeInTheDocument();
  });

  it("restarts the grace window on desktop onNativeResume and cleans up on unmount", async () => {
    const resumeListeners = new Set<(reason: "suspend" | "power") => void>();
    using _desktop = stubGlobal("desktopBridge", {
      onNativeResume: (listener: (reason: "suspend" | "power") => void) => {
        resumeListeners.add(listener);
        return () => resumeListeners.delete(listener);
      },
    } as unknown as DesktopBridge);

    using _timers = fakeTimers();
    {
      await using screen = await render(<Probe environmentId={first} />, { router: false });
      await act(() => vi.advanceTimersByTime(1_000));
      await expect.element(screen.getByText("held")).toBeInTheDocument();
      expect(resumeListeners.size).toBe(1);

      await act(() => {
        for (const l of resumeListeners) l("power");
      });
      await expect.element(screen.getByText("waiting")).toBeInTheDocument();
      await act(() => vi.advanceTimersByTime(999));
      await expect.element(screen.getByText("waiting")).toBeInTheDocument();
      await act(() => vi.advanceTimersByTime(1));
      await expect.element(screen.getByText("held")).toBeInTheDocument();
    }
    expect(resumeListeners.size).toBe(0);
  });
});
