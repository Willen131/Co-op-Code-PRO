import { describe, expect, it } from "vite-plus/test";
import {
  resolveTimelineMinimapCurrentIndex,
  resolveTimelineMinimapCurrentInset,
  resolveTimelineMinimapHasPersistentGutter,
  resolveTimelineMinimapHitStripWidth,
  resolveTimelineMinimapVisibleRange,
  TIMELINE_MINIMAP_TARGET_OFFSET,
  TIMELINE_MINIMAP_TRAILING_TOLERANCE_PX,
} from "./MessagesTimeline.logic";
import {
  createTimelineMinimapAnchorLock,
  resolveClampedMinimapPopoverTopPx,
  TIMELINE_MINIMAP_ANCHOR_LOCK_MS,
} from "./timelineMinimapAnchor";
import {
  bucketTimelineMinimapItems,
  resolveTimelineMinimapPreview,
  resolveTimelineMinimapSlotIndexForItemIndex,
  TIMELINE_MINIMAP_MAX_SLOTS,
  type TimelineMinimapItem,
} from "./timelineMinimapItems";

describe("createTimelineMinimapAnchorLock", () => {
  it("holds target anchor during stabilization and releases on settle, clear, expiry, or thread switch", () => {
    const lock = createTimelineMinimapAnchorLock();
    lock.lock({ threadKey: "t1", itemIndex: 5, rowIndex: 10, nowMs: 100 });

    expect(lock.isLockedFor("t1", 200)).toBe(true);
    expect(lock.resolveCurrentIndex("t1", 3, 250)).toBe(5);
    expect(lock.resolveCurrentIndex("t1", 4, 400)).toBe(5);

    lock.markSettled("t1", 5);
    expect(lock.resolveCurrentIndex("t1", 4, 450)).toBe(5);
    expect(lock.resolveCurrentIndex("t1", 5, 460)).toBe(5);
    expect(lock.isLockedFor("t1", 461)).toBe(false);

    lock.lock({ threadKey: "t1", itemIndex: 2, rowIndex: 4, nowMs: 1_000 });
    expect(lock.resolveCurrentIndex("t2", 0, 1_050)).toBe(0);
    expect(lock.isLockedFor("t1", 1_051)).toBe(false);

    lock.lock({ threadKey: "t1", itemIndex: 6, rowIndex: 12, nowMs: 2_000 });
    expect(lock.resolveCurrentIndex("t1", 4, 2_000 + TIMELINE_MINIMAP_ANCHOR_LOCK_MS)).toBe(4);

    lock.lock({ threadKey: "t1", itemIndex: 7, rowIndex: 14, nowMs: 3_000 });
    lock.clear();
    expect(lock.resolveCurrentIndex("t1", 1, 3_010)).toBe(1);
  });
});

describe("calibrated minimap current-turn detection", () => {
  it("ignores trailing pixels of the previous turn after jumping with target offset", () => {
    const positions = [0, 60, 500, 550, 900];
    const sizes = [60, 444, 50, 350, 80];
    const rowIndices = [0, 2, 4];
    // Landed at turn 1 (row 2 at y=500) with 24px offset; row 1 extends 4px past 500 (504).
    const scroll = 500 - TIMELINE_MINIMAP_TARGET_OFFSET;
    const inset = resolveTimelineMinimapCurrentInset(scroll, 600);
    expect(inset).toBe(TIMELINE_MINIMAP_TARGET_OFFSET + TIMELINE_MINIMAP_TRAILING_TOLERANCE_PX);
    const range = resolveTimelineMinimapVisibleRange({
      startBuffered: 0,
      endBuffered: 4,
      scroll: scroll + inset,
      scrollLength: 600 - inset,
      positionAtIndex: (i) => positions[i],
      sizeAtIndex: (i) => sizes[i],
    });
    expect(
      resolveTimelineMinimapCurrentIndex({
        visibleStart: range.start,
        visibleEnd: range.end,
        rowIndices,
      }),
    ).toBe(1);
  });

  it("keeps a long reply anchored to its own prompt and preserves turn 0 at scroll top", () => {
    expect(resolveTimelineMinimapCurrentInset(0, 600)).toBe(0);
    expect(
      resolveTimelineMinimapCurrentIndex({ visibleStart: 3, visibleEnd: 4, rowIndices: [0, 2, 4] }),
    ).toBe(1);
    expect(
      resolveTimelineMinimapCurrentIndex({ visibleStart: 0, visibleEnd: 2, rowIndices: [1, 4] }),
    ).toBe(0);
  });
});

describe("bucketed slot lookup & popover clamping", () => {
  it("maps every item index consistently to its exact bucket when exceeding 80 slots", () => {
    const items: TimelineMinimapItem[] = Array.from({ length: 240 }, (_, i) => ({
      id: `item-${i}`,
      rowIndex: i * 2,
      userText: `Prompt ${i}`,
      assistantText: `Reply ${i}`,
    }));
    const slots = bucketTimelineMinimapItems(items);
    expect(slots).toHaveLength(TIMELINE_MINIMAP_MAX_SLOTS);
    for (let s = 0; s < slots.length; s += 1) {
      const slot = slots[s]!;
      expect(resolveTimelineMinimapSlotIndexForItemIndex(slots, slot.startItemIndex)).toBe(s);
      expect(resolveTimelineMinimapSlotIndexForItemIndex(slots, slot.endItemIndex)).toBe(s);
    }
  });

  it("clamps popover vertically away from top edge and bottom composer inset", () => {
    expect(
      resolveClampedMinimapPopoverTopPx({
        railTopOffset: 20,
        railHeight: 500,
        activeTopPercent: 0,
        containerHeight: 600,
        popoverHeight: 120,
        bottomInsetPx: 140,
      }),
    ).toBe(72);
    expect(
      resolveClampedMinimapPopoverTopPx({
        railTopOffset: 20,
        railHeight: 500,
        activeTopPercent: 100,
        containerHeight: 600,
        popoverHeight: 120,
        bottomInsetPx: 140,
      }),
    ).toBe(388);
  });
});

describe("semantic bucketing, measured gutter, and surrogate-safe preview", () => {
  it("promotes highest semantic priority (attention > milestone > user) per bucket", () => {
    const items: TimelineMinimapItem[] = Array.from({ length: 10 }, (_, i) => ({
      id: `item-${i}`,
      rowIndex: i * 2,
      kind: i === 2 ? "milestone" : i === 7 ? "attention" : "user",
      userText: `Item ${i}`,
      assistantText: null,
    }));
    const slots = bucketTimelineMinimapItems(items, 3);
    expect(slots.map((slot) => slot.kind)).toEqual(["milestone", "user", "attention"]);
  });

  it("accepts measured left sideGutter directly for split/canvas layouts", () => {
    expect(resolveTimelineMinimapHasPersistentGutter(52)).toBe(true);
    expect(resolveTimelineMinimapHasPersistentGutter(40)).toBe(false);
    expect(resolveTimelineMinimapHitStripWidth(52)).toBe(40);
  });

  it("never splits a UTF-16 surrogate pair when truncating long preview text", () => {
    const text = `${"a".repeat(1_499)}🚀tail`;
    const preview = resolveTimelineMinimapPreview({
      id: "emoji",
      rowIndex: 0,
      kind: "user",
      userText: text,
      assistantText: null,
    });
    expect(preview?.userText).toBe("a".repeat(1_499));
    expect(preview?.userText?.includes("\uFFFD")).toBe(false);
  });
});
