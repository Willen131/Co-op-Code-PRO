export const TIMELINE_MINIMAP_ANCHOR_LOCK_MS = 700;
export const TIMELINE_MINIMAP_DRAG_DEADZONE_PX = 4;
const TIMELINE_MINIMAP_POPOVER_EDGE_MARGIN_PX = 12;
const TIMELINE_MINIMAP_POPOVER_FALLBACK_HEIGHT_PX = 112;

interface ActiveAnchorLock {
  readonly threadKey: string;
  readonly itemIndex: number;
  readonly rowIndex: number;
  readonly expiresAtMs: number;
  settled: boolean;
}

interface TimelineMinimapAnchorLock {
  readonly lock: (input: {
    readonly threadKey: string;
    readonly itemIndex: number;
    readonly rowIndex: number;
    readonly nowMs?: number;
    readonly durationMs?: number;
  }) => void;
  readonly markSettled: (threadKey: string, itemIndex: number) => void;
  readonly clear: () => void;
  readonly resolveCurrentIndex: (
    threadKey: string,
    computedCurrentIndex: number | null,
    nowMs?: number,
  ) => number | null;
  readonly isLockedFor: (threadKey: string, nowMs?: number) => boolean;
}

/**
 * Holds a minimap click/keyboard jump target as the active current anchor across
 * smooth-scroll animation and brief row remeasurement, releasing immediately on
 * manual scroll intervention, thread switch, or once settled on target.
 */
export function createTimelineMinimapAnchorLock(): TimelineMinimapAnchorLock {
  let active: ActiveAnchorLock | null = null;

  const readValid = (threadKey: string, nowMs: number): ActiveAnchorLock | null => {
    if (!active) return null;
    if (active.threadKey !== threadKey || nowMs >= active.expiresAtMs) {
      active = null;
      return null;
    }
    return active;
  };

  return {
    lock: ({
      threadKey,
      itemIndex,
      rowIndex,
      nowMs = performance.now(),
      durationMs = TIMELINE_MINIMAP_ANCHOR_LOCK_MS,
    }) => {
      active = {
        threadKey,
        itemIndex,
        rowIndex,
        expiresAtMs: nowMs + Math.max(0, durationMs),
        settled: false,
      };
    },
    markSettled: (threadKey, itemIndex) => {
      if (active && active.threadKey === threadKey && active.itemIndex === itemIndex) {
        active.settled = true;
      }
    },
    clear: () => {
      active = null;
    },
    resolveCurrentIndex: (threadKey, computedCurrentIndex, nowMs = performance.now()) => {
      const current = readValid(threadKey, nowMs);
      if (!current) return computedCurrentIndex;
      if (current.settled && computedCurrentIndex === current.itemIndex) {
        active = null;
        return current.itemIndex;
      }
      return current.itemIndex;
    },
    isLockedFor: (threadKey, nowMs = performance.now()) => readValid(threadKey, nowMs) !== null,
  };
}

export function resolveClampedMinimapPopoverTopPx(input: {
  readonly railTopOffset: number;
  readonly railHeight: number;
  readonly activeTopPercent: number;
  readonly containerHeight: number;
  readonly popoverHeight: number;
  readonly topMarginPx?: number;
  readonly bottomInsetPx?: number;
}): number | null {
  if (
    !Number.isFinite(input.containerHeight) ||
    input.containerHeight <= 0 ||
    !Number.isFinite(input.railHeight) ||
    input.railHeight <= 0
  ) {
    return null;
  }
  const topMargin = input.topMarginPx ?? TIMELINE_MINIMAP_POPOVER_EDGE_MARGIN_PX;
  const bottomSafe = Math.max(
    TIMELINE_MINIMAP_POPOVER_EDGE_MARGIN_PX,
    (input.bottomInsetPx ?? 0) + TIMELINE_MINIMAP_POPOVER_EDGE_MARGIN_PX,
  );
  const measuredHeight =
    Number.isFinite(input.popoverHeight) && input.popoverHeight > 0
      ? input.popoverHeight
      : TIMELINE_MINIMAP_POPOVER_FALLBACK_HEIGHT_PX;
  const halfHeight = measuredHeight / 2;
  const clampedPercent = Math.max(0, Math.min(100, input.activeTopPercent));
  const desiredCenterY = input.railTopOffset + (clampedPercent / 100) * input.railHeight;
  const minCenterY = topMargin + halfHeight;
  const maxCenterY = Math.max(minCenterY, input.containerHeight - bottomSafe - halfHeight);
  return Math.max(minCenterY, Math.min(maxCenterY, desiredCenterY));
}
