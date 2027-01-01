import {
  bucketTimelineMinimapItems,
  resolveTimelineMinimapPreview,
  resolveTimelineMinimapSlotIndexForItemIndex,
  type TimelineMinimapItem,
  type TimelineMinimapItemKind,
  type TimelineMinimapSemanticTag,
  type TimelineMinimapSlot,
} from "./timelineMinimapItems";
export { bucketTimelineMinimapItems, type TimelineMinimapSlot };
import {
  memo,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type PointerEvent,
} from "react";
import { useStableCallback } from "~/hooks/useStableCallback";
import { T, useGT } from "gt-react";
import { ChevronDownIcon, ChevronUpIcon } from "lucide-react";
import { Button } from "../ui/button";
import {
  resolveTimelineMinimapHeightStyle,
  resolveTimelineMinimapIndexFromPointer,
  resolveTimelineMinimapNavigationInteractive,
  resolveTimelineMinimapTopPercent,
  TIMELINE_MINIMAP_MIN_ITEMS,
} from "./MessagesTimeline.logic";
import {
  resolveClampedMinimapPopoverTopPx,
  TIMELINE_MINIMAP_DRAG_DEADZONE_PX,
} from "./timelineMinimapAnchor";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { cn } from "~/lib/utils";

// A release outside the window can skip `mouseup`, so the next button-free
// `mousemove` also counts.
function onMouseButtonsReleased(onRelease: () => void): () => void {
  const check = (event: globalThis.MouseEvent) => {
    if (event.buttons !== 0) return;
    stop();
    onRelease();
  };
  const stop = () => {
    window.removeEventListener("mouseup", check);
    window.removeEventListener("mousemove", check);
  };
  window.addEventListener("mouseup", check);
  window.addEventListener("mousemove", check);
  return stop;
}

export interface TimelineMinimapViewState {
  readonly hasPersistentGutter: boolean;
  readonly hitStripWidth: number;
  readonly currentIndex: number | null;
  readonly atEnd: boolean;
}

export interface TimelineMinimapNavigationState {
  readonly hasPersistentGutter: boolean;
  readonly hitStripWidth: number;
  readonly canGoPrevious: boolean;
  readonly canGoNext: boolean;
}

export interface TimelineMinimapStore {
  readonly subscribe: (listener: () => void) => () => void;
  readonly getSnapshot: (itemCount?: number) => TimelineMinimapViewState;
  readonly getNavigationSnapshot: (itemCount: number) => TimelineMinimapNavigationState;
  readonly update: (patch: Partial<TimelineMinimapViewState>) => void;
  readonly isSlotInView: (slotId: string) => boolean;
  readonly setSlotInView: (slotId: string, inView: boolean) => void;
  readonly clearInView: () => void;
}

const HIDDEN_NAVIGATION_SNAPSHOT: TimelineMinimapNavigationState = {
  hasPersistentGutter: false,
  hitStripWidth: 0,
  canGoPrevious: false,
  canGoNext: false,
};

// Scroll and layout metrics update per frame during streaming; keep them in a
// store subscribed only by the minimap so ConversationTimeline does not re-render.
export function createTimelineMinimapStore(): TimelineMinimapStore {
  let snapshot: TimelineMinimapViewState = {
    hasPersistentGutter: false,
    hitStripWidth: 0,
    currentIndex: null,
    atEnd: false,
  };
  const hidden = snapshot;
  let position = snapshot;
  let navigationSnapshot: TimelineMinimapNavigationState = HIDDEN_NAVIGATION_SNAPSHOT;
  const listeners = new Set<() => void>();
  const inViewSlotIds = new Set<string>();
  return {
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    getSnapshot: (itemCount) => {
      if (itemCount === undefined) return snapshot;
      if (itemCount < TIMELINE_MINIMAP_MIN_ITEMS) return hidden;
      // Following a streaming last turn toggles atEnd on every layout pass.
      // Only Next uses it, and only when a subsequent turn exists.
      const index = snapshot.currentIndex;
      return index !== null && index >= 0 && index + 1 < itemCount ? snapshot : position;
    },
    getNavigationSnapshot: (itemCount) => {
      if (itemCount < TIMELINE_MINIMAP_MIN_ITEMS) return HIDDEN_NAVIGATION_SNAPSHOT;
      const index = snapshot.currentIndex;
      const resolvedIndex = index !== null && index >= 0 && index < itemCount ? index : null;
      const canGoPrevious = resolvedIndex !== null && resolvedIndex > 0;
      const canGoNext = resolvedIndex !== null && !snapshot.atEnd && resolvedIndex + 1 < itemCount;
      if (
        navigationSnapshot.hasPersistentGutter === snapshot.hasPersistentGutter &&
        navigationSnapshot.hitStripWidth === snapshot.hitStripWidth &&
        navigationSnapshot.canGoPrevious === canGoPrevious &&
        navigationSnapshot.canGoNext === canGoNext
      ) {
        return navigationSnapshot;
      }
      navigationSnapshot = {
        hasPersistentGutter: snapshot.hasPersistentGutter,
        hitStripWidth: snapshot.hitStripWidth,
        canGoPrevious,
        canGoNext,
      };
      return navigationSnapshot;
    },
    update: (patch) => {
      const hasPersistentGutter = patch.hasPersistentGutter ?? snapshot.hasPersistentGutter;
      const hitStripWidth = patch.hitStripWidth ?? snapshot.hitStripWidth;
      const currentIndex =
        patch.currentIndex !== undefined ? patch.currentIndex : snapshot.currentIndex;
      const atEnd = patch.atEnd ?? snapshot.atEnd;
      const samePosition =
        hasPersistentGutter === snapshot.hasPersistentGutter &&
        hitStripWidth === snapshot.hitStripWidth &&
        currentIndex === snapshot.currentIndex;
      if (samePosition && atEnd === snapshot.atEnd) return;
      snapshot = { hasPersistentGutter, hitStripWidth, currentIndex, atEnd };
      if (!samePosition) position = snapshot;
      for (const listener of listeners) {
        listener();
      }
    },
    isSlotInView: (slotId) => inViewSlotIds.has(slotId),
    setSlotInView: (slotId, inView) => {
      if (inView) inViewSlotIds.add(slotId);
      else inViewSlotIds.delete(slotId);
    },
    clearInView: () => {
      inViewSlotIds.clear();
    },
  };
}

export const TimelineMinimap = memo(function TimelineMinimap({
  threadKey = null,
  store,
  items,
  slots,
  stripMap,
  bottomInsetPx = 0,
  onWheel,
  onSelect,
}: {
  threadKey?: string | null;
  store: TimelineMinimapStore;
  items: ReadonlyArray<TimelineMinimapItem>;
  slots?: ReadonlyArray<TimelineMinimapSlot> | undefined;
  stripMap: Map<string, HTMLSpanElement>;
  bottomInsetPx?: number;
  onWheel: (event: WheelEvent) => void;
  onSelect: (item: TimelineMinimapItem, options?: { readonly animated?: boolean }) => void;
}) {
  const gt = useGT();
  const readNavigation = () => store.getNavigationSnapshot(items.length);
  const { hasPersistentGutter, hitStripWidth, canGoPrevious, canGoNext } = useSyncExternalStore(
    store.subscribe,
    readNavigation,
    readNavigation,
  );
  const [shownThreadKey, setShownThreadKey] = useState<string | null>(threadKey);
  const [activeIndex, setActiveIndex] = useState<number | null>(null);
  const [passThrough, setPassThrough] = useState(false);
  if (shownThreadKey !== threadKey) {
    setShownThreadKey(threadKey);
    if (activeIndex !== null) setActiveIndex(null);
    if (passThrough) setPassThrough(false);
  }
  const wheelTargetRef = (node: HTMLDivElement | null) => {
    if (!node) return;
    node.addEventListener("wheel", onWheel, { passive: false });
    return () => node.removeEventListener("wheel", onWheel);
  };

  const containerRef = useRef<HTMLDivElement | null>(null);
  const railRef = useRef<HTMLDivElement | null>(null);
  const popoverRef = useRef<HTMLSpanElement | null>(null);
  const pressedOnStripRef = useRef(false);
  const windowReleaseCleanupsRef = useRef(new Set<() => void>());
  const scrubFrameRef = useRef<number | null>(null);
  const pendingScrubRef = useRef<{ itemIndex: number; item: TimelineMinimapItem } | null>(null);
  const dragRef = useRef<{
    pointerId: number;
    startY: number;
    dragging: boolean;
    scrubbed: boolean;
    lastSelectedItemIndex: number | null;
  } | null>(null);
  const suppressClickRef = useRef(false);

  const registerWindowRelease = (onRelease: () => void) => {
    let cleanup: (() => void) | null = null;
    cleanup = onMouseButtonsReleased(() => {
      if (cleanup) windowReleaseCleanupsRef.current.delete(cleanup);
      onRelease();
    });
    windowReleaseCleanupsRef.current.add(cleanup);
  };

  const markPressedOnStrip = () => {
    if (pressedOnStripRef.current) return;
    pressedOnStripRef.current = true;
    registerWindowRelease(() => {
      pressedOnStripRef.current = false;
    });
  };

  const visible = items.length >= TIMELINE_MINIMAP_MIN_ITEMS;
  const activeThreadKeyRef = useRef(threadKey);
  useEffect(() => {
    activeThreadKeyRef.current = threadKey;
    const cleanups = windowReleaseCleanupsRef.current;
    const resetTransientInteraction = () => {
      for (const stop of cleanups) stop();
      cleanups.clear();
      if (scrubFrameRef.current !== null) {
        cancelAnimationFrame(scrubFrameRef.current);
        scrubFrameRef.current = null;
      }
      pendingScrubRef.current = null;
      pressedOnStripRef.current = false;
      dragRef.current = null;
      suppressClickRef.current = false;
    };
    if (!visible) {
      resetTransientInteraction();
      return;
    }
    return resetTransientInteraction;
  }, [threadKey, visible]);

  const resolvedSlots = slots ?? bucketTimelineMinimapItems(items);
  const resolvedActiveIndex =
    activeIndex !== null && activeIndex >= 0 && activeIndex < items.length ? activeIndex : null;
  const activeSlotIndex = resolveTimelineMinimapSlotIndexForItemIndex(
    resolvedSlots,
    resolvedActiveIndex,
  );
  const activeSourceItem =
    resolvedActiveIndex === null ? null : (items[resolvedActiveIndex] ?? null);
  const activePreview = resolveTimelineMinimapPreview(activeSourceItem);
  const navigationInteractive =
    resolveTimelineMinimapNavigationInteractive(hitStripWidth) && !passThrough;
  const activeTopPercent =
    activeSlotIndex === null
      ? 0
      : resolveTimelineMinimapTopPercent(activeSlotIndex, resolvedSlots.length);
  const resolveLiveCurrentIndex = () => {
    const raw = store.getSnapshot().currentIndex;
    return raw !== null && raw >= 0 && raw < items.length ? raw : null;
  };
  useLayoutEffect(() => {
    if (!visible) return;
    const syncCurrentStrips = () => {
      const raw = store.getSnapshot().currentIndex;
      const liveIndex = raw !== null && raw >= 0 && raw < items.length ? raw : null;
      const currentSlotIndex = resolveTimelineMinimapSlotIndexForItemIndex(
        resolvedSlots,
        liveIndex,
      );
      for (let index = 0; index < resolvedSlots.length; index += 1) {
        const slot = resolvedSlots[index];
        if (!slot) continue;
        const strip = stripMap.get(slot.id);
        if (!strip) continue;
        const next = currentSlotIndex === index ? "true" : "false";
        if (strip.dataset.current !== next) {
          strip.dataset.current = next;
        }
      }
    };
    syncCurrentStrips();
    return store.subscribe(syncCurrentStrips);
  }, [items.length, resolvedSlots, store, stripMap, visible]);

  const handleSelectPrevious = useStableCallback(() => {
    const current = resolveLiveCurrentIndex();
    const target = current === null ? null : (items[current - 1] ?? null);
    if (target) onSelect(target, { animated: true });
  });
  const handleSelectNext = useStableCallback(() => {
    const snapshot = store.getSnapshot();
    const current =
      snapshot.currentIndex !== null &&
      snapshot.currentIndex >= 0 &&
      snapshot.currentIndex < items.length
        ? snapshot.currentIndex
        : null;
    const target = current === null || snapshot.atEnd ? null : (items[current + 1] ?? null);
    if (target) onSelect(target, { animated: true });
  });

  const activePopoverId = activePreview?.id ?? null;
  const slotCount = resolvedSlots.length;
  useLayoutEffect(() => {
    const popover = popoverRef.current;
    const container = containerRef.current;
    const rail = railRef.current;
    if (
      !popover ||
      !container ||
      !rail ||
      activeSlotIndex === null ||
      activePopoverId === null ||
      slotCount === 0
    ) {
      return;
    }
    const containerRect = container.getBoundingClientRect();
    const railRect = rail.getBoundingClientRect();
    const clampedTopPx = resolveClampedMinimapPopoverTopPx({
      railTopOffset: railRect.top - containerRect.top,
      railHeight: railRect.height,
      activeTopPercent,
      containerHeight: containerRect.height,
      popoverHeight: popover.getBoundingClientRect().height,
      bottomInsetPx,
    });
    if (clampedTopPx !== null) {
      popover.style.top = `${clampedTopPx}px`;
    }
  }, [
    activePopoverId,
    activeSlotIndex,
    activeTopPercent,
    bottomInsetPx,
    containerRef,
    popoverRef,
    railRef,
    slotCount,
  ]);

  const resolveItemFromPointer = (clientY: number, railElement: HTMLElement) => {
    const rect = railElement.getBoundingClientRect();
    const itemIndex = resolveTimelineMinimapIndexFromPointer({
      itemCount: items.length,
      railTop: rect.top,
      railHeight: rect.height,
      pointerY: clientY,
    });
    if (itemIndex === null) return null;
    const item = items[itemIndex];
    return item ? { itemIndex, item } : null;
  };

  const cancelPendingScrub = () => {
    if (scrubFrameRef.current !== null) {
      cancelAnimationFrame(scrubFrameRef.current);
      scrubFrameRef.current = null;
    }
    pendingScrubRef.current = null;
  };

  const scheduleDragScrub = (itemIndex: number, item: TimelineMinimapItem) => {
    pendingScrubRef.current = { itemIndex, item };
    if (scrubFrameRef.current !== null) return;
    scrubFrameRef.current = requestAnimationFrame(() => {
      scrubFrameRef.current = null;
      const pending = pendingScrubRef.current;
      pendingScrubRef.current = null;
      const drag = dragRef.current;
      if (!pending || !drag || !drag.dragging) return;
      if (drag.scrubbed && pending.itemIndex === drag.lastSelectedItemIndex) return;
      drag.scrubbed = true;
      drag.lastSelectedItemIndex = pending.itemIndex;
      onSelect(pending.item, { animated: false });
    });
  };

  const moveActiveIndex = (delta: number) => {
    setActiveIndex((current) => {
      const base = current ?? resolveLiveCurrentIndex() ?? 0;
      return Math.max(0, Math.min(items.length - 1, base + delta));
    });
  };

  if (!visible) {
    return null;
  }

  const handleRailPointerDown = (event: PointerEvent<HTMLButtonElement>) => {
    if (event.button !== 0) return;
    event.preventDefault();
    markPressedOnStrip();
    suppressClickRef.current = false;
    cancelPendingScrub();
    const resolved = resolveItemFromPointer(event.clientY, event.currentTarget);
    setActiveIndex(resolved?.itemIndex ?? null);
    dragRef.current = {
      pointerId: event.pointerId,
      startY: event.clientY,
      dragging: false,
      scrubbed: false,
      lastSelectedItemIndex: null,
    };
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // Synthetic pointer events in tests may not map to an active pointer id.
    }
  };

  const handleRailPointerMove = (event: PointerEvent<HTMLButtonElement>) => {
    const drag = dragRef.current;
    if (drag && drag.pointerId === event.pointerId) {
      if (
        !drag.dragging &&
        Math.abs(event.clientY - drag.startY) >= TIMELINE_MINIMAP_DRAG_DEADZONE_PX
      ) {
        drag.dragging = true;
      }
      const resolved = resolveItemFromPointer(event.clientY, event.currentTarget);
      if (resolved) {
        setActiveIndex(resolved.itemIndex);
        if (
          drag.dragging &&
          (!drag.scrubbed || resolved.itemIndex !== drag.lastSelectedItemIndex)
        ) {
          scheduleDragScrub(resolved.itemIndex, resolved.item);
        }
      }
      return;
    }
    if (event.buttons !== 0 && !pressedOnStripRef.current) return;
    setActiveIndex(resolveItemFromPointer(event.clientY, event.currentTarget)?.itemIndex ?? null);
  };

  const finishRailPointerDrag = (event: PointerEvent<HTMLButtonElement>, cancelled: boolean) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) return;
    cancelPendingScrub();
    dragRef.current = null;
    try {
      if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
        event.currentTarget.releasePointerCapture(event.pointerId);
      }
    } catch {
      // Ignore synthetic pointer capture cleanup errors.
    }
    if (!drag.dragging) return;
    suppressClickRef.current = true;
    const resolved = resolveItemFromPointer(event.clientY, event.currentTarget);
    if (!cancelled && resolved && resolved.itemIndex !== drag.lastSelectedItemIndex) {
      onSelect(resolved.item, { animated: false });
    }
    const rect = event.currentTarget.getBoundingClientRect();
    const insideRail =
      event.clientX >= rect.left &&
      event.clientX <= rect.right &&
      event.clientY >= rect.top &&
      event.clientY <= rect.bottom;
    if (!insideRail) setActiveIndex(null);
  };

  return (
    <div
      className={cn(
        "group/minimap pointer-events-none absolute inset-y-0 left-0 z-40 w-18",
        hasPersistentGutter
          ? "opacity-100"
          : "hidden opacity-0 transition-opacity duration-150 hover:opacity-100 focus-within:opacity-100 [@media(pointer:fine)]:block",
      )}
      data-testid="timeline-minimap"
      data-persistent-gutter={hasPersistentGutter ? "true" : "false"}
      ref={wheelTargetRef}
    >
      <div className="relative h-full w-full select-none" ref={containerRef}>
        <div
          ref={railRef}
          className={cn(
            "absolute top-1/2 left-3 -translate-y-1/2",
            hitStripWidth > 0 && !passThrough ? "pointer-events-auto" : "pointer-events-none",
          )}
          onMouseDown={markPressedOnStrip}
          onMouseMove={(event) => {
            if (event.buttons === 0 || pressedOnStripRef.current || passThrough) return;
            setPassThrough(true);
            registerWindowRelease(() => setPassThrough(false));
          }}
          style={{
            height: resolveTimelineMinimapHeightStyle(resolvedSlots.length),
            width: hitStripWidth,
          }}
        >
          <TimelineMinimapNavigationButton
            direction="previous"
            disabled={!canGoPrevious}
            interactive={navigationInteractive}
            onClick={handleSelectPrevious}
          />
          <button
            aria-label={gt("Jump to message: {text}", {
              text: activePreview?.userText ?? gt("User message"),
            })}
            className="absolute inset-y-0 left-0 w-full cursor-pointer touch-none bg-transparent before:absolute before:-inset-x-1.5 before:-inset-y-2 before:content-[''] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/70"
            onBlur={() => setActiveIndex(null)}
            onClick={(event) => {
              if (suppressClickRef.current) {
                suppressClickRef.current = false;
                return;
              }
              const resolved = resolveItemFromPointer(event.clientY, event.currentTarget);
              if (resolved) {
                onSelect(resolved.item, { animated: true });
              }
              event.currentTarget.blur();
            }}
            onFocus={() => setActiveIndex((current) => current ?? resolveLiveCurrentIndex() ?? 0)}
            onKeyDown={(event) => {
              if (event.key === "ArrowDown") {
                event.preventDefault();
                moveActiveIndex(1);
              } else if (event.key === "ArrowUp") {
                event.preventDefault();
                moveActiveIndex(-1);
              } else if (event.key === "Home") {
                event.preventDefault();
                setActiveIndex(0);
              } else if (event.key === "End") {
                event.preventDefault();
                setActiveIndex(items.length - 1);
              } else if (event.key === "Enter" || event.key === " ") {
                event.preventDefault();
                if (activeSourceItem) {
                  onSelect(activeSourceItem, { animated: true });
                }
              }
            }}
            onPointerCancel={(event) => finishRailPointerDrag(event, true)}
            onPointerDown={handleRailPointerDown}
            onPointerLeave={() => {
              if (!dragRef.current) setActiveIndex(null);
            }}
            onPointerMove={handleRailPointerMove}
            onPointerUp={(event) => finishRailPointerDrag(event, false)}
            type="button"
          >
            {resolvedSlots.map((slot, index) => {
              const top = `${resolveTimelineMinimapTopPercent(index, resolvedSlots.length)}%`;
              const isActive = activeSlotIndex === index;
              const kind: TimelineMinimapItemKind = slot.kind;
              return (
                // Compositor-friendly: only transform and opacity animate across scroll/hover ticks.
                <span
                  aria-hidden="true"
                  className={cn(
                    "pointer-events-none absolute left-0 h-[3px] w-5 origin-left -translate-y-1/2 rounded-full transition-transform duration-150",
                    kind === "attention"
                      ? "bg-warning/80 scale-x-[0.65] before:bg-warning after:bg-destructive"
                      : kind === "milestone"
                        ? "bg-info/60 scale-x-[0.55] before:bg-info/85 after:bg-info"
                        : "bg-text-faint/40 scale-x-[0.45] before:bg-text-secondary/45",
                    "before:absolute before:inset-0 before:z-0 before:rounded-full before:opacity-0 before:transition-opacity before:duration-150",
                    "data-[current=false]:data-[active=false]:data-[in-view=true]:scale-x-[0.6] data-[current=false]:data-[active=false]:data-[in-view=true]:before:opacity-100",
                    "after:absolute after:inset-0 after:z-10 after:rounded-full after:opacity-0 after:transition-opacity after:duration-150",
                    kind === "user"
                      ? "data-[active=true]:data-[current=false]:scale-x-[0.85] data-[active=true]:data-[current=false]:after:bg-text-primary/85 data-[active=true]:data-[current=false]:after:opacity-100 data-[current=true]:scale-x-100 data-[current=true]:after:bg-primary data-[current=true]:after:opacity-100"
                      : "data-[active=true]:data-[current=false]:scale-x-[0.9] data-[active=true]:data-[current=false]:after:opacity-100 data-[current=true]:scale-x-100 data-[current=true]:after:opacity-100",
                    "data-[current=true]:data-[active=true]:ring-1 data-[current=true]:data-[active=true]:ring-text-primary/35",
                  )}
                  data-active={isActive ? "true" : "false"}
                  data-kind={kind}
                  data-minimap-strip
                  data-slot-index={index}
                  key={slot.id}
                  ref={(node) => {
                    if (node) {
                      node.dataset.inView = store.isSlotInView(slot.id) ? "true" : "false";
                      const liveSlotIndex = resolveTimelineMinimapSlotIndexForItemIndex(
                        resolvedSlots,
                        resolveLiveCurrentIndex(),
                      );
                      node.dataset.current = liveSlotIndex === index ? "true" : "false";
                      stripMap.set(slot.id, node);
                    } else {
                      stripMap.delete(slot.id);
                    }
                  }}
                  style={{ top }}
                />
              );
            })}
          </button>
          <TimelineMinimapNavigationButton
            direction="next"
            disabled={!canGoNext}
            interactive={navigationInteractive}
            onClick={handleSelectNext}
          />
        </div>
        {activePreview ? (
          // Display-only: overlaps the message column and clamps vertically within viewport bounds.
          <span
            className="pointer-events-none absolute left-11 w-80 -translate-y-1/2"
            data-minimap-popover
            ref={popoverRef}
            style={{
              top: `clamp(4.5rem, ${activeTopPercent}%, calc(100% - ${Math.max(72, bottomInsetPx + 72)}px))`,
            }}
          >
            <span className="block rounded-2xl border border-border-strong bg-card p-3 text-left text-text-primary shadow-modal">
              <TimelineMinimapSemanticBadge
                kind={activePreview.kind ?? "user"}
                semanticTag={activePreview.semanticTag ?? null}
              />
              <span
                dir="auto"
                className="block max-w-full overflow-hidden text-ellipsis whitespace-nowrap text-sm font-medium leading-5 text-text-primary"
              >
                {activePreview.userText ?? (
                  <TimelineMinimapFallbackTitle
                    kind={activePreview.kind ?? "user"}
                    semanticTag={activePreview.semanticTag ?? null}
                  />
                )}
              </span>
              {activePreview.assistantText ? (
                <span
                  dir="auto"
                  className="mt-1 max-h-[3.75rem] overflow-hidden text-text-secondary text-sm leading-5"
                  style={{
                    display: "-webkit-box",
                    WebkitBoxOrient: "vertical",
                    WebkitLineClamp: 3,
                  }}
                >
                  {activePreview.assistantText}
                </span>
              ) : null}
            </span>
          </span>
        ) : null}
      </div>
    </div>
  );
});

function resolveSemanticTagLabel(
  gt: ReturnType<typeof useGT>,
  kind: TimelineMinimapItemKind,
  semanticTag: TimelineMinimapSemanticTag | null,
): string | null {
  if (kind === "user") return null;
  switch (semanticTag) {
    case "plan":
      return gt("Proposed plan");
    case "compaction":
      return gt("Context compacted");
    case "handoff":
      return gt("Context handoff");
    case "approval":
      return gt("Approval needed");
    case "input":
      return gt("Input needed");
    case "failed":
      return gt("Failed");
    case "interrupted":
      return gt("Interrupted");
    default:
      return kind === "attention" ? gt("Needs attention") : gt("Milestone");
  }
}

function TimelineMinimapSemanticBadge({
  kind,
  semanticTag,
}: {
  kind: TimelineMinimapItemKind;
  semanticTag: TimelineMinimapSemanticTag | null;
}) {
  const gt = useGT();
  const label = resolveSemanticTagLabel(gt, kind, semanticTag);
  if (!label) return null;
  return (
    <span
      data-minimap-semantic-badge={kind}
      className={cn(
        "mb-1 inline-flex items-center gap-1 rounded-full border px-1.5 py-0.5 text-3xs font-medium leading-none",
        kind === "attention"
          ? "border-warning/40 bg-warning-surface text-warning-foreground"
          : "border-info/35 bg-info/10 text-info-foreground",
      )}
    >
      <span
        aria-hidden="true"
        className={cn("size-1.5 rounded-full", kind === "attention" ? "bg-destructive" : "bg-info")}
      />
      {label}
    </span>
  );
}

function TimelineMinimapFallbackTitle({
  kind,
  semanticTag,
}: {
  kind: TimelineMinimapItemKind;
  semanticTag: TimelineMinimapSemanticTag | null;
}) {
  const gt = useGT();
  return <>{resolveSemanticTagLabel(gt, kind, semanticTag) ?? <T>User message</T>}</>;
}

const TimelineMinimapNavigationButton = memo(function TimelineMinimapNavigationButton({
  direction,
  disabled,
  interactive,
  onClick,
}: {
  direction: "previous" | "next";
  disabled: boolean;
  interactive: boolean;
  onClick: () => void;
}) {
  const gt = useGT();
  const previous = direction === "previous";
  const label = previous ? gt("Previous turn") : gt("Next turn");
  const Icon = previous ? ChevronUpIcon : ChevronDownIcon;

  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <span
            className={cn(
              "absolute left-1 z-10 inline-flex -translate-x-1/2 opacity-0 transition-opacity duration-150 group-hover/minimap:opacity-100 group-focus-within/minimap:opacity-100 hover:opacity-100 focus-within:opacity-100",
              interactive ? "pointer-events-auto" : "pointer-events-none",
              previous ? "bottom-[calc(100%+6px)]" : "top-[calc(100%+6px)]",
            )}
          />
        }
      >
        <Button
          aria-label={label}
          disabled={disabled}
          onClick={onClick}
          size="icon-micro"
          type="button"
          variant="ghost-muted"
        >
          <Icon className="size-4 text-text-secondary" />
        </Button>
      </TooltipTrigger>
      <TooltipPopup side={previous ? "top" : "bottom"}>{label}</TooltipPopup>
    </Tooltip>
  );
});
