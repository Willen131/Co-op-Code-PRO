import { describe, expect, it } from "vite-plus/test";

import {
  MAX_PHYSICS_DT,
  MAX_SQUASH_STRETCH,
  THUMB_DRAG_SCALE,
  THUMB_HOVER_SCALE,
  THUMB_RADIUS,
  THUMB_REST_SCALE,
  TRACK_HEIGHT,
  TRACK_PADDING_X,
  computeAnchorPositions,
  computeFillWidth,
  createSliderPhysicsState,
  findNearestAnchorIndex,
  notifySliderPointerDown,
  stepSliderPhysics,
  syncSliderPhysicsTarget,
  type ReasoningSliderSyncInput,
} from "./reasoningSliderPhysics";

function createDeterministicRng(seed = 0x5eed1234): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function makeInput(overrides: Partial<ReasoningSliderSyncInput> = {}): ReasoningSliderSyncInput {
  return {
    trackWidth: 260,
    levelCount: 4,
    selectedIndex: 1,
    isUltra: false,
    fastMode: false,
    isHovered: false,
    isDragging: false,
    dragPointerX: null,
    ...overrides,
  };
}

describe("reasoningSliderPhysics geometry & adaptive anchors", () => {
  it.each([3, 4, 5, 6])(
    "distributes %i anchors with zero end-cap bleed on both caps",
    (levelCount) => {
      const trackWidth = 260;
      const anchors = computeAnchorPositions(trackWidth, levelCount);
      expect(anchors).toHaveLength(levelCount);
      expect(anchors[0]).toBe(TRACK_PADDING_X);
      expect(anchors[levelCount - 1]).toBe(trackWidth - TRACK_PADDING_X);

      const step = anchors[1]! - anchors[0]!;
      for (let i = 1; i < anchors.length; i += 1) {
        expect(anchors[i]! - anchors[i - 1]!).toBeCloseTo(step, 8);
      }

      expect(anchors[0]! - THUMB_RADIUS).toBeLessThan(0);
      expect(computeFillWidth(trackWidth, anchors[0]!)).toBe(TRACK_PADDING_X);
      expect(anchors[levelCount - 1]! + THUMB_RADIUS).toBeGreaterThan(trackWidth);
      expect(computeFillWidth(trackWidth, anchors[levelCount - 1]!)).toBe(
        trackWidth - TRACK_PADDING_X,
      );
    },
  );

  it("handles single-level midpoint, narrow widths, fill clamping, and nearest anchor overloads", () => {
    expect(computeAnchorPositions(260, 1)).toEqual([130]);
    expect(computeAnchorPositions(10, 4)[0]).toBe(TRACK_PADDING_X);
    expect(computeAnchorPositions(10, 4)[3]).toBe(TRACK_PADDING_X);
    expect(computeFillWidth(260, -12)).toBe(0);
    expect(computeFillWidth(260, 310)).toBe(260);

    const anchors = computeAnchorPositions(260, 4);
    expect(findNearestAnchorIndex(anchors, 160)).toBe(2);
    expect(findNearestAnchorIndex(160, anchors)).toBe(2);
    expect(findNearestAnchorIndex(260, 4, 240)).toBe(3);
  });
});

describe("reasoningSliderPhysics second-order springs & squash/stretch", () => {
  it("clamps oversized dt to MAX_PHYSICS_DT and converges hover, press, and drag springs", () => {
    const input = makeInput({ selectedIndex: 0, isHovered: true });
    const stateClamped = createSliderPhysicsState(
      makeInput({ selectedIndex: 0 }),
      createDeterministicRng(1),
    );
    const stateExact = createSliderPhysicsState(
      makeInput({ selectedIndex: 0 }),
      createDeterministicRng(1),
    );
    syncSliderPhysicsTarget(stateClamped, input);
    syncSliderPhysicsTarget(stateExact, input);

    const snapClamped = stepSliderPhysics(stateClamped, 0.5);
    const snapExact = stepSliderPhysics(stateExact, MAX_PHYSICS_DT);
    expect(snapClamped.thumbScale).toBeCloseTo(snapExact.thumbScale, 10);

    let snap = snapClamped;
    for (let i = 0; i < 60; i += 1) {
      snap = stepSliderPhysics(stateClamped, 0.016);
    }
    expect(snap.thumbScale).toBeCloseTo(THUMB_HOVER_SCALE, 3);
    expect(snap.isSettled).toBe(true);

    notifySliderPointerDown(stateClamped);
    const dipped = stepSliderPhysics(stateClamped, 0.008);
    expect(dipped.thumbScale).toBeLessThan(THUMB_HOVER_SCALE);

    syncSliderPhysicsTarget(
      stateClamped,
      makeInput({ selectedIndex: 0, isHovered: true, isDragging: true, dragPointerX: 96 }),
    );
    for (let i = 0; i < 45; i += 1) {
      snap = stepSliderPhysics(stateClamped, 0.016);
    }
    expect(snap.thumbScale).toBeCloseTo(THUMB_DRAG_SCALE, 3);
    expect(snap.thumbCenterX).toBeGreaterThan(91.5);
    expect(snap.thumbCenterX).toBeLessThan(96);
  });
});

describe("reasoningSliderPhysics squash/stretch cap & Ultra ambient field", () => {
  it("caps squash & stretch at MAX_SQUASH_STRETCH during rapid jumps and settles cleanly", () => {
    const rng = createDeterministicRng(7);
    const state = createSliderPhysicsState(makeInput({ selectedIndex: 0 }), rng);
    syncSliderPhysicsTarget(state, makeInput({ selectedIndex: 3 }));

    let maxObservedStretch = 0;
    let peakScale = THUMB_REST_SCALE;
    let snap = stepSliderPhysics(state, 0.016);
    for (let i = 0; i < 90; i += 1) {
      snap = stepSliderPhysics(state, 0.016);
      const s = snap.thumbScaleX / snap.thumbScale - 1;
      maxObservedStretch = Math.max(maxObservedStretch, s);
      peakScale = Math.max(peakScale, snap.thumbScale);
      expect(s).toBeLessThanOrEqual(MAX_SQUASH_STRETCH + 1e-9);
      expect(snap.thumbScaleY).toBeCloseTo(snap.thumbScale * (1 - s * 0.85), 8);
    }

    expect(maxObservedStretch).toBeGreaterThan(0.015);
    expect(peakScale).toBeGreaterThan(THUMB_REST_SCALE);
    expect(snap.isSettled).toBe(true);
    expect(snap.thumbCenterX).toBe(snap.anchors[3]);
    expect(snap.thumbScale).toBe(THUMB_REST_SCALE);
    expect(snap.thumbScaleX).toBe(THUMB_REST_SCALE);
    expect(snap.thumbScaleY).toBe(THUMB_REST_SCALE);
  });

  it("maintains 14 bounded Ultra ambient dots with zero leftward drift and smooth crest wave", () => {
    const rng = createDeterministicRng(42);
    const state = createSliderPhysicsState(
      makeInput({ selectedIndex: 3, isUltra: true, fastMode: false }),
      rng,
    );
    const initial = stepSliderPhysics(state, 0.016);
    expect(initial.ultraAmbientDots).toHaveLength(14);
    const initialMeanX =
      initial.ultraAmbientDots.reduce((sum, dot) => sum + dot.x, 0) /
      initial.ultraAmbientDots.length;

    let minCrest = 1;
    let maxCrest = 0;
    let latest = initial;
    for (let i = 0; i < 400; i += 1) {
      latest = stepSliderPhysics(state, 0.016);
      minCrest = Math.min(minCrest, latest.ultraCrestRatio);
      maxCrest = Math.max(maxCrest, latest.ultraCrestRatio);
      expect(latest.ultraCrestRatio).toBeGreaterThanOrEqual(0.28 - 1e-9);
      expect(latest.ultraCrestRatio).toBeLessThanOrEqual(0.64 + 1e-9);
      expect(latest.ultraAmbientDots).toHaveLength(14);
      for (const dot of latest.ultraAmbientDots) {
        expect(dot.radius).toBeGreaterThanOrEqual(1.05);
        expect(dot.radius).toBeLessThanOrEqual(2.05);
        expect(dot.y).toBeGreaterThan(dot.radius);
        expect(dot.y).toBeLessThan(TRACK_HEIGHT - dot.radius);
        expect(dot.x).toBeGreaterThan(dot.radius);
        expect(dot.x).toBeLessThan(latest.thumbCenterX);
      }
    }

    const finalMeanX =
      latest.ultraAmbientDots.reduce((sum, dot) => sum + dot.x, 0) / latest.ultraAmbientDots.length;
    expect(Math.abs(finalMeanX - initialMeanX)).toBeLessThan(8);
    expect(maxCrest - minCrest).toBeGreaterThan(0.3);
  });
});

describe("reasoningSliderPhysics fastMode capture queue & bidirectional transitions", () => {
  it("captures normal submerged blue dots into leftward blurring queue and stabilizes fast stream", () => {
    const rng = createDeterministicRng(99);
    const state = createSliderPhysicsState(
      makeInput({ selectedIndex: 3, isUltra: false, fastMode: false }),
      rng,
    );
    const before = stepSliderPhysics(state, 0.016);
    expect(before.submergedDots).toHaveLength(3);
    expect(before.submergedDots[0]?.y).toBe(15);
    expect(before.submergedDots[0]?.radius).toBe(2.35);

    const captured = syncSliderPhysicsTarget(
      state,
      makeInput({ selectedIndex: 3, isUltra: false, fastMode: true }),
    );
    expect(captured.submergedDots).toHaveLength(0);
    expect(captured.fleeingTransitionDots).toHaveLength(3);
    for (let i = 0; i < 3; i += 1) {
      const src = before.submergedDots[i]!;
      const flee = captured.fleeingTransitionDots[i]!;
      expect(flee.kind).toBe("blue");
      expect(flee.x).toBe(src.x);
      expect(flee.y).toBe(src.y);
      expect(flee.radius).toBe(src.radius);
      expect(flee.alpha).toBeCloseTo(src.alpha, 6);
      expect(flee.blurRadius).toBe(0);
    }

    const mid = stepSliderPhysics(state, 0.032);
    expect(mid.fleeingTransitionDots.length).toBeGreaterThan(0);
    for (const dot of mid.fleeingTransitionDots) {
      expect(dot.blurRadius).toBeGreaterThan(0);
      expect(dot.blurRadius).toBeLessThanOrEqual(5.5);
    }
    expect(mid.fastStreamDots[0]!.x).toBeCloseTo(mid.thumbCenterX - 14, 1);

    let steady = mid;
    for (let i = 0; i < 160; i += 1) {
      steady = stepSliderPhysics(state, 0.016);
    }
    expect(steady.fleeingTransitionDots).toHaveLength(0);
    expect(steady.fastStreamDots.length).toBeGreaterThanOrEqual(8);
    expect(steady.fastStreamDots.length).toBeLessThanOrEqual(13);
    for (const dot of steady.fastStreamDots) {
      expect(dot.radius).toBeGreaterThanOrEqual(0.95);
      expect(dot.radius).toBeLessThanOrEqual(2.1);
    }

    const turnedOff = syncSliderPhysicsTarget(
      state,
      makeInput({ selectedIndex: 3, isUltra: false, fastMode: false }),
    );
    expect(turnedOff.fastStreamDots.length).toBeGreaterThanOrEqual(8);
    expect(turnedOff.submergedDots).toHaveLength(0);

    const fadingBack = stepSliderPhysics(state, 0.032);
    expect(fadingBack.fastStreamDots.length).toBeGreaterThan(0);
    expect(fadingBack.submergedDots).toHaveLength(3);
    expect(fadingBack.submergedDots[0]!.alpha).toBeGreaterThan(0);
    expect(fadingBack.submergedDots[0]!.alpha).toBeLessThan(0.5);

    let drained = fadingBack;
    for (let i = 0; i < 240; i += 1) {
      drained = stepSliderPhysics(state, 0.016);
    }
    expect(drained.fastStreamDots).toHaveLength(0);
    expect(drained.submergedDots).toHaveLength(3);
    expect(drained.submergedDots[0]!.alpha).toBe(1);
    expect(drained.isSettled).toBe(true);
  });

  it("captures all 14 instantaneous Ultra oscillating white dots when fastMode enables", () => {
    const rng = createDeterministicRng(2026);
    const state = createSliderPhysicsState(
      makeInput({ selectedIndex: 3, isUltra: true, fastMode: false }),
      rng,
    );
    let before = stepSliderPhysics(state, 0.016);
    for (let i = 0; i < 25; i += 1) {
      before = stepSliderPhysics(state, 0.016);
    }
    expect(before.ultraAmbientDots).toHaveLength(14);

    const captured = syncSliderPhysicsTarget(
      state,
      makeInput({ selectedIndex: 3, isUltra: true, fastMode: true }),
    );
    expect(captured.ultraAmbientDots).toHaveLength(0);
    expect(captured.fleeingTransitionDots).toHaveLength(14);
    for (let i = 0; i < 14; i += 1) {
      const src = before.ultraAmbientDots[i]!;
      const flee = captured.fleeingTransitionDots[i]!;
      expect(flee.kind).toBe("white");
      expect(flee.x).toBeCloseTo(src.x, 8);
      expect(flee.y).toBeCloseTo(src.y, 8);
      expect(flee.radius).toBe(src.radius);
      expect(flee.alpha).toBeCloseTo(src.alpha, 8);
    }
  });
});
