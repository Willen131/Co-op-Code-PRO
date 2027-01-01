import { observeIntersection } from "~/lib/observeIntersection";
import { observeResize } from "~/lib/observeResize";
import {
  THUMB_RADIUS,
  TRACK_HEIGHT,
  TRACK_RADIUS,
  createSliderPhysicsState,
  findNearestAnchorIndex,
  notifySliderPointerDown,
  stepSliderPhysics,
  syncSliderPhysicsTarget,
  type ReasoningSliderFrameSnapshot,
  type ReasoningSliderSyncInput,
} from "./reasoningSliderPhysics";

const CANVAS_HEIGHT = 48;
const CANVAS_BLEED_X = 14;

const TRACK_TOP = (CANVAS_HEIGHT - TRACK_HEIGHT) / 2;
const DEFAULT_TRACK_WIDTH = 260;

export interface SliderExternalProps {
  readonly levelCount: number;
  readonly selectedIndex: number;
  readonly isUltra: boolean;
  readonly fastMode: boolean;
}

export interface ReasoningCanvasController {
  readonly syncProps: (props: SliderExternalProps) => void;
  readonly setHover: (hovered: boolean) => void;
  readonly pointerDown: (localX: number) => number;
  readonly pointerMove: (localX: number) => number | null;
  readonly pointerUp: (localX: number | null) => number | null;
  readonly destroy: () => void;
}

function traceRoundedTrack(ctx: CanvasRenderingContext2D, width: number): void {
  const radius = Math.min(TRACK_RADIUS, Math.max(0, width * 0.5));
  ctx.beginPath();
  ctx.roundRect(0, 0, Math.max(0, width), TRACK_HEIGHT, radius);
}

function drawParticles(
  ctx: CanvasRenderingContext2D,
  snapshot: ReasoningSliderFrameSnapshot,
  isDark: boolean,
): void {
  ctx.fillStyle = isDark ? "rgba(255, 255, 255, 0.28)" : "rgba(15, 23, 42, 0.22)";
  for (const anchorX of snapshot.anchors) {
    if (anchorX <= snapshot.thumbCenterX + 2) continue;
    ctx.beginPath();
    ctx.arc(anchorX, TRACK_RADIUS, 2.25, 0, Math.PI * 2);
    ctx.fill();
  }

  for (const dot of snapshot.submergedDots) {
    if (dot.alpha <= 0.005) continue;
    ctx.fillStyle = `rgba(14, 46, 108, ${(0.58 * dot.alpha).toFixed(4)})`;
    ctx.beginPath();
    ctx.arc(dot.x, dot.y, dot.radius, 0, Math.PI * 2);
    ctx.fill();
  }

  for (const dot of snapshot.ultraAmbientDots) {
    if (dot.alpha <= 0.005) continue;
    ctx.fillStyle = `rgba(255, 255, 255, ${(0.18 * dot.alpha).toFixed(4)})`;
    ctx.beginPath();
    ctx.arc(dot.x, dot.y, dot.radius * 1.65, 0, Math.PI * 2);
    ctx.fill();
    ctx.fillStyle = `rgba(255, 255, 255, ${(0.86 * dot.alpha).toFixed(4)})`;
    ctx.beginPath();
    ctx.arc(dot.x, dot.y, dot.radius, 0, Math.PI * 2);
    ctx.fill();
  }

  for (const dot of snapshot.fleeingTransitionDots) {
    if (dot.alpha <= 0.005) continue;
    const outerRadius = Math.max(dot.radius + dot.blurRadius, dot.radius + 0.5);
    const rgb = dot.kind === "blue" ? "14, 46, 108" : "255, 255, 255";
    const coreScale = dot.kind === "blue" ? 0.62 : 0.9;
    const midScale = dot.kind === "blue" ? 0.32 : 0.42;
    const midStop = Math.min(0.85, Math.max(0.15, dot.radius / outerRadius));
    const feather = ctx.createRadialGradient(dot.x, dot.y, 0, dot.x, dot.y, outerRadius);
    feather.addColorStop(0, `rgba(${rgb}, ${(coreScale * dot.alpha).toFixed(4)})`);
    feather.addColorStop(midStop, `rgba(${rgb}, ${(midScale * dot.alpha).toFixed(4)})`);
    feather.addColorStop(1, `rgba(${rgb}, 0)`);
    ctx.fillStyle = feather;
    ctx.beginPath();
    ctx.arc(dot.x, dot.y, outerRadius, 0, Math.PI * 2);
    ctx.fill();
  }

  ctx.shadowBlur = 0;
  ctx.shadowColor = "transparent";
  for (const dot of snapshot.fastStreamDots) {
    if (dot.alpha <= 0.005) continue;
    ctx.fillStyle = `rgba(255, 255, 255, ${Math.min(1, dot.alpha).toFixed(4)})`;
    ctx.beginPath();
    ctx.arc(dot.x, dot.y, dot.radius, 0, Math.PI * 2);
    ctx.fill();
  }
}

function drawSliderFrame(
  canvas: HTMLCanvasElement,
  snapshot: ReasoningSliderFrameSnapshot,
  isUltra: boolean,
  isDark: boolean,
): void {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;

  const dpr = Math.max(1, canvas.ownerDocument.defaultView?.devicePixelRatio ?? 1);
  const logicalWidth = Math.max(1, snapshot.trackWidth) + CANVAS_BLEED_X * 2;
  const physicalWidth = Math.round(logicalWidth * dpr);
  const physicalHeight = Math.round(CANVAS_HEIGHT * dpr);
  if (canvas.width !== physicalWidth || canvas.height !== physicalHeight) {
    canvas.width = physicalWidth;
    canvas.height = physicalHeight;
    canvas.style.width = `${logicalWidth}px`;
    canvas.style.height = `${CANVAS_HEIGHT}px`;
  }

  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, logicalWidth, CANVAS_HEIGHT);

  ctx.save();
  ctx.translate(CANVAS_BLEED_X, TRACK_TOP);

  traceRoundedTrack(ctx, snapshot.trackWidth);
  ctx.fillStyle = isDark ? "rgba(255, 255, 255, 0.088)" : "rgba(15, 23, 42, 0.075)";
  ctx.fill();
  ctx.strokeStyle = isDark ? "rgba(255, 255, 255, 0.05)" : "rgba(15, 23, 42, 0.05)";
  ctx.lineWidth = 1;
  ctx.stroke();

  ctx.save();
  traceRoundedTrack(ctx, snapshot.trackWidth);
  ctx.clip();

  if (snapshot.fillWidth > 0.1) {
    const gradientSpan = Math.max(1, snapshot.fillWidth);
    const fillGradient = ctx.createLinearGradient(0, 0, gradientSpan, 0);
    if (isUltra) {
      const crest = Math.min(0.64, Math.max(0.28, snapshot.ultraCrestRatio));
      fillGradient.addColorStop(0, "#2466f2");
      fillGradient.addColorStop(Math.max(0.08, crest * 0.52), "#5a72fa");
      fillGradient.addColorStop(crest, "#a982ff");
      fillGradient.addColorStop(1, "#8448f5");
    } else {
      fillGradient.addColorStop(0, "#2b74f8");
      fillGradient.addColorStop(1, "#4596ff");
    }
    ctx.fillStyle = fillGradient;
    ctx.fillRect(0, 0, snapshot.fillWidth, TRACK_HEIGHT);
  }

  drawParticles(ctx, snapshot, isDark);
  ctx.restore();

  ctx.save();
  ctx.translate(snapshot.thumbCenterX, TRACK_RADIUS);
  ctx.scale(snapshot.thumbScaleX, snapshot.thumbScaleY);
  ctx.shadowColor = isDark ? "rgba(0, 0, 0, 0.36)" : "rgba(15, 23, 42, 0.22)";
  ctx.shadowBlur = 3.5;
  ctx.shadowOffsetY = 1;
  ctx.fillStyle = "#ffffff";
  ctx.beginPath();
  ctx.arc(0, 0, THUMB_RADIUS, 0, Math.PI * 2);
  ctx.fill();
  if (!isDark) {
    ctx.shadowColor = "transparent";
    ctx.shadowBlur = 0;
    ctx.shadowOffsetY = 0;
    ctx.strokeStyle = "rgba(15, 23, 42, 0.08)";
    ctx.lineWidth = 0.75 / Math.max(snapshot.thumbScale, 1);
    ctx.stroke();
  }
  ctx.restore();
  ctx.restore();
}

export function createReasoningCanvasController(
  canvas: HTMLCanvasElement,
  trackElement: HTMLElement,
  initialProps: SliderExternalProps,
): ReasoningCanvasController {
  const doc = canvas.ownerDocument;
  const view = doc.defaultView ?? window;
  const motion = view.matchMedia("(prefers-reduced-motion: reduce)");
  const readIsDark = () => doc.documentElement.classList.contains("dark");
  const readTrackWidth = () => {
    const measured = trackElement.getBoundingClientRect().width || trackElement.clientWidth;
    return measured > 0 ? measured : DEFAULT_TRACK_WIDTH;
  };

  let trackWidth = readTrackWidth();
  let props = initialProps;
  let isHovered = false;
  let isDragging = false;
  let dragPointerX: number | null = null;
  let rafId: number | null = null;
  let lastFrameTime: number | null = null;
  let destroyed = false;
  let intersecting = true;
  const visible = () => !destroyed && intersecting && doc.visibilityState === "visible";

  const buildSyncInput = (): ReasoningSliderSyncInput => ({
    trackWidth,
    levelCount: props.levelCount,
    selectedIndex: props.selectedIndex,
    isUltra: props.isUltra,
    fastMode: props.fastMode,
    isHovered,
    isDragging,
    dragPointerX,
  });

  const physics = createSliderPhysicsState(buildSyncInput());
  let latestSnapshot = stepSliderPhysics(physics, 0);
  const pause = () => {
    if (rafId !== null) view.cancelAnimationFrame(rafId);
    rafId = null;
    lastFrameTime = null;
  };

  const tick = (now: number) => {
    if (!visible() || motion.matches) {
      pause();
      return;
    }
    const dt = lastFrameTime === null ? 1 / 60 : Math.max(0, (now - lastFrameTime) / 1000);
    lastFrameTime = now;
    latestSnapshot = stepSliderPhysics(physics, dt);
    drawSliderFrame(canvas, latestSnapshot, props.isUltra, readIsDark());
    if (latestSnapshot.isSettled) {
      rafId = null;
      lastFrameTime = null;
      return;
    }
    rafId = view.requestAnimationFrame(tick);
  };

  const wake = () => {
    if (!visible() || motion.matches || rafId !== null) return;
    rafId = view.requestAnimationFrame(tick);
  };

  const syncAndWake = (immediateDraw: boolean) => {
    latestSnapshot = syncSliderPhysicsTarget(physics, buildSyncInput());
    if (!visible()) return;
    if (motion.matches) {
      // A paused spring still needs to reflect keyboard changes and a live drag.
      const anchors = physics.anchors;
      const selected = anchors[physics.selectedIndex] ?? 0;
      physics.thumbCenterX =
        dragPointerX === null
          ? selected
          : Math.min(anchors.at(-1) ?? selected, Math.max(anchors[0] ?? selected, dragPointerX));
      physics.xVelocity = 0;
      physics.scaleVelocity = 0;
      latestSnapshot = stepSliderPhysics(physics, 0);
      drawSliderFrame(canvas, latestSnapshot, props.isUltra, readIsDark());
      return;
    }
    if (immediateDraw) {
      drawSliderFrame(canvas, latestSnapshot, props.isUltra, readIsDark());
      if (latestSnapshot.isSettled) return;
    }
    wake();
  };

  const syncVisibility = () => {
    pause();
    if (visible()) syncAndWake(true);
  };
  const stopIntersection = observeIntersection(trackElement, ({ isIntersecting }) => {
    if (intersecting === isIntersecting) return;
    intersecting = isIntersecting;
    syncVisibility();
  });
  doc.addEventListener("visibilitychange", syncVisibility);
  motion.addEventListener("change", syncVisibility);

  const stopResizeObserver = observeResize(trackElement, () => {
    const nextWidth = readTrackWidth();
    if (Math.abs(nextWidth - trackWidth) < 0.25) return;
    trackWidth = nextWidth;
    syncAndWake(true);
  });

  const themeObserver =
    typeof MutationObserver !== "undefined"
      ? new MutationObserver(() => {
          if (visible()) drawSliderFrame(canvas, latestSnapshot, props.isUltra, readIsDark());
        })
      : null;
  themeObserver?.observe(doc.documentElement, {
    attributes: true,
    attributeFilter: ["class"],
  });

  syncVisibility();

  return {
    syncProps: (nextProps) => {
      props = nextProps;
      syncAndWake(true);
    },
    setHover: (hovered) => {
      if (isHovered === hovered) return;
      isHovered = hovered;
      syncAndWake(false);
    },
    pointerDown: (localX) => {
      isHovered = true;
      isDragging = true;
      dragPointerX = localX;
      notifySliderPointerDown(physics, localX);
      syncAndWake(false);
      return findNearestAnchorIndex(latestSnapshot.anchors, localX);
    },
    pointerMove: (localX) => {
      if (!isDragging) return null;
      dragPointerX = localX;
      syncAndWake(false);
      return findNearestAnchorIndex(latestSnapshot.anchors, localX);
    },
    pointerUp: (localX) => {
      if (!isDragging) return null;
      isDragging = false;
      dragPointerX = null;
      syncAndWake(false);
      return localX === null ? null : findNearestAnchorIndex(latestSnapshot.anchors, localX);
    },
    destroy: () => {
      destroyed = true;
      pause();
      stopIntersection();
      doc.removeEventListener("visibilitychange", syncVisibility);
      motion.removeEventListener("change", syncVisibility);
      stopResizeObserver();
      themeObserver?.disconnect();
    },
  };
}
