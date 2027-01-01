import "~/index.css";

import { describe, expect, it, vi } from "vite-plus/test";
import { act, render } from "../../../test/render";
import {
  bucketTimelineMinimapItems,
  createTimelineMinimapStore,
  TimelineMinimap,
} from "./TimelineMinimap";
import { TIMELINE_MINIMAP_MAX_SLOTS, type TimelineMinimapItem } from "./timelineMinimapItems";

function makeItems(count: number): TimelineMinimapItem[] {
  return Array.from({ length: count }, (_, index) => ({
    id: `turn-${index}`,
    rowIndex: index * 2,
    userText: `**Prompt ${index}** with [link](https://example.com/${index})`,
    assistantText: `Assistant reply for turn ${index}.`,
  }));
}

function createMinimapHost(height = 500) {
  const container = document.createElement("div");
  container.style.cssText = `position:relative;height:${height}px;width:640px;`;
  return container;
}

describe("TimelineMinimap", () => {
  it("ignores follow jitter on the last turn but restores the live end state as soon as a turn is added", () => {
    const store = createTimelineMinimapStore();
    const hidden = store.getSnapshot(1);
    store.update({ currentIndex: 1, hitStripWidth: 40 });
    const last = store.getSnapshot(2);
    store.update({ atEnd: true });
    expect(store.getSnapshot(1)).toBe(hidden);
    expect(store.getSnapshot(2)).toBe(last);
    expect(store.getSnapshot(3).atEnd).toBe(true);
    store.update({ atEnd: false });
    expect(store.getSnapshot(3).atEnd).toBe(false);
    store.update({ currentIndex: 0 });
    expect(store.getSnapshot(2).currentIndex).toBe(0);
  });

  it("keeps navigation snapshot stable while currentIndex moves between interior turns", () => {
    const store = createTimelineMinimapStore();
    store.update({ hasPersistentGutter: true, hitStripWidth: 40, currentIndex: 2, atEnd: true });
    const navAt2 = store.getNavigationSnapshot(6);
    expect(navAt2).toMatchObject({ canGoPrevious: true, canGoNext: false });
    store.update({ currentIndex: 3, atEnd: true });
    expect(store.getNavigationSnapshot(6)).toBe(navAt2);
    store.update({ currentIndex: 5, atEnd: true });
    expect(store.getNavigationSnapshot(6)).toBe(navAt2);
    store.update({ currentIndex: 0, atEnd: false });
    expect(store.getNavigationSnapshot(6)).toMatchObject({ canGoPrevious: false, canGoNext: true });
  });

  it("enforces 3-tier non-occluding highlights with at most 1 current bar and no fisheye", async () => {
    const items = makeItems(6);
    const store = createTimelineMinimapStore();
    store.update({ hasPersistentGutter: true, hitStripWidth: 40, currentIndex: 2, atEnd: false });
    store.setSlotInView("turn-1", true);
    store.setSlotInView("turn-2", true);
    store.setSlotInView("turn-3", true);
    const stripMap = new Map<string, HTMLSpanElement>();
    const onSelect = vi.fn();

    await using screen = await render(
      <TimelineMinimap
        threadKey="env:t1"
        items={items}
        store={store}
        stripMap={stripMap}
        onWheel={vi.fn()}
        onSelect={onSelect}
      />,
      { container: createMinimapHost() },
    );

    const strips = [...screen.container.querySelectorAll<HTMLSpanElement>("[data-minimap-strip]")];
    expect(strips).toHaveLength(6);
    expect(strips.filter((strip) => strip.dataset.current === "true")).toHaveLength(1);
    expect(strips[2]?.dataset.current).toBe("true");
    expect(strips[1]?.dataset.inView).toBe("true");
    expect(strips[3]?.dataset.inView).toBe("true");
    expect(strips.every((strip) => !strip.className.includes("bg-emerald-accent"))).toBe(true);
    expect(strips.every((strip) => !strip.className.includes("scale-x-[0.667]"))).toBe(true);

    // Hovering an in-view slot marks it active without clearing currentIndex on slot 2.
    const rail = screen.getByRole("button", { name: /Jump to message/i }).element();
    const rect = rail.getBoundingClientRect();
    await act(() => {
      rail.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          clientX: rect.left + 8,
          clientY: rect.top + (1 / 5) * rect.height,
        }),
      );
    });
    expect(strips[1]?.dataset.active).toBe("true");
    expect(strips[1]?.dataset.inView).toBe("true");
    expect(strips[2]?.dataset.current).toBe("true");
    expect(strips.filter((strip) => strip.dataset.current === "true")).toHaveLength(1);

    // Prev/Next paging wrappers respond to group-hover/minimap and group-focus-within/minimap.
    const prevWrapper = screen
      .getByRole("button", { name: "Previous turn" })
      .element()
      .closest("span");
    expect(prevWrapper?.className).toContain("group-hover/minimap:opacity-100");
    expect(prevWrapper?.className).toContain("group-focus-within/minimap:opacity-100");
  });

  it("unifies >80-slot bucketing pointer mapping, popover alignment, and keyboard original item selection", async () => {
    const items = makeItems(240);
    const slots = bucketTimelineMinimapItems(items);
    const store = createTimelineMinimapStore();
    store.update({ hasPersistentGutter: true, hitStripWidth: 40, currentIndex: 0, atEnd: false });
    const stripMap = new Map<string, HTMLSpanElement>();
    const onSelect = vi.fn();

    await using screen = await render(
      <TimelineMinimap
        threadKey="env:large"
        items={items}
        slots={slots}
        store={store}
        stripMap={stripMap}
        bottomInsetPx={120}
        onWheel={vi.fn()}
        onSelect={onSelect}
      />,
      { container: createMinimapHost(480) },
    );

    const strips = [...screen.container.querySelectorAll<HTMLSpanElement>("[data-minimap-strip]")];
    expect(strips).toHaveLength(TIMELINE_MINIMAP_MAX_SLOTS);

    const rail = screen.getByRole("button", { name: /Jump to message/i }).element();
    const rect = rail.getBoundingClientRect();
    await act(() => {
      rail.dispatchEvent(
        new MouseEvent("click", {
          bubbles: true,
          clientX: rect.left + 8,
          clientY: rect.top + rect.height,
        }),
      );
    });
    // Pointer resolves against full items.length even while visual strips stay capped at 80.
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect.mock.calls[0]?.[0]).toBe(items[239]);

    // Clicking inside a bucketed slot reaches intermediate items, not only startItemIndex.
    onSelect.mockClear();
    await act(() => {
      rail.dispatchEvent(
        new MouseEvent("click", {
          bubbles: true,
          clientX: rect.left + 8,
          clientY: rect.top + (1 / 239) * rect.height,
        }),
      );
    });
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect.mock.calls[0]?.[0]).toBe(items[1]);

    // Keyboard End + Enter passes the exact original items[239], not a stripped preview clone.
    onSelect.mockClear();
    await act(() => {
      (rail as HTMLButtonElement).focus();
      rail.dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true }));
    });
    expect(strips[79]?.dataset.active).toBe("true");
    const popover = screen.container.querySelector<HTMLElement>("[data-minimap-popover]");
    expect(popover).not.toBeNull();
    const hostRect = screen.container.getBoundingClientRect();
    const popRect = popover!.getBoundingClientRect();
    expect(popRect.bottom).toBeLessThanOrEqual(hostRect.bottom - 120 + 1);
    expect(popRect.top).toBeGreaterThanOrEqual(hostRect.top + 10);

    await act(() => {
      rail.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    });
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect.mock.calls[0]?.[0]).toBe(items[239]);
    expect(onSelect.mock.calls[0]?.[0]?.userText).toContain("**Prompt 239**");
  });

  it("supports pointer-down vertical drag scrubbing with micro-jitter deadzone and thread reset", async () => {
    const items = makeItems(8);
    const store = createTimelineMinimapStore();
    store.update({ hasPersistentGutter: true, hitStripWidth: 40, currentIndex: 0, atEnd: false });
    const stripMap = new Map<string, HTMLSpanElement>();
    const onSelect = vi.fn();

    await using screen = await render(
      <TimelineMinimap
        threadKey="env:scrub-a"
        items={items}
        store={store}
        stripMap={stripMap}
        onWheel={vi.fn()}
        onSelect={onSelect}
      />,
      { container: createMinimapHost() },
    );

    const rail = screen.getByRole("button", { name: /Jump to message/i }).element();
    const rect = rail.getBoundingClientRect();
    const startY = rect.top + rect.height * 0.15;

    // Movement within the 4px deadzone stays a smooth click-jump, not a drag scrub.
    await act(() => {
      rail.dispatchEvent(
        new PointerEvent("pointerdown", {
          bubbles: true,
          button: 0,
          pointerId: 1,
          clientX: rect.left + 8,
          clientY: startY,
        }),
      );
      rail.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          buttons: 1,
          pointerId: 1,
          clientX: rect.left + 8,
          clientY: startY + 2,
        }),
      );
      rail.dispatchEvent(
        new PointerEvent("pointerup", {
          bubbles: true,
          pointerId: 1,
          clientX: rect.left + 8,
          clientY: startY + 2,
        }),
      );
      rail.dispatchEvent(
        new MouseEvent("click", {
          bubbles: true,
          clientX: rect.left + 8,
          clientY: startY + 2,
        }),
      );
    });
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect.mock.calls[0]?.[1]).toEqual({ animated: true });

    // Vertical drag beyond deadzone scrubs instantaneously and suppresses trailing click.
    onSelect.mockClear();
    const endY = rect.top + rect.height * 0.85;
    await act(() => {
      rail.dispatchEvent(
        new PointerEvent("pointerdown", {
          bubbles: true,
          button: 0,
          pointerId: 2,
          clientX: rect.left + 8,
          clientY: startY,
        }),
      );
      rail.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          buttons: 1,
          pointerId: 2,
          clientX: rect.left + 8,
          clientY: endY,
        }),
      );
      rail.dispatchEvent(
        new PointerEvent("pointerup", {
          bubbles: true,
          pointerId: 2,
          clientX: rect.left + 8,
          clientY: endY,
        }),
      );
      rail.dispatchEvent(
        new MouseEvent("click", { bubbles: true, clientX: rect.left + 8, clientY: endY }),
      );
    });
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect.mock.calls[0]?.[1]).toEqual({ animated: false });
    expect(screen.container.querySelector("[data-minimap-popover]")).not.toBeNull();

    // Switching threadKey clears transient active popover state immediately.
    await screen.rerender(
      <TimelineMinimap
        threadKey="env:scrub-b"
        items={items}
        store={store}
        stripMap={stripMap}
        onWheel={vi.fn()}
        onSelect={onSelect}
      />,
    );
    expect(screen.container.querySelector("[data-minimap-popover]")).toBeNull();
  });

  it("removes global window mouse-release listeners on unmount with zero leaks", async () => {
    const active = new Map<string, Set<EventListenerOrEventListenerObject>>();
    const addSpy = vi
      .spyOn(window, "addEventListener")
      .mockImplementation((type, listener, opts) => {
        if (type === "mouseup" || type === "mousemove") {
          let bucket = active.get(type);
          if (!bucket) {
            bucket = new Set();
            active.set(type, bucket);
          }
          bucket.add(listener);
        }
        EventTarget.prototype.addEventListener.call(window, type, listener, opts);
      });
    const removeSpy = vi
      .spyOn(window, "removeEventListener")
      .mockImplementation((type, listener, opts) => {
        active.get(type)?.delete(listener);
        EventTarget.prototype.removeEventListener.call(window, type, listener, opts);
      });
    using _spies = {
      [Symbol.dispose]: () => {
        addSpy.mockRestore();
        removeSpy.mockRestore();
      },
    };

    const items = makeItems(4);
    const store = createTimelineMinimapStore();
    store.update({ hasPersistentGutter: true, hitStripWidth: 40, currentIndex: 1, atEnd: false });
    const stripMap = new Map<string, HTMLSpanElement>();
    {
      await using screen = await render(
        <TimelineMinimap
          threadKey="env:leak"
          items={items}
          store={store}
          stripMap={stripMap}
          onWheel={vi.fn()}
          onSelect={vi.fn()}
        />,
        { container: createMinimapHost() },
      );
      const rail = screen.getByRole("button", { name: /Jump to message/i }).element();
      await act(() => {
        rail.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, buttons: 1 }));
      });
      expect(
        (active.get("mouseup")?.size ?? 0) + (active.get("mousemove")?.size ?? 0),
      ).toBeGreaterThan(0);
    }
    expect(active.get("mouseup")?.size ?? 0).toBe(0);
    expect(active.get("mousemove")?.size ?? 0).toBe(0);
  });

  it("renders three-tier semantic strips and semantic badge in hover preview", async () => {
    const items: TimelineMinimapItem[] = [
      { id: "u-0", rowIndex: 0, kind: "user", userText: "Initial prompt", assistantText: "Done" },
      {
        id: "m-1",
        rowIndex: 2,
        kind: "milestone",
        semanticTag: "plan",
        userText: "Architecture migration plan",
        assistantText: null,
      },
      {
        id: "a-2",
        rowIndex: 4,
        kind: "attention",
        semanticTag: "approval",
        userText: "git push origin main",
        assistantText: null,
      },
    ];
    const store = createTimelineMinimapStore();
    store.update({ hasPersistentGutter: true, hitStripWidth: 40, currentIndex: 0, atEnd: false });
    const stripMap = new Map<string, HTMLSpanElement>();

    await using screen = await render(
      <TimelineMinimap
        threadKey="env:semantic"
        items={items}
        store={store}
        stripMap={stripMap}
        onWheel={vi.fn()}
        onSelect={vi.fn()}
      />,
      { container: createMinimapHost() },
    );

    const strips = [...screen.container.querySelectorAll<HTMLSpanElement>("[data-minimap-strip]")];
    expect(strips.map((strip) => strip.dataset.kind)).toEqual(["user", "milestone", "attention"]);

    const rail = screen.getByRole("button", { name: /Jump to message/i }).element();
    const rect = rail.getBoundingClientRect();
    await act(() => {
      rail.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          clientX: rect.left + 8,
          clientY: rect.top + rect.height,
        }),
      );
    });
    const badge = screen.container.querySelector<HTMLElement>(
      '[data-minimap-semantic-badge="attention"]',
    );
    expect(badge).not.toBeNull();
    expect(badge?.textContent).toContain("Approval needed");
  });
});
