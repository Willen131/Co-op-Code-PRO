const motionTiming = { duration: 150, easing: "ease-out" };
const rowTravel = (height: number) => Math.min(height, 40);
// Fades clone removed rows and animate clones and entries; intervening layout reads force reflows.
const MAX_FADED_ROWS_PER_UPDATE = 40;
const VIEWPORT_OVERSCAN_PX = 240;
const FULL_MEASURE_CHILD_LIMIT = 64;

type RowPosition = {
  top: number;
  left: number;
  width: number;
  height: number;
  section: string | undefined;
};
type ViewportBand = { top: number; bottom: number; scrollTop: number };

// Starting or finishing a run can carry a row across the whole list, so it fades out at its old
// place and in at its new one instead of sliding.
const crossesWorking = (from: RowPosition, to: RowPosition) =>
  from.section !== to.section && (from.section === "working" || to.section === "working");

function findScrollViewport(parent: HTMLElement): HTMLElement | null {
  const slot = parent.closest<HTMLElement>("[data-slot=scroll-area-viewport]");
  if (slot) return slot;
  let current = parent.parentElement;
  while (current !== null) {
    if (current.clientHeight > 0 && current.scrollHeight > current.clientHeight + 1) {
      return current;
    }
    current = current.parentElement;
  }
  return null;
}

function isUnlaidOutChild(node: HTMLElement): boolean {
  return node.offsetParent === null && node.offsetHeight === 0 && node.offsetTop === 0;
}

function findLaidOutPivot(
  children: readonly HTMLElement[],
  mid: number,
  lo: number,
  hi: number,
): number {
  for (let step = 0; ; step += 1) {
    const right = mid + step;
    const left = mid - step;
    const hasRight = right < hi;
    const hasLeft = step > 0 && left >= lo;
    if (!hasRight && !hasLeft) return -1;
    if (hasRight && !isUnlaidOutChild(children[right]!)) return right;
    if (hasLeft && !isUnlaidOutChild(children[left]!)) return left;
  }
}

function collectVisibleRange(
  parent: HTMLUListElement,
  exiting: ReadonlyMap<HTMLElement, Animation>,
): {
  readonly children: HTMLElement[];
  readonly start: number;
  readonly band: ViewportBand | null;
} {
  const children: HTMLElement[] = [];
  for (let i = 0; i < parent.children.length; i += 1) {
    const node = parent.children[i];
    if (node instanceof HTMLElement && !exiting.has(node)) children.push(node);
  }
  if (children.length <= FULL_MEASURE_CHILD_LIMIT) {
    return { children, start: 0, band: null };
  }
  const scroller = findScrollViewport(parent);
  if (!scroller || scroller.clientHeight <= 0) {
    return { children, start: 0, band: null };
  }
  const scrollerRect = scroller.getBoundingClientRect();
  const parentRect = parent.getBoundingClientRect();
  const band: ViewportBand = {
    top: scrollerRect.top - parentRect.top - VIEWPORT_OVERSCAN_PX,
    bottom: scrollerRect.bottom - parentRect.top + VIEWPORT_OVERSCAN_PX,
    scrollTop: scroller.scrollTop,
  };
  let lo = 0;
  let hi = children.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    const pivot = findLaidOutPivot(children, mid, lo, hi);
    if (pivot === -1) break;
    const node = children[pivot]!;
    if (node.offsetTop + node.offsetHeight < band.top) {
      lo = pivot + 1;
    } else {
      hi = pivot;
    }
  }
  return { children, start: Math.max(0, lo - 2), band };
}

function progress(animation: Animation) {
  return animation.playState === "finished"
    ? 1
    : (animation.effect?.getComputedTiming().progress ?? 0);
}

/** Position the list so all direct children's offsetTop share an origin. */
export function createSidebarListMotion(parent: HTMLUListElement) {
  let positions: Map<HTMLElement, RowPosition> | null = null;
  let mounted: Set<HTMLElement> | null = null;
  let disposed = false;
  const reducedMotion = parent.ownerDocument.defaultView?.matchMedia(
    "(prefers-reduced-motion: reduce)",
  );
  const running = new Map<HTMLElement, { animation: Animation; offset: number }>();
  const entering = new Map<HTMLElement, { animation: Animation; travel: number }>();
  const exiting = new Map<HTMLElement, Animation>();
  let released: { tops: Map<HTMLElement, number>; scrollTop: number } | null = null;
  let previousBand: ViewportBand | null = null;
  const scroller = findScrollViewport(parent);
  const originalPaddingBottom = parent.style.paddingBottom;
  let releasePadding = 0;
  let scrollTop = scroller?.scrollTop ?? 0;
  const setReleasePadding = (padding: number) => {
    releasePadding = padding;
    parent.style.paddingBottom = padding > 0 ? `${padding}px` : originalPaddingBottom;
  };
  const trimReleasePadding = () => {
    if (!scroller || releasePadding === 0) return;
    const top = scroller.scrollTop;
    const kept = releasePadding - (scroller.scrollHeight - scroller.clientHeight - top);
    setReleasePadding(0);
    if (top > scroller.scrollHeight - scroller.clientHeight) {
      setReleasePadding(Math.max(0, kept));
      scroller.scrollTop = top;
    }
  };
  const trackScroll = () => {
    const nextTop = scroller?.scrollTop ?? 0;
    if (nextTop < scrollTop) trimReleasePadding();
    scrollTop = nextTop;
  };
  scroller?.addEventListener?.("scroll", trackScroll, { passive: true });

  const remainingOffset = (node: HTMLElement) => {
    const current = running.get(node);
    const run = current ? current.offset * (1 - progress(current.animation)) : 0;
    const entry = entering.get(node);
    const enter = entry ? entry.travel * (1 - progress(entry.animation)) : 0;
    return run + enter;
  };
  const clearFades = () => {
    for (const entry of entering.values()) entry.animation.cancel();
    for (const animation of exiting.values()) animation.cancel();
    for (const node of exiting.keys()) node.remove();
    entering.clear();
    exiting.clear();
  };
  const fadeOut = (node: HTMLElement, position: RowPosition, travel: number, shift = 0) => {
    if (position.height === 0) return;
    const clone = node.cloneNode(true) as HTMLElement;
    for (const element of [clone, ...clone.querySelectorAll("*")]) {
      for (const attribute of Array.from(element.attributes)) {
        if (
          (attribute.name === "id" && element.namespaceURI !== "http://www.w3.org/2000/svg") ||
          attribute.name === "data-thread-item" ||
          attribute.name === "data-thread-selection-safe" ||
          attribute.name === "data-testid"
        ) {
          element.removeAttribute(attribute.name);
        }
      }
    }
    clone.setAttribute("aria-hidden", "true");
    clone.inert = true;
    Object.assign(clone.style, {
      position: "absolute",
      top: `${position.top + remainingOffset(node) + shift}px`,
      left: `${position.left}px`,
      width: `${position.width}px`,
      height: `${position.height}px`,
      margin: "0",
      boxSizing: "border-box",
      contentVisibility: "visible",
      transform: "none",
      transition: "none",
      pointerEvents: "none",
    });
    parent.append(clone);
    const entry = entering.get(node);
    const entryProgress = entry ? progress(entry.animation) : 1;
    const animation = clone.animate(
      [
        { opacity: entryProgress, transform: "translateY(0px)" },
        { opacity: 0, transform: `translateY(${travel}px)` },
      ],
      motionTiming,
    );
    exiting.set(clone, animation);
    animation.addEventListener(
      "finish",
      () => {
        clone.remove();
        exiting.delete(clone);
      },
      { once: true },
    );
  };

  const cancel = (node: HTMLElement) => {
    running.get(node)?.animation.cancel();
    running.delete(node);
  };
  const suspend = () => {
    for (const node of running.keys()) cancel(node);
    clearFades();
    positions = null;
    mounted = null;
    released = null;
    previousBand = null;
  };
  const move = (node: HTMLElement, offset: number) => {
    cancel(node);
    const entry = entering.get(node);
    if (entry) entry.travel = 0;
    if (offset === 0 && !entry) return;
    const animation = node.animate(
      [{ transform: `translateY(${offset}px)` }, { transform: "translateY(0px)" }],
      motionTiming,
    );
    running.set(node, { animation, offset });
    animation.addEventListener(
      "finish",
      () => {
        if (running.get(node)?.animation === animation) running.delete(node);
      },
      { once: true },
    );
  };

  return {
    update(animate: boolean) {
      if (disposed) return;
      // A hidden list (the closed narrow sheet stays mounted) reports zero
      // offsets, which would make the first pass after it opens animate every row.
      if (parent.getClientRects().length === 0) {
        suspend();
        return;
      }
      if (released !== null && scroller !== null) {
        // Removing drag-only overflow can clamp the viewport. Keep only the space the release
        // position needs; scrolling back up removes it without moving any visible row.
        const missing = released.scrollTop - (scroller.scrollHeight - scroller.clientHeight);
        if (missing > 0) setReleasePadding(releasePadding + missing);
        scroller.scrollTop = released.scrollTop;
      }
      trimReleasePadding();
      const { children, start, band } = collectVisibleRange(parent, exiting);
      const next = new Map<HTMLElement, RowPosition>();
      let trailingOverflow = 0;
      for (let i = start; i < children.length; i += 1) {
        const node = children[i]!;
        const top = node.offsetTop;
        const height = node.offsetHeight;
        next.set(node, {
          top,
          left: node.offsetLeft,
          width: node.offsetWidth,
          height,
          section: node.dataset?.sidebarSection,
        });
        if (band !== null && !isUnlaidOutChild(node) && top > band.bottom) {
          trailingOverflow += 1;
          if (trailingOverflow >= 2) break;
        }
      }
      const didScroll =
        previousBand !== null &&
        band !== null &&
        Math.abs(band.scrollTop - previousBand.scrollTop) > 1;
      const isScrolledIn = (position: RowPosition) =>
        didScroll &&
        previousBand !== null &&
        (position.top + position.height <= previousBand.top || position.top >= previousBand.bottom);
      const wasMounted = (node: HTMLElement) => mounted !== null && mounted.has(node);
      // Rows that fade out and back in instead of sliding across the list.
      const crossed = new Set<HTMLElement>();
      let fadeCount = 0;
      if (positions !== null) {
        for (const [node, position] of positions) {
          const nextPosition = next.get(node);
          if (nextPosition !== undefined && crossesWorking(position, nextPosition)) {
            crossed.add(node);
          }
          const removed = !nextPosition && node.parentElement !== parent;
          if ((removed || crossed.has(node)) && position.height > 0) fadeCount++;
        }
        for (const [node, position] of next) {
          if (
            ((!positions.has(node) && !wasMounted(node) && !isScrolledIn(position)) ||
              crossed.has(node)) &&
            position.height > 0
          ) {
            fadeCount++;
          }
        }
      }
      const kept = (node: HTMLElement) => next.has(node) && !crossed.has(node);
      const shouldAnimate =
        animate &&
        positions !== null &&
        !reducedMotion?.matches &&
        fadeCount <= MAX_FADED_ROWS_PER_UPDATE;
      // A removal near the bottom shrinks the list and the browser clamps scrollTop, moving
      // every row on screen; offsets include that shift so those rows slide instead of jump.
      let shift = 0;
      if (scroller !== null) {
        const max = Math.max(0, scroller.scrollHeight - scroller.clientHeight);
        if (scrollTop > max && scroller.scrollTop >= max - 1) {
          shift = scroller.scrollTop - scrollTop;
        }
      }
      const movedDelta = new Map<HTMLElement, number>();
      const nextOrder = [...next.keys()];
      if (!shouldAnimate) clearFades();
      else {
        for (const [node, position] of next) {
          const previousTop = crossed.has(node) ? undefined : positions!.get(node)?.top;
          if (previousTop === undefined || previousTop + shift === position.top) continue;
          movedDelta.set(node, previousTop + remainingOffset(node) - position.top + shift);
        }
        let oldRidingDelta: number | undefined;
        for (const [node, position] of positions!) {
          const retained = kept(node);
          if (!retained && (crossed.has(node) || node.parentElement !== parent)) {
            fadeOut(
              node,
              position,
              oldRidingDelta === undefined ? rowTravel(position.height) : -oldRidingDelta,
              shift,
            );
          }
          const moved = movedDelta.get(node);
          if (moved !== undefined) oldRidingDelta = moved;
          else if (retained) oldRidingDelta = remainingOffset(node);
        }
        // The clones above read these animations, so they stop only now.
        for (const node of crossed) {
          cancel(node);
          entering.get(node)?.animation.cancel();
          entering.delete(node);
        }
      }
      for (const [node, entry] of entering) {
        if (!next.has(node)) {
          entry.animation.cancel();
          entering.delete(node);
        }
      }
      for (const node of running.keys()) {
        if (!shouldAnimate || !next.has(node)) cancel(node);
      }
      if (shouldAnimate) {
        const nextRidingDeltas = new Array<number | undefined>(nextOrder.length);
        let currentRidingDelta: number | undefined;
        for (let index = 0; index < nextOrder.length; index += 1) {
          nextRidingDeltas[index] = currentRidingDelta;
          const node = nextOrder[index]!;
          const moved = movedDelta.get(node);
          if (moved !== undefined) currentRidingDelta = moved;
          else if (positions!.has(node) && !crossed.has(node)) {
            currentRidingDelta = remainingOffset(node);
          }
        }
        for (const [index, node] of nextOrder.entries()) {
          const position = next.get(node)!;
          const previousTop = positions!.get(node)?.top;
          if (previousTop === undefined || crossed.has(node)) {
            if (!crossed.has(node) && wasMounted(node)) {
              if (!didScroll && position.height > 0) {
                const delta = nextRidingDeltas[index];
                if (delta !== undefined && delta !== 0) move(node, delta);
              }
              continue;
            }
            if (position.height > 0 && (crossed.has(node) || !isScrolledIn(position))) {
              const delta = nextRidingDeltas[index];
              const travel = delta === undefined ? -rowTravel(position.height) : delta;
              const animation = node.animate(
                [
                  { opacity: 0, transform: `translateY(${travel}px)` },
                  { opacity: 1, transform: "translateY(0px)" },
                ],
                motionTiming,
              );
              entering.set(node, { animation, travel });
              animation.addEventListener(
                "finish",
                () => {
                  if (entering.get(node)?.animation === animation) entering.delete(node);
                },
                { once: true },
              );
            }
            continue;
          }
          const delta = movedDelta.get(node);
          // Computed progress includes easing; carry forward only our translation, never dnd-kit's
          // transforms.
          if (delta !== undefined) move(node, delta);
        }
      }
      if (released !== null) {
        if (!reducedMotion?.matches) {
          for (const [node, position] of next) {
            const top = released.tops.get(node);
            if (top !== undefined) move(node, top - position.top);
          }
        }
        released = null;
      }
      positions = next;
      mounted = new Set(children);
      previousBand = band;
      if (scroller !== null) scrollTop = scroller.scrollTop;
    },
    release(labelHeight = 0) {
      suspend();
      const offset = Math.min(labelHeight, scroller?.scrollTop ?? 0);
      const { children, start, band } = collectVisibleRange(parent, exiting);
      const origin = parent.getBoundingClientRect().top + offset;
      const snapshot = new Map<HTMLElement, number>();
      let trailingOverflow = 0;
      for (let i = start; i < children.length; i += 1) {
        const node = children[i]!;
        const top = node.getBoundingClientRect().top - origin;
        snapshot.set(node, top);
        if (band !== null && !isUnlaidOutChild(node) && top > band.bottom) {
          trailingOverflow += 1;
          if (trailingOverflow >= 2) break;
        }
      }
      released = { tops: snapshot, scrollTop: (scroller?.scrollTop ?? 0) - offset };
    },
    suspend,
    dispose() {
      suspend();
      scroller?.removeEventListener?.("scroll", trackScroll);
      parent.style.paddingBottom = originalPaddingBottom;
      disposed = true;
    },
  };
}
