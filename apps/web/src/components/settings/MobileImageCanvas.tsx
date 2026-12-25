import type React from "react";
import { type PointerEvent, type SyntheticEvent, type WheelEvent, useRef, useState } from "react";

export interface MobileImageDimensions {
  readonly width: number;
  readonly height: number;
}

export interface MobileImageCanvasProps {
  readonly src: string;
  readonly alt: string;
  readonly onDimensions?: (dimensions: MobileImageDimensions) => void;
  readonly onScaleChange?: (scale: number) => void;
}

interface Point {
  readonly x: number;
  readonly y: number;
}

interface PinchState {
  readonly startDistance: number;
  readonly startScale: number;
  readonly startMidpoint: Point;
  readonly startOffset: Point;
}

interface PanState {
  readonly pointerId: number;
  readonly startPoint: Point;
  readonly startOffset: Point;
}

interface TapState {
  readonly pointerId: number;
  readonly x: number;
  readonly y: number;
  moved: boolean;
}

interface LastTap {
  readonly time: number;
  readonly x: number;
  readonly y: number;
}

const MIN_SCALE = 1;
const MAX_SCALE = 5;
const DOUBLE_TAP_SCALE = 2.5;
const SNAP_MIN_SCALE = 1.01;
const DOUBLE_TAP_MS = 300;
const DOUBLE_TAP_DISTANCE = 24;
const TAP_MOVE_THRESHOLD = 10;
const TOUCH_DBLCLICK_GUARD_MS = 400;
const ZERO_OFFSET: Point = { x: 0, y: 0 };

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function distanceBetween(a: Point, b: Point): number {
  return Math.hypot(a.x - b.x, a.y - b.y);
}

function midpointBetween(a: Point, b: Point): Point {
  return { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
}

function clampOffset(offset: Point, scale: number, container: HTMLDivElement | null): Point {
  if (scale <= MIN_SCALE || !container) return ZERO_OFFSET;
  const maxX = ((scale - 1) * container.clientWidth) / 2;
  const maxY = ((scale - 1) * container.clientHeight) / 2;
  return {
    x: clamp(offset.x, -maxX, maxX),
    y: clamp(offset.y, -maxY, maxY),
  };
}

export function MobileImageCanvas({
  src,
  alt,
  onDimensions,
  onScaleChange,
}: MobileImageCanvasProps): React.JSX.Element {
  const containerRef = useRef<HTMLDivElement>(null);
  const pointersRef = useRef<Map<number, Point>>(new Map());
  const pinchRef = useRef<PinchState | null>(null);
  const panRef = useRef<PanState | null>(null);
  const tapStartRef = useRef<TapState | null>(null);
  const lastTapRef = useRef<LastTap | null>(null);
  const lastTouchToggleAtRef = useRef(0);
  const transformRef = useRef<{ src: string; scale: number; offset: Point }>({
    src,
    scale: MIN_SCALE,
    offset: ZERO_OFFSET,
  });

  const [prevSrc, setPrevSrc] = useState(src);
  const [scale, setScale] = useState(MIN_SCALE);
  const [offset, setOffset] = useState<Point>(ZERO_OFFSET);
  const [interacting, setInteracting] = useState(false);

  if (prevSrc !== src) {
    setPrevSrc(src);
    setScale(MIN_SCALE);
    setOffset(ZERO_OFFSET);
    setInteracting(false);
  }

  const currentTransform = () =>
    transformRef.current.src === src
      ? transformRef.current
      : { src, scale: MIN_SCALE, offset: ZERO_OFFSET };

  const updateTransform = (rawScale: number, rawOffset: Point) => {
    const clamped = clamp(rawScale, MIN_SCALE, MAX_SCALE);
    const nextScale = clamped <= SNAP_MIN_SCALE ? MIN_SCALE : clamped;
    const nextOffset =
      nextScale === MIN_SCALE
        ? ZERO_OFFSET
        : clampOffset(rawOffset, nextScale, containerRef.current);
    const prevScale = currentTransform().scale;
    transformRef.current = { src, scale: nextScale, offset: nextOffset };
    setScale(nextScale);
    setOffset(nextOffset);
    if (nextScale !== prevScale) {
      onScaleChange?.(nextScale);
    }
  };

  const toggleZoom = () => {
    const nextScale = currentTransform().scale > MIN_SCALE ? MIN_SCALE : DOUBLE_TAP_SCALE;
    updateTransform(nextScale, ZERO_OFFSET);
  };

  const handlePointerDown = (event: PointerEvent<HTMLDivElement>) => {
    const point: Point = { x: event.clientX, y: event.clientY };
    pointersRef.current.set(event.pointerId, point);
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      /* Synthetic pointer events in tests may not be capturable. */
    }
    const current = currentTransform();
    if (pointersRef.current.size === 1) {
      pinchRef.current = null;
      tapStartRef.current = { pointerId: event.pointerId, x: point.x, y: point.y, moved: false };
      if (current.scale > MIN_SCALE) {
        panRef.current = {
          pointerId: event.pointerId,
          startPoint: point,
          startOffset: current.offset,
        };
        setInteracting(true);
      } else {
        panRef.current = null;
      }
      return;
    }
    if (pointersRef.current.size === 2) {
      const [first, second] = Array.from(pointersRef.current.values());
      if (!first || !second) return;
      panRef.current = null;
      tapStartRef.current = null;
      lastTapRef.current = null;
      pinchRef.current = {
        startDistance: Math.max(1, distanceBetween(first, second)),
        startScale: current.scale,
        startMidpoint: midpointBetween(first, second),
        startOffset: current.offset,
      };
      setInteracting(true);
    }
  };

  const handlePointerMove = (event: PointerEvent<HTMLDivElement>) => {
    if (!pointersRef.current.has(event.pointerId)) return;
    const point: Point = { x: event.clientX, y: event.clientY };
    pointersRef.current.set(event.pointerId, point);
    if (
      tapStartRef.current?.pointerId === event.pointerId &&
      distanceBetween(tapStartRef.current, point) > TAP_MOVE_THRESHOLD
    ) {
      tapStartRef.current.moved = true;
    }
    if (pointersRef.current.size >= 2 && pinchRef.current) {
      const [first, second] = Array.from(pointersRef.current.values());
      if (!first || !second) return;
      const pinch = pinchRef.current;
      const nextScale = clamp(
        pinch.startScale * (distanceBetween(first, second) / pinch.startDistance),
        MIN_SCALE,
        MAX_SCALE,
      );
      const midpoint = midpointBetween(first, second);
      const rect = containerRef.current?.getBoundingClientRect();
      const centerX = rect ? rect.left + rect.width / 2 : 0;
      const centerY = rect ? rect.top + rect.height / 2 : 0;
      const ratio = nextScale / pinch.startScale;
      updateTransform(nextScale, {
        x: midpoint.x - centerX - (pinch.startMidpoint.x - centerX - pinch.startOffset.x) * ratio,
        y: midpoint.y - centerY - (pinch.startMidpoint.y - centerY - pinch.startOffset.y) * ratio,
      });
      return;
    }
    if (pointersRef.current.size === 1 && panRef.current?.pointerId === event.pointerId) {
      const current = currentTransform();
      const nextOffset = clampOffset(
        {
          x: panRef.current.startOffset.x + (point.x - panRef.current.startPoint.x),
          y: panRef.current.startOffset.y + (point.y - panRef.current.startPoint.y),
        },
        current.scale,
        containerRef.current,
      );
      transformRef.current = { src, scale: current.scale, offset: nextOffset };
      setOffset(nextOffset);
    }
  };

  const finishPointer = (event: PointerEvent<HTMLDivElement>, cancelled: boolean) => {
    pointersRef.current.delete(event.pointerId);
    try {
      if (event.currentTarget.hasPointerCapture(event.pointerId)) {
        event.currentTarget.releasePointerCapture(event.pointerId);
      }
    } catch {
      /* Synthetic pointer events in tests may not support capture release. */
    }
    if (pointersRef.current.size < 2 && pinchRef.current) {
      pinchRef.current = null;
      const remaining = pointersRef.current.entries().next().value;
      const current = currentTransform();
      if (remaining && current.scale > MIN_SCALE) {
        panRef.current = {
          pointerId: remaining[0],
          startPoint: remaining[1],
          startOffset: current.offset,
        };
      } else {
        panRef.current = null;
      }
    } else if (panRef.current?.pointerId === event.pointerId) {
      panRef.current = null;
    }
    if (pointersRef.current.size === 0) {
      setInteracting(false);
    }
    if (cancelled) {
      tapStartRef.current = null;
      return;
    }
    if (event.pointerType === "touch" && pointersRef.current.size === 0) {
      const tapStart = tapStartRef.current;
      tapStartRef.current = null;
      if (tapStart && tapStart.pointerId === event.pointerId && !tapStart.moved) {
        const now = Date.now();
        const prevTap = lastTapRef.current;
        const point: Point = { x: event.clientX, y: event.clientY };
        if (
          prevTap &&
          now - prevTap.time <= DOUBLE_TAP_MS &&
          distanceBetween(prevTap, point) <= DOUBLE_TAP_DISTANCE
        ) {
          lastTapRef.current = null;
          lastTouchToggleAtRef.current = now;
          toggleZoom();
        } else {
          lastTapRef.current = { time: now, x: point.x, y: point.y };
        }
      }
    }
  };

  const handleDoubleClick = () => {
    if (Date.now() - lastTouchToggleAtRef.current < TOUCH_DBLCLICK_GUARD_MS) return;
    toggleZoom();
  };

  const handleWheel = (event: WheelEvent<HTMLDivElement>) => {
    if ((!event.ctrlKey && !event.metaKey) || event.deltaY === 0) return;
    const current = currentTransform();
    updateTransform(current.scale * Math.exp(-event.deltaY * 0.004), current.offset);
  };

  const handleLoad = (event: SyntheticEvent<HTMLImageElement>) => {
    const { naturalWidth: width, naturalHeight: height } = event.currentTarget;
    if (width > 0 && height > 0) {
      onDimensions?.({ width, height });
    }
  };

  return (
    <div
      ref={containerRef}
      data-mobile-image-canvas=""
      className="relative flex min-h-0 min-w-0 flex-1 items-center justify-center overflow-hidden bg-black select-none touch-none"
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={(event) => finishPointer(event, false)}
      onPointerCancel={(event) => finishPointer(event, true)}
      onDoubleClick={handleDoubleClick}
      onWheel={handleWheel}
    >
      <img
        src={src}
        alt={alt}
        draggable={false}
        onLoad={handleLoad}
        className={
          interacting
            ? "max-h-full max-w-full object-contain will-change-transform"
            : "max-h-full max-w-full object-contain will-change-transform transition-transform duration-150 ease-out"
        }
        style={{
          transform: `translate3d(${offset.x}px, ${offset.y}px, 0) scale(${scale})`,
        }}
      />
    </div>
  );
}
