import {
  MAX_PHYSICS_DT,
  MAX_SQUASH_STRETCH,
  SCALE_SPRING_DAMPING,
  SCALE_SPRING_STIFFNESS,
  THUMB_DRAG_SCALE,
  THUMB_HOVER_SCALE,
  THUMB_RADIUS,
  THUMB_REST_SCALE,
  TRACK_HEIGHT,
  TRACK_PADDING_X,
  TRACK_RADIUS,
  type FastStreamDot,
  type FleeingTransitionDot,
  type InternalFastStreamDot,
  type ReasoningSliderFrameSnapshot,
  type ReasoningSliderPhysicsState,
  type ReasoningSliderSyncInput,
  type SubmergedAnchorDot,
  type UltraAmbientDot,
  type UltraAmbientSeed,
} from "./reasoningSliderPhysics.types";

export * from "./reasoningSliderPhysics.types";

const TRACK_CENTER_Y = TRACK_HEIGHT * 0.5;
const ULTRA_AMBIENT_COUNT = 14;
const SUBMERGED_DOT_RADIUS = 2.35;
const X_SNAP_STIFFNESS = 460;
const X_SNAP_DAMPING = 32;
const X_DRAG_STIFFNESS = 1050;
const X_DRAG_DAMPING = 58;
const POINTER_DOWN_SCALE_IMPULSE = -2.2;
const LEVEL_JUMP_SCALE_IMPULSE = 1.6;
const FLEEING_ACCEL_X = -270;
const FAST_SPAWN_OFFSET_X = 14;
const FAST_AVG_SPEED = 86;
const FAST_TARGET_DENSITY = 10.5;
const FAST_MAX_ACTIVE = 13;

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

export function computeAnchorPositions(trackWidth: number, count: number): ReadonlyArray<number> {
  const safeWidth = Math.max(0, trackWidth);
  const startX = TRACK_PADDING_X;
  const endX = Math.max(TRACK_PADDING_X, safeWidth - TRACK_PADDING_X);
  if (count <= 1) {
    return [(startX + endX) * 0.5];
  }
  const anchors: number[] = [];
  for (let i = 0; i < count; i += 1) {
    if (i === 0) {
      anchors.push(startX);
    } else if (i === count - 1) {
      anchors.push(endX);
    } else {
      anchors.push(startX + ((endX - startX) * i) / (count - 1));
    }
  }
  return anchors;
}

export function computeFillWidth(trackWidth: number, thumbCenterX: number): number {
  return Math.max(0, Math.min(trackWidth, thumbCenterX));
}

export function findNearestAnchorIndex(anchors: ReadonlyArray<number>, pointerX: number): number;
export function findNearestAnchorIndex(pointerX: number, anchors: ReadonlyArray<number>): number;
export function findNearestAnchorIndex(
  trackWidth: number,
  levelCount: number,
  pointerX: number,
): number;
export function findNearestAnchorIndex(
  first: ReadonlyArray<number> | number,
  second: ReadonlyArray<number> | number,
  third?: number,
): number {
  let anchors: ReadonlyArray<number>;
  let pointerX: number;
  if (typeof third === "number") {
    anchors = computeAnchorPositions(first as number, second as number);
    pointerX = third;
  } else if (typeof first === "number") {
    pointerX = first;
    anchors = second as ReadonlyArray<number>;
  } else {
    anchors = first;
    pointerX = second as number;
  }
  if (anchors.length === 0) {
    return 0;
  }
  let bestIndex = 0;
  let bestDistance = Math.abs(anchors[0]! - pointerX);
  for (let i = 1; i < anchors.length; i += 1) {
    const distance = Math.abs(anchors[i]! - pointerX);
    if (distance < bestDistance) {
      bestDistance = distance;
      bestIndex = i;
    }
  }
  return bestIndex;
}

function leftPillWallX(y: number, margin: number): number {
  const dy = Math.abs(y - TRACK_CENTER_Y);
  const innerRadius = Math.max(1, TRACK_RADIUS - margin);
  if (dy >= innerRadius) {
    return TRACK_RADIUS;
  }
  return TRACK_RADIUS - Math.sqrt(innerRadius * innerRadius - dy * dy);
}

function clampInsidePill(
  x: number,
  y: number,
  radius: number,
  trackWidth: number,
  maxRightX: number,
): { x: number; y: number } {
  const margin = radius + 1.8;
  const minX = margin + 1.5;
  const rightCapLimit = Math.max(minX, trackWidth - margin - 1.5);
  const clampedX = clamp(x, minX, Math.max(minX, Math.min(maxRightX, rightCapLimit)));
  const innerRadius = Math.max(1, TRACK_RADIUS - margin);
  let halfChord = innerRadius;
  if (clampedX < TRACK_RADIUS) {
    const dx = TRACK_RADIUS - clampedX;
    halfChord = dx >= innerRadius ? 0 : Math.sqrt(innerRadius * innerRadius - dx * dx);
  } else if (clampedX > trackWidth - TRACK_RADIUS) {
    const dx = clampedX - (trackWidth - TRACK_RADIUS);
    halfChord = dx >= innerRadius ? 0 : Math.sqrt(innerRadius * innerRadius - dx * dx);
  }
  return {
    x: clampedX,
    y: clamp(y, TRACK_CENTER_Y - halfChord, TRACK_CENTER_Y + halfChord),
  };
}

function createUltraSeeds(rng: () => number): ReadonlyArray<UltraAmbientSeed> {
  const seeds: UltraAmbientSeed[] = [];
  for (let i = 0; i < ULTRA_AMBIENT_COUNT; i += 1) {
    seeds.push({
      id: i,
      uRatio: (i + 0.25 + rng() * 0.5) / ULTRA_AMBIENT_COUNT,
      baseY: TRACK_CENTER_Y + (rng() - 0.5) * 10,
      radius: 1.05 + rng() * 1.0,
      baseAlpha: 0.48 + rng() * 0.34,
      ampX: 4.5 + rng() * 5.5,
      ampY: 2.4 + rng() * 2.2,
      freqX1: 1.15 + rng() * 0.85,
      freqX2: 2.25 + rng() * 1.25,
      freqY1: 1.3 + rng() * 0.95,
      freqY2: 2.5 + rng() * 1.35,
      phaseX1: rng() * Math.PI * 2,
      phaseX2: rng() * Math.PI * 2,
      phaseY1: rng() * Math.PI * 2,
      phaseY2: rng() * Math.PI * 2,
    });
  }
  return seeds;
}

function computeSubmergedDots(
  state: ReasoningSliderPhysicsState,
): ReadonlyArray<SubmergedAnchorDot> {
  if (state.submergedPresence <= 0.005) {
    return [];
  }
  const dots: SubmergedAnchorDot[] = [];
  for (let i = 0; i < state.anchors.length; i += 1) {
    const anchorX = state.anchors[i]!;
    const coverage = clamp((state.thumbCenterX - 8 - anchorX) / 10, 0, 1);
    const alpha = coverage * state.submergedPresence;
    if (alpha > 0.01) {
      dots.push({ index: i, x: anchorX, y: TRACK_CENTER_Y, radius: SUBMERGED_DOT_RADIUS, alpha });
    }
  }
  return dots;
}

function computeUltraAmbientDots(
  state: ReasoningSliderPhysicsState,
): ReadonlyArray<UltraAmbientDot> {
  if (state.ultraPresence <= 0.005) {
    return [];
  }
  const maxRightX = state.thumbCenterX - THUMB_RADIUS * 0.78;
  const minLeftX = 8.5;
  if (maxRightX <= minLeftX) {
    return [];
  }
  const t = state.elapsedTime;
  const dots: UltraAmbientDot[] = [];
  for (const seed of state.ultraSeeds) {
    const baseX = minLeftX + seed.uRatio * (maxRightX - minLeftX);
    const rawX =
      baseX +
      seed.ampX *
        (0.65 * Math.sin(t * seed.freqX1 + seed.phaseX1) +
          0.35 * Math.sin(t * seed.freqX2 + seed.phaseX2));
    const rawY =
      seed.baseY +
      seed.ampY *
        (0.65 * Math.sin(t * seed.freqY1 + seed.phaseY1) +
          0.35 * Math.cos(t * seed.freqY2 + seed.phaseY2));
    const pos = clampInsidePill(rawX, rawY, seed.radius, state.trackWidth, maxRightX);
    const twinkle = 0.86 + 0.14 * Math.sin(t * seed.freqX1 + seed.phaseY2);
    const alpha = clamp(seed.baseAlpha * twinkle * state.ultraPresence, 0, 1);
    if (alpha > 0.01) {
      dots.push({ id: seed.id, x: pos.x, y: pos.y, radius: seed.radius, alpha });
    }
  }
  return dots;
}

function computeFastStreamAlpha(dot: InternalFastStreamDot, thumbCenterX: number): number {
  const fadeIn = clamp(dot.age / 0.06, 0.28, 1);
  const wallX = leftPillWallX(dot.y, dot.radius + 2.5);
  const leftFade = clamp((dot.x - wallX) / 18, 0, 1);
  const rightClip = clamp((thumbCenterX - 8 - dot.x) / 8, 0, 1);
  return clamp(dot.peakAlpha * fadeIn * leftFade * rightClip, 0, 1);
}

function spawnFastStreamDot(state: ReasoningSliderPhysicsState, customX?: number): void {
  const spawnX = state.thumbCenterX - FAST_SPAWN_OFFSET_X;
  const y = clamp(TRACK_CENTER_Y + (state.rng() - 0.5) * 13.5, 7.5, 22.5);
  const radius = 0.95 + state.rng() * 1.15;
  const wallX = leftPillWallX(y, radius + 2.5);
  const x = customX ?? spawnX;
  if (x <= wallX + 2) {
    return;
  }
  state.fastStreamDots.push({
    id: state.nextParticleId++,
    x,
    y,
    radius,
    vx: -(64 + state.rng() * 44),
    peakAlpha: 0.62 + state.rng() * 0.3,
    age: customX !== undefined ? 0.12 : 0,
  });
}

function preseedFastStream(state: ReasoningSliderPhysicsState): void {
  const spawnX = state.thumbCenterX - FAST_SPAWN_OFFSET_X;
  const minX = 9;
  if (spawnX <= minX + 8) {
    return;
  }
  const seedCount = 10;
  for (let i = 0; i < seedCount; i += 1) {
    const frac = (i + 0.2 + state.rng() * 0.6) / seedCount;
    spawnFastStreamDot(state, minX + frac * (spawnX - minX));
  }
}

function resolveTargets(state: ReasoningSliderPhysicsState) {
  const scaleTarget = state.isDragging
    ? THUMB_DRAG_SCALE
    : state.isHovered
      ? THUMB_HOVER_SCALE
      : THUMB_REST_SCALE;
  const safeIndex = clamp(state.selectedIndex, 0, Math.max(0, state.anchors.length - 1));
  const anchorX = state.anchors[safeIndex] ?? TRACK_PADDING_X;
  let targetX = anchorX;
  if (state.isDragging && state.dragPointerX !== null && state.anchors.length > 0) {
    const firstX = state.anchors[0]!;
    const lastX = state.anchors[state.anchors.length - 1]!;
    const clampedPointer = clamp(state.dragPointerX, firstX, lastX);
    const nearestIdx = findNearestAnchorIndex(state.anchors, clampedPointer);
    const nearestX = state.anchors[nearestIdx]!;
    const spacing = state.anchors.length > 1 ? (lastX - firstX) / (state.anchors.length - 1) : 40;
    const magnetRadius = Math.min(22, Math.max(8, spacing * 0.38));
    const delta = nearestX - clampedPointer;
    const pull =
      Math.abs(delta) < magnetRadius ? delta * 0.28 * (1 - Math.abs(delta) / magnetRadius) : 0;
    targetX = clamp(clampedPointer + pull, firstX, lastX);
  }
  return {
    scaleTarget,
    targetX,
    targetSubmerged: !state.fastMode && !state.isUltra ? 1 : 0,
    targetUltra: !state.fastMode && state.isUltra ? 1 : 0,
  };
}

function captureFleeingDots(state: ReasoningSliderPhysicsState): void {
  if (state.isUltra) {
    for (const dot of computeUltraAmbientDots(state)) {
      state.fleeingTransitionDots.push({
        id: state.nextParticleId++,
        x: dot.x,
        y: dot.y,
        radius: dot.radius,
        initialAlpha: dot.alpha,
        blurRadius: 0,
        alpha: dot.alpha,
        vx: -(50 + state.rng() * 40),
        ax: FLEEING_ACCEL_X,
        age: 0,
        lifetime: 0.43 + state.rng() * 0.04,
        kind: "white",
      });
    }
    state.ultraPresence = 0;
  } else {
    for (const dot of computeSubmergedDots(state)) {
      state.fleeingTransitionDots.push({
        id: state.nextParticleId++,
        x: dot.x,
        y: dot.y,
        radius: dot.radius,
        initialAlpha: dot.alpha,
        blurRadius: 0,
        alpha: dot.alpha,
        vx: -(50 + state.rng() * 40),
        ax: FLEEING_ACCEL_X,
        age: 0,
        lifetime: 0.43 + state.rng() * 0.04,
        kind: "blue",
      });
    }
    state.submergedPresence = 0;
  }
  state.fastSpawnTimer = 0;
}

function evaluateSettled(state: ReasoningSliderPhysicsState): boolean {
  const { scaleTarget, targetX, targetSubmerged, targetUltra } = resolveTargets(state);
  const hasContinuousMotion =
    state.isUltra || (state.fastMode && state.thumbCenterX - FAST_SPAWN_OFFSET_X > 10);
  const springsQuiet =
    Math.abs(state.thumbCenterX - targetX) < 0.05 &&
    Math.abs(state.xVelocity) < 0.5 &&
    Math.abs(state.thumbScale - scaleTarget) < 0.0015 &&
    Math.abs(state.scaleVelocity) < 0.01;
  const fadesQuiet =
    Math.abs(state.submergedPresence - targetSubmerged) < 0.005 &&
    Math.abs(state.ultraPresence - targetUltra) < 0.005;
  const particlesQuiet =
    state.fleeingTransitionDots.length === 0 && state.fastStreamDots.length === 0;
  return !hasContinuousMotion && !state.isDragging && springsQuiet && fadesQuiet && particlesQuiet;
}

function buildSnapshot(state: ReasoningSliderPhysicsState): ReasoningSliderFrameSnapshot {
  const stretch = Math.min(MAX_SQUASH_STRETCH, Math.abs(state.xVelocity) * 0.000065);
  const thumbScaleX = state.thumbScale * (1 + stretch);
  const thumbScaleY = state.thumbScale * (1 - stretch * 0.85);
  const ultraCrestRatio = 0.46 + 0.18 * Math.sin(state.ultraPhase);
  const fleeingTransitionDots: FleeingTransitionDot[] = [];
  for (const dot of state.fleeingTransitionDots) {
    if (dot.alpha > 0.004) {
      fleeingTransitionDots.push({
        id: dot.id,
        x: dot.x,
        y: dot.y,
        radius: dot.radius,
        blurRadius: dot.blurRadius,
        alpha: dot.alpha,
        kind: dot.kind,
      });
    }
  }
  const fastStreamDots: FastStreamDot[] = [];
  for (const dot of state.fastStreamDots) {
    const alpha = computeFastStreamAlpha(dot, state.thumbCenterX);
    if (alpha > 0.004) {
      fastStreamDots.push({ id: dot.id, x: dot.x, y: dot.y, radius: dot.radius, alpha });
    }
  }
  return {
    trackWidth: state.trackWidth,
    anchors: state.anchors,
    thumbCenterX: state.thumbCenterX,
    fillWidth: computeFillWidth(state.trackWidth, state.thumbCenterX),
    thumbScale: state.thumbScale,
    thumbScaleX,
    thumbScaleY,
    ultraCrestRatio,
    submergedDots: computeSubmergedDots(state),
    ultraAmbientDots: computeUltraAmbientDots(state),
    fleeingTransitionDots,
    fastStreamDots,
    isSettled: state.isSettled,
  };
}

export function createSliderPhysicsState(
  initial?: Partial<ReasoningSliderSyncInput>,
  rng: () => number = Math.random,
): ReasoningSliderPhysicsState {
  const trackWidth = initial?.trackWidth ?? 0;
  const levelCount = initial?.levelCount ?? 4;
  const anchors = computeAnchorPositions(trackWidth, levelCount);
  const selectedIndex = clamp(initial?.selectedIndex ?? 0, 0, Math.max(0, anchors.length - 1));
  const isUltra = initial?.isUltra ?? false;
  const fastMode = initial?.fastMode ?? false;
  const isHovered = initial?.isHovered ?? false;
  const isDragging = initial?.isDragging ?? false;
  const state: ReasoningSliderPhysicsState = {
    initialized: trackWidth > 0,
    trackWidth,
    levelCount,
    selectedIndex,
    isUltra,
    fastMode,
    isHovered,
    isDragging,
    dragPointerX: initial?.dragPointerX ?? null,
    anchors,
    thumbCenterX: anchors[selectedIndex] ?? TRACK_PADDING_X,
    xVelocity: 0,
    thumbScale: isDragging ? THUMB_DRAG_SCALE : isHovered ? THUMB_HOVER_SCALE : THUMB_REST_SCALE,
    scaleVelocity: 0,
    elapsedTime: 0,
    ultraPhase: 0,
    submergedPresence: !fastMode && !isUltra ? 1 : 0,
    ultraPresence: !fastMode && isUltra ? 1 : 0,
    fastSpawnTimer: 0,
    nextParticleId: 1,
    ultraSeeds: createUltraSeeds(rng),
    fleeingTransitionDots: [],
    fastStreamDots: [],
    rng,
    isSettled: true,
  };
  if (state.initialized && fastMode) {
    preseedFastStream(state);
  }
  state.isSettled = evaluateSettled(state);
  return state;
}

export function notifySliderPointerDown(
  state: ReasoningSliderPhysicsState,
  _pointerX?: number,
): void {
  state.scaleVelocity = Math.max(
    -4.5,
    Math.min(POINTER_DOWN_SCALE_IMPULSE, state.scaleVelocity + POINTER_DOWN_SCALE_IMPULSE),
  );
  state.isSettled = false;
}

export function syncSliderPhysicsTarget(
  state: ReasoningSliderPhysicsState,
  input: ReasoningSliderSyncInput,
  rng?: () => number,
): ReasoningSliderFrameSnapshot {
  if (rng) {
    state.rng = rng;
  }
  const nextAnchors = computeAnchorPositions(input.trackWidth, input.levelCount);
  const nextIndex = clamp(input.selectedIndex, 0, Math.max(0, nextAnchors.length - 1));
  if (!state.initialized && input.trackWidth > 0) {
    state.initialized = true;
    state.trackWidth = input.trackWidth;
    state.levelCount = input.levelCount;
    state.anchors = nextAnchors;
    state.selectedIndex = nextIndex;
    state.isUltra = input.isUltra;
    state.fastMode = input.fastMode;
    state.isHovered = input.isHovered;
    state.isDragging = input.isDragging;
    state.dragPointerX = input.dragPointerX;
    state.thumbCenterX = nextAnchors[nextIndex] ?? TRACK_PADDING_X;
    state.xVelocity = 0;
    state.submergedPresence = !input.fastMode && !input.isUltra ? 1 : 0;
    state.ultraPresence = !input.fastMode && input.isUltra ? 1 : 0;
    if (input.fastMode) {
      preseedFastStream(state);
    }
    state.isSettled = evaluateSettled(state);
    return buildSnapshot(state);
  }
  if (state.initialized && !state.fastMode && input.fastMode) {
    captureFleeingDots(state);
  }
  if (
    input.trackWidth !== state.trackWidth &&
    state.isSettled &&
    !input.isDragging &&
    nextIndex === state.selectedIndex
  ) {
    state.thumbCenterX = nextAnchors[nextIndex] ?? TRACK_PADDING_X;
  } else if (state.initialized && nextIndex !== state.selectedIndex) {
    state.scaleVelocity = Math.min(
      4.0,
      Math.max(LEVEL_JUMP_SCALE_IMPULSE, state.scaleVelocity + LEVEL_JUMP_SCALE_IMPULSE),
    );
  }
  state.trackWidth = input.trackWidth;
  state.levelCount = input.levelCount;
  state.anchors = nextAnchors;
  state.selectedIndex = nextIndex;
  state.isUltra = input.isUltra;
  state.fastMode = input.fastMode;
  state.isHovered = input.isHovered;
  state.isDragging = input.isDragging;
  state.dragPointerX = input.dragPointerX;
  state.isSettled = evaluateSettled(state);
  return buildSnapshot(state);
}

export function stepSliderPhysics(
  state: ReasoningSliderPhysicsState,
  rawDt: number,
  rng?: () => number,
): ReasoningSliderFrameSnapshot {
  if (rng) {
    state.rng = rng;
  }
  const dt = Number.isFinite(rawDt) ? clamp(rawDt, 0, MAX_PHYSICS_DT) : 0;
  if (dt > 0) {
    state.elapsedTime += dt;
    state.ultraPhase += dt * 1.65;
    const { scaleTarget, targetX, targetSubmerged, targetUltra } = resolveTargets(state);
    const subSteps = Math.max(1, Math.ceil(dt / 0.008));
    const subDt = dt / subSteps;
    const xStiffness = state.isDragging ? X_DRAG_STIFFNESS : X_SNAP_STIFFNESS;
    const xDamping = state.isDragging ? X_DRAG_DAMPING : X_SNAP_DAMPING;
    for (let s = 0; s < subSteps; s += 1) {
      const xForce = (targetX - state.thumbCenterX) * xStiffness - state.xVelocity * xDamping;
      state.xVelocity += xForce * subDt;
      state.thumbCenterX += state.xVelocity * subDt;
      const scaleForce =
        (scaleTarget - state.thumbScale) * SCALE_SPRING_STIFFNESS -
        state.scaleVelocity * SCALE_SPRING_DAMPING;
      state.scaleVelocity += scaleForce * subDt;
      state.thumbScale = Math.max(0.7, state.thumbScale + state.scaleVelocity * subDt);
    }
    const presenceStep = dt / 0.24;
    state.submergedPresence += clamp(
      targetSubmerged - state.submergedPresence,
      -presenceStep,
      presenceStep,
    );
    state.ultraPresence += clamp(targetUltra - state.ultraPresence, -presenceStep, presenceStep);

    for (let i = state.fleeingTransitionDots.length - 1; i >= 0; i -= 1) {
      const dot = state.fleeingTransitionDots[i]!;
      dot.age += dt;
      dot.x += dot.vx * dt + 0.5 * dot.ax * dt * dt;
      dot.vx += dot.ax * dt;
      const progress = clamp(dot.age / dot.lifetime, 0, 1);
      dot.blurRadius = 5.5 * progress;
      const edgeFade = clamp((dot.x + 4) / 10, 0, 1);
      dot.alpha = dot.initialAlpha * (1 - progress) * edgeFade;
      if (
        dot.age >= dot.lifetime ||
        dot.alpha <= 0.004 ||
        dot.x + dot.radius + dot.blurRadius < 0
      ) {
        state.fleeingTransitionDots.splice(i, 1);
      }
    }

    for (let i = state.fastStreamDots.length - 1; i >= 0; i -= 1) {
      const dot = state.fastStreamDots[i]!;
      dot.age += dt;
      dot.x += dot.vx * dt;
      const wallX = leftPillWallX(dot.y, dot.radius + 2.5);
      if (dot.x <= wallX || dot.x > state.thumbCenterX - 6) {
        state.fastStreamDots.splice(i, 1);
      }
    }

    const spawnX = state.thumbCenterX - FAST_SPAWN_OFFSET_X;
    const travelDist = spawnX - 6;
    if (state.fastMode && travelDist > 10) {
      state.fastSpawnTimer -= dt;
      if (state.fastSpawnTimer <= 0 && state.fastStreamDots.length < FAST_MAX_ACTIVE) {
        spawnFastStreamDot(state);
        const avgLifetime = travelDist / FAST_AVG_SPEED;
        const rampBoost = state.fastStreamDots.length < 8 ? 0.68 : 1;
        const baseInterval = clamp((avgLifetime / FAST_TARGET_DENSITY) * rampBoost, 0.055, 0.28);
        state.fastSpawnTimer = Math.max(
          baseInterval * 0.5,
          state.fastSpawnTimer + baseInterval * (0.88 + state.rng() * 0.24),
        );
      }
    }

    const nextSettled = evaluateSettled(state);
    if (nextSettled) {
      state.thumbCenterX = targetX;
      state.xVelocity = 0;
      state.thumbScale = scaleTarget;
      state.scaleVelocity = 0;
      state.submergedPresence = targetSubmerged;
      state.ultraPresence = targetUltra;
    }
    state.isSettled = nextSettled;
  }
  return buildSnapshot(state);
}
