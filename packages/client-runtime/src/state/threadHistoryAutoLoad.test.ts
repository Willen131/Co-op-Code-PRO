import { describe, expect, it } from "vite-plus/test";

import {
  INITIAL_THREAD_HISTORY_AUTO_LOAD_STATE,
  resolveThreadHistoryPrefetchDistance,
  THREAD_HISTORY_MAX_CONSECUTIVE_AUTO_LOADS,
  transitionThreadHistoryAutoLoad,
  type ThreadHistoryAutoLoadBoundary,
  type ThreadHistoryAutoLoadViewport,
} from "./threadHistoryAutoLoad.ts";

const makeViewport = (
  overrides: Partial<ThreadHistoryAutoLoadViewport> = {},
): ThreadHistoryAutoLoadViewport => ({
  scrollOffset: 2_000,
  viewportSize: 800,
  contentSize: 6_000,
  timestampMs: 1_000,
  suppressed: false,
  ...overrides,
});

const makeBoundary = (
  overrides: Partial<ThreadHistoryAutoLoadBoundary> = {},
): ThreadHistoryAutoLoadBoundary => ({
  hasMoreHistory: true,
  loading: false,
  error: null,
  leadingItemId: "item-100",
  gaps: [],
  ...overrides,
});

describe("threadHistoryAutoLoad", () => {
  it("expands prefetch distance with velocity lookahead and caps at max", () => {
    const still = resolveThreadHistoryPrefetchDistance(800, 0, 5_000);
    const fast = resolveThreadHistoryPrefetchDistance(800, 3_000, 5_000);
    const capped = resolveThreadHistoryPrefetchDistance(800, 20_000, 5_000);
    expect(still).toBe(1_000);
    expect(fast).toBeGreaterThan(still);
    expect(capped).toBe(2_400);
  });

  it("ignores prepend-anchored scrollOffset shifts and triggers top load on real upward scroll", () => {
    let { state } = transitionThreadHistoryAutoLoad(INITIAL_THREAD_HISTORY_AUTO_LOAD_STATE, {
      type: "scroll",
      viewport: makeViewport({ scrollOffset: 1_500, contentSize: 6_000, timestampMs: 100 }),
      boundary: makeBoundary(),
    });
    // Prepend grows contentSize by 1000 and anchors scrollOffset by +1000: must NOT count as downward scroll.
    const anchored = transitionThreadHistoryAutoLoad(state, {
      type: "scroll",
      viewport: makeViewport({ scrollOffset: 2_500, contentSize: 7_000, timestampMs: 116 }),
      boundary: makeBoundary({ gaps: [{ seamItemId: "gap-below", offset: 3_400 }] }),
    });
    expect(anchored.effect).toBeNull();
    expect(anchored.state.phase).toBe("idle");

    // Slow upward step still outside prefetch distance does not trigger.
    const slow = transitionThreadHistoryAutoLoad(anchored.state, {
      type: "scroll",
      viewport: makeViewport({ scrollOffset: 2_400, contentSize: 7_000, timestampMs: 416 }),
      boundary: makeBoundary(),
    });
    expect(slow.effect).toBeNull();
    // Fast upward scroll expands lookahead distance and triggers a top load early.
    const triggered = transitionThreadHistoryAutoLoad(slow.state, {
      type: "scroll",
      viewport: makeViewport({ scrollOffset: 1_500, contentSize: 7_000, timestampMs: 466 }),
      boundary: makeBoundary(),
    });
    expect(triggered.effect).toEqual({ type: "load", target: { kind: "top" } });
    expect(triggered.state.phase).toBe("requesting");
  });

  it("caps consecutive auto-loads across requesting -> loading -> settling cycles and pauses on error", () => {
    let state = INITIAL_THREAD_HISTORY_AUTO_LOAD_STATE;
    let loads = 0;
    let leading = 100;
    let time = 1_000;

    const first = transitionThreadHistoryAutoLoad(state, {
      type: "intent-up",
      viewport: makeViewport({ scrollOffset: 200, timestampMs: time }),
      boundary: makeBoundary({ leadingItemId: `item-${leading}` }),
    });
    expect(first.effect).toEqual({ type: "load", target: { kind: "top" } });
    state = first.state;
    loads += 1;

    while (loads <= THREAD_HISTORY_MAX_CONSECUTIVE_AUTO_LOADS) {
      time += 50;
      state = transitionThreadHistoryAutoLoad(state, {
        type: "sync",
        viewport: makeViewport({ scrollOffset: 200, timestampMs: time }),
        boundary: makeBoundary({ leadingItemId: `item-${leading}`, loading: true }),
      }).state;
      leading -= 10;
      time += 50;
      state = transitionThreadHistoryAutoLoad(state, {
        type: "sync",
        viewport: makeViewport({ scrollOffset: 200, timestampMs: time }),
        boundary: makeBoundary({ leadingItemId: `item-${leading}`, loading: false }),
      }).state;
      expect(state.phase).toBe("settling");
      time += 50;
      const settled = transitionThreadHistoryAutoLoad(state, {
        type: "layout-settled",
        viewport: makeViewport({ scrollOffset: 200, timestampMs: time }),
        boundary: makeBoundary({ leadingItemId: `item-${leading}`, loading: false }),
      });
      state = settled.state;
      if (settled.effect !== null) loads += 1;
      else break;
    }
    expect(loads).toBe(THREAD_HISTORY_MAX_CONSECUTIVE_AUTO_LOADS);
    expect(state.phase).toBe("idle");

    const errored = transitionThreadHistoryAutoLoad(state, {
      type: "sync",
      viewport: makeViewport({ timestampMs: time + 50 }),
      boundary: makeBoundary({ error: "network failed" }),
    });
    expect(errored.state.phase).toBe("paused-error");
    expect(errored.effect).toBeNull();
  });
});
