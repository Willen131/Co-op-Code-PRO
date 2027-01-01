import { describe, expect, it, vi } from "vite-plus/test";
import { createSidebarListMotion } from "./Sidebar.motion";

interface FakeAnimation {
  readonly keyframes: Keyframe[];
  playState: "running" | "finished";
  cancelled: boolean;
  cancel: () => void;
  addEventListener: () => void;
  effect: { getComputedTiming: () => { progress: number } };
}

class FakeMotionElement {
  readonly children: FakeMotionElement[] = [];
  readonly animations: FakeAnimation[] = [];
  parentElement: FakeMotionElement | null = null;
  offsetParent: FakeMotionElement | null = null;
  offsetTop: number;
  offsetLeft = 0;
  offsetWidth = 240;
  offsetHeight: number;
  clientHeight = 0;
  scrollHeight = 0;
  scrollTop = 0;
  style: Record<string, string> = {};
  dataset: Record<string, string> = {};
  inert = false;
  private rectTop = 0;
  private rectBottom = 0;
  private scroller: FakeMotionElement | null = null;

  readonly ownerDocument = {
    defaultView: {
      matchMedia: () => ({ matches: false }),
    },
  };

  constructor(
    readonly id: string,
    top = 0,
    height = 32,
  ) {
    this.offsetTop = top;
    this.offsetHeight = height;
  }

  setRect(top: number, bottom: number) {
    this.rectTop = top;
    this.rectBottom = bottom;
  }

  setScroller(scroller: FakeMotionElement) {
    this.scroller = scroller;
  }

  closest(selector: string) {
    return selector === "[data-slot=scroll-area-viewport]" ? this.scroller : null;
  }

  getClientRects() {
    return [{ top: this.rectTop, bottom: this.rectBottom }];
  }

  getBoundingClientRect() {
    return { top: this.rectTop, bottom: this.rectBottom, left: 0, width: 240 };
  }

  append(...nodes: FakeMotionElement[]) {
    for (const node of nodes) {
      node.parentElement = this;
      node.offsetParent = this;
      this.children.push(node);
    }
  }

  remove() {
    if (!this.parentElement) return;
    const index = this.parentElement.children.indexOf(this);
    if (index >= 0) this.parentElement.children.splice(index, 1);
    this.parentElement = null;
  }

  cloneNode() {
    return new FakeMotionElement(`${this.id}-clone`, this.offsetTop, this.offsetHeight);
  }

  querySelectorAll() {
    return [];
  }

  readonly attributes: Array<{ name: string }> = [];
  removeAttribute() {}
  setAttribute() {}

  animate(keyframes: Keyframe[]) {
    const animation: FakeAnimation = {
      keyframes,
      playState: "running",
      cancelled: false,
      cancel: () => {
        animation.cancelled = true;
      },
      addEventListener: () => {},
      effect: { getComputedTiming: () => ({ progress: 0 }) },
    };
    this.animations.push(animation);
    return animation as unknown as Animation;
  }
}

function layoutChildren(list: FakeMotionElement, rowHeight: number, scroller: FakeMotionElement) {
  for (let i = 0; i < list.children.length; i += 1) {
    list.children[i]!.offsetTop = i * rowHeight;
  }
  scroller.scrollHeight = list.children.length * rowHeight;
  list.setRect(-scroller.scrollTop, scroller.scrollHeight - scroller.scrollTop);
}

function hasFadeIn(row: FakeMotionElement): boolean {
  return row.animations.some(
    (animation) => animation.keyframes[0] !== undefined && "opacity" in animation.keyframes[0],
  );
}

describe("createSidebarListMotion clip-band pre-existing row tracking", () => {
  it("never triggers fadeIn on already-mounted rows shifting into view when an upper folder collapses", () => {
    vi.stubGlobal("HTMLElement", FakeMotionElement);
    try {
      const rowHeight = 32;
      const scroller = new FakeMotionElement("scroller");
      scroller.clientHeight = 600;
      scroller.setRect(0, 600);
      const list = new FakeMotionElement("list");
      list.setScroller(scroller);
      const rows = Array.from(
        { length: 120 },
        (_, i) => new FakeMotionElement(`row-${i}`, i * rowHeight, rowHeight),
      );
      list.append(...rows);
      layoutChildren(list, rowHeight, scroller);

      const motion = createSidebarListMotion(list as unknown as HTMLUListElement);
      motion.update(false);

      // Collapse upper folder (rows 1..15) so lower pre-existing rows 29..44 shift up into the clip band.
      const collapsed = list.children.splice(1, 15);
      for (const node of collapsed) node.parentElement = null;
      layoutChildren(list, rowHeight, scroller);

      motion.update(true);

      for (let i = 29; i <= 43; i += 1) {
        expect(hasFadeIn(rows[i]!), `row-${i} must not fadeIn`).toBe(false);
        expect(rows[i]!.animations[0]?.keyframes[0]).toEqual({ transform: "translateY(480px)" });
      }
      expect(rows[44]!.animations).toHaveLength(0);
      motion.dispose();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("never triggers fadeIn when a tall upper folder collapses past the entire clip band", () => {
    vi.stubGlobal("HTMLElement", FakeMotionElement);
    try {
      const rowHeight = 32;
      const scroller = new FakeMotionElement("scroller");
      scroller.clientHeight = 600;
      scroller.setRect(0, 600);
      const list = new FakeMotionElement("list");
      list.setScroller(scroller);
      const rows = Array.from(
        { length: 120 },
        (_, i) => new FakeMotionElement(`row-${i}`, i * rowHeight, rowHeight),
      );
      list.append(...rows);
      layoutChildren(list, rowHeight, scroller);

      const motion = createSidebarListMotion(list as unknown as HTMLUListElement);
      motion.update(false);

      // Collapse 40 rows (1280px > band.bottom 840px); rows 41..60 were completely outside the previous band.
      const collapsed = list.children.splice(1, 40);
      for (const node of collapsed) node.parentElement = null;
      layoutChildren(list, rowHeight, scroller);

      motion.update(true);

      for (let i = 41; i <= 60; i += 1) {
        expect(hasFadeIn(rows[i]!), `row-${i} must not fadeIn`).toBe(false);
        expect(rows[i]!.animations).toHaveLength(0);
      }
      motion.dispose();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("distinguishes newly mounted folder rows from pre-existing rows shifting into view on expand", () => {
    vi.stubGlobal("HTMLElement", FakeMotionElement);
    try {
      const rowHeight = 32;
      const scroller = new FakeMotionElement("scroller");
      scroller.clientHeight = 600;
      scroller.scrollTop = 1_600;
      scroller.setRect(0, 600);
      const list = new FakeMotionElement("list");
      list.setScroller(scroller);
      const rows = Array.from(
        { length: 120 },
        (_, i) => new FakeMotionElement(`row-${i}`, i * rowHeight, rowHeight),
      );
      list.append(...rows);
      layoutChildren(list, rowHeight, scroller);

      const motion = createSidebarListMotion(list as unknown as HTMLUListElement);
      motion.update(false);

      // Expand an upper folder above the viewport (10 new rows at index 2) and insert 1 genuinely new row in view.
      const upperExpanded = Array.from(
        { length: 10 },
        (_, i) => new FakeMotionElement(`upper-new-${i}`, 0, rowHeight),
      );
      for (const node of upperExpanded) {
        node.parentElement = list;
        node.offsetParent = list;
      }
      list.children.splice(2, 0, ...upperExpanded);
      const visibleNew = new FakeMotionElement("visible-new", 0, rowHeight);
      visibleNew.parentElement = list;
      visibleNew.offsetParent = list;
      list.children.splice(55, 0, visibleNew);
      layoutChildren(list, rowHeight, scroller);

      motion.update(true);

      // Pre-existing rows 35..41 shifted down from above band.top into the viewport: zero fadeIn!
      for (let i = 35; i <= 41; i += 1) {
        expect(hasFadeIn(rows[i]!), `pre-existing row-${i} must not fadeIn`).toBe(false);
      }
      // Genuinely newly mounted row inside viewport still receives fadeIn.
      expect(hasFadeIn(visibleNew)).toBe(true);
      motion.dispose();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("fades rows out and back in when crossing the working section instead of sliding across the list", () => {
    vi.stubGlobal("HTMLElement", FakeMotionElement);
    try {
      const rowHeight = 32;
      const scroller = new FakeMotionElement("scroller");
      scroller.clientHeight = 400;
      scroller.setRect(0, 400);
      const list = new FakeMotionElement("list");
      list.setScroller(scroller);
      const rows = Array.from({ length: 6 }, (_, i) => {
        const el = new FakeMotionElement(`row-${i}`, i * rowHeight, rowHeight);
        el.dataset.sidebarSection = i < 4 ? "active" : "working";
        return el;
      });
      list.append(...rows);
      layoutChildren(list, rowHeight, scroller);

      const motion = createSidebarListMotion(list as unknown as HTMLUListElement);
      motion.update(false);

      // Move row-1 from active into working at the bottom.
      const moved = rows[1]!;
      moved.dataset.sidebarSection = "working";
      list.children.splice(1, 1);
      list.children.push(moved);
      layoutChildren(list, rowHeight, scroller);

      motion.update(true);
      expect(hasFadeIn(moved)).toBe(true);
      // An exiting clone was appended to fade out in place.
      expect(list.children.some((child) => child.id === "row-1-clone")).toBe(true);
      motion.dispose();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("compensates browser scrollTop clamping when removing a row near the bottom", () => {
    vi.stubGlobal("HTMLElement", FakeMotionElement);
    try {
      const rowHeight = 40;
      const scroller = new FakeMotionElement("scroller");
      scroller.clientHeight = 200;
      scroller.scrollTop = 200;
      scroller.setRect(0, 200);
      const list = new FakeMotionElement("list");
      list.setScroller(scroller);
      const rows = Array.from(
        { length: 10 },
        (_, i) => new FakeMotionElement(`row-${i}`, i * rowHeight, rowHeight),
      );
      list.append(...rows);
      layoutChildren(list, rowHeight, scroller);

      const motion = createSidebarListMotion(list as unknown as HTMLUListElement);
      motion.update(false);

      // Remove the last row so max scrollTop clamps from 200 down to 160 (shift = -40).
      const removed = list.children.pop()!;
      removed.parentElement = null;
      scroller.scrollTop = 160;
      layoutChildren(list, rowHeight, scroller);

      motion.update(true);
      expect(rows[5]!.animations[0]?.keyframes[0]).toEqual({ transform: "translateY(-40px)" });
      motion.dispose();
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
