import { describe, expect, it, vi } from "vite-plus/test";

import { act, fakeTimers, render } from "../../test/render";
import { LIVE_REFRESH_MIN_INTERVAL_MS, useLiveRefresh } from "./useLiveRefresh";

function Probe(props: {
  readonly refresh: () => void;
  readonly viewKey: string;
  readonly enabled?: boolean;
  readonly intervalMs?: number | null;
  readonly refreshOnShow?: boolean;
}) {
  useLiveRefresh(props.refresh, {
    key: props.viewKey,
    enabled: props.enabled ?? true,
    ...(props.intervalMs !== undefined ? { intervalMs: props.intervalMs } : {}),
    ...(props.refreshOnShow !== undefined ? { refreshOnShow: props.refreshOnShow } : {}),
  });
  return null;
}

describe("useLiveRefresh", () => {
  it("does not arm a timer without a refresh callback", async () => {
    using _timers = fakeTimers({ now: 1_000_000 });
    using schedule = vi.spyOn(window, "setTimeout");
    function View({ refresh }: { refresh: (() => void) | null }) {
      useLiveRefresh(refresh, { intervalMs: 45_000 });
      return null;
    }
    await using screen = await render(<View refresh={null} />, { router: false });
    expect(schedule.mock.calls.some((call) => call[1] === 45_000)).toBe(false);
    const refresh = vi.fn();
    await screen.rerender(<View refresh={refresh} />);
    await act(() => vi.advanceTimersByTime(45_000));
    expect(refresh).toHaveBeenCalledTimes(1);
    await screen.rerender(<View refresh={null} />);
    await act(() => vi.advanceTimersByTime(90_000));
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it("with refreshOnShow, reads on every show unless it read within the floor", async () => {
    const refresh = vi.fn();
    // The first enable reads the clock.
    using _timers = fakeTimers({ now: 1_000_000 });
    using visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    const probe = (enabled: boolean) => (
      <Probe refresh={refresh} viewKey="show" enabled={enabled} refreshOnShow intervalMs={null} />
    );
    // A bare hook probe; nothing here navigates.
    await using screen = await render(probe(true), { router: false });
    expect(refresh).not.toHaveBeenCalled();
    visibility.mockReturnValue("visible");
    await act(() => document.dispatchEvent(new Event("visibilitychange")));
    expect(refresh).toHaveBeenCalledTimes(1);

    await screen.rerender(probe(false));
    await act(() => vi.advanceTimersByTime(LIVE_REFRESH_MIN_INTERVAL_MS - 1));
    await screen.rerender(probe(true));
    expect(refresh).toHaveBeenCalledTimes(1);

    await screen.rerender(probe(false));
    await act(() => vi.advanceTimersByTime(1));
    await screen.rerender(probe(true));
    expect(refresh).toHaveBeenCalledTimes(2);
  });

  it("with intervalMs null, never refreshes on a timer", async () => {
    const periodic = vi.fn();
    const untimed = vi.fn();
    // The interaction clock starts when the first view mounts.
    using _timers = fakeTimers({ now: 1_000_000 });
    using schedule = vi.spyOn(window, "setTimeout");
    using cancel = vi.spyOn(window, "clearTimeout");
    await using _screen = await render(
      <>
        <Probe refresh={periodic} viewKey="periodic" intervalMs={60_000} />
        <Probe refresh={untimed} viewKey="untimed" intervalMs={null} />
      </>,
      // A bare hook probe; nothing here navigates.
      { router: false },
    );

    // Past the default 5 minute interval, but inside the 6 minute idle cutoff.
    await act(() => vi.advanceTimersByTime(5.5 * 60_000));

    expect(periodic).toHaveBeenCalledTimes(5);
    expect(untimed).not.toHaveBeenCalled();
    const interval = schedule.mock.results.find(
      (_result, i) => schedule.mock.calls[i]?.[1] === 60_000,
    )!.value;
    await act(() => vi.advanceTimersByTime(10 * 60_000));
    expect(cancel).toHaveBeenCalledWith(interval);
    expect(periodic).toHaveBeenCalledTimes(5);
    expect(schedule.mock.calls.filter((call) => call[1] === 60_000)).toHaveLength(6);
    await act(() => document.dispatchEvent(new Event("pointerdown")));
    expect(periodic).toHaveBeenCalledTimes(6);
    await act(() => vi.advanceTimersByTime(60_000));
    expect(periodic).toHaveBeenCalledTimes(7);
  });
});
