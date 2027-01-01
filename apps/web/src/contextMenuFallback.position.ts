const VIEWPORT_MARGIN = 4;
const NATIVE_SURFACE_AVOID_GAP = 4;
const NATIVE_SURFACE_DIVIDER_MARGIN = 24;
const NATIVE_SURFACE_SELECTOR = '[data-native-surface-visible="true"]';
export const SUBMENU_OFFSET_X = 4;

interface MenuPoint {
  readonly left: number;
  readonly top: number;
}

interface NativeSurfaceBounds {
  readonly left: number;
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
}

function rectsOverlap(a: NativeSurfaceBounds, b: NativeSurfaceBounds): boolean {
  return a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
}

function readVisibleNativeSurfaces(ownerDocument: Document): NativeSurfaceBounds[] {
  if (typeof ownerDocument.querySelectorAll !== "function") return [];
  const surfaces: NativeSurfaceBounds[] = [];
  for (const element of ownerDocument.querySelectorAll(NATIVE_SURFACE_SELECTOR)) {
    if (typeof element.getBoundingClientRect !== "function") continue;
    const rect = element.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) continue;
    surfaces.push({ left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom });
  }
  return surfaces;
}

function overlapsAnySurface(
  left: number,
  top: number,
  width: number,
  height: number,
  surfaces: readonly NativeSurfaceBounds[],
): NativeSurfaceBounds | null {
  const candidate = { left, top, right: left + width, bottom: top + height };
  for (const surface of surfaces) {
    if (rectsOverlap(candidate, surface)) return surface;
  }
  return null;
}

export function resolveRootMenuPosition(
  position: { readonly x: number; readonly y: number } | undefined,
  anchorElement: HTMLElement | null,
): MenuPoint {
  if (position) {
    return { left: position.x, top: position.y };
  }
  if (anchorElement?.isConnected && typeof anchorElement.getBoundingClientRect === "function") {
    const rect = anchorElement.getBoundingClientRect();
    if (rect.width > 0 || rect.height > 0 || rect.left !== 0 || rect.top !== 0) {
      return { left: rect.left, top: rect.bottom };
    }
  }
  return { left: 0, top: 0 };
}

export function clampMenuPosition(
  menu: HTMLDivElement,
  preferredLeft: number,
  preferredTop: number,
  view: Window = window,
  ownerDocument: Document = menu.ownerDocument ?? document,
  avoidNativeSurfaces = true,
): void {
  const rect = menu.getBoundingClientRect();
  const width = menu.offsetWidth || rect.width;
  const height = menu.offsetHeight || rect.height;
  const maxLeft = Math.max(VIEWPORT_MARGIN, view.innerWidth - width - VIEWPORT_MARGIN);
  const maxTop = Math.max(VIEWPORT_MARGIN, view.innerHeight - height - VIEWPORT_MARGIN);
  let left = Math.min(Math.max(VIEWPORT_MARGIN, preferredLeft), maxLeft);
  const top = Math.min(Math.max(VIEWPORT_MARGIN, preferredTop), maxTop);

  if (avoidNativeSurfaces && width > 0 && height > 0) {
    const surfaces = readVisibleNativeSurfaces(ownerDocument);
    const hit = overlapsAnySurface(left, top, width, height, surfaces);
    // Flip left when right-clicking near the chat/preview divider and left space fits cleanly.
    if (hit && preferredLeft <= hit.left + NATIVE_SURFACE_DIVIDER_MARGIN) {
      const flippedLeft = Math.min(preferredLeft, hit.left - NATIVE_SURFACE_AVOID_GAP) - width;
      if (
        flippedLeft >= VIEWPORT_MARGIN &&
        !overlapsAnySurface(flippedLeft, top, width, height, surfaces)
      ) {
        left = flippedLeft;
      }
    }
  }

  menu.style.left = `${left}px`;
  menu.style.top = `${top}px`;
}

export function positionSubmenu(
  menu: HTMLDivElement,
  parentTrigger: HTMLButtonElement,
  preferredLeft: number,
  preferredTop: number,
  view: Window = window,
  ownerDocument: Document = menu.ownerDocument ?? document,
): void {
  // A fixed menu near the right edge shrinks to the space left; measure its real width.
  menu.style.width = "max-content";
  menu.style.maxWidth = "min(24rem, calc(100vw - 0.5rem))";
  const rect = menu.getBoundingClientRect();
  const width = menu.offsetWidth || rect.width;
  const height = menu.offsetHeight || rect.height;
  const triggerRect = parentTrigger.getBoundingClientRect();
  const roomLeft = triggerRect.left - SUBMENU_OFFSET_X;
  const roomRight = view.innerWidth - preferredLeft;
  let flipLeft = width > roomRight && roomLeft > roomRight;

  if (!flipLeft && width > 0 && height > 0) {
    const surfaces = readVisibleNativeSurfaces(ownerDocument);
    const maxTop = Math.max(VIEWPORT_MARGIN, view.innerHeight - height - VIEWPORT_MARGIN);
    const top = Math.min(Math.max(VIEWPORT_MARGIN, preferredTop), maxTop);
    const rightHit = overlapsAnySurface(preferredLeft, top, width, height, surfaces);
    if (rightHit && roomLeft - width >= VIEWPORT_MARGIN) {
      const candidateLeft = roomLeft - width;
      if (!overlapsAnySurface(candidateLeft, top, width, height, surfaces)) {
        flipLeft = true;
      }
    }
  }

  clampMenuPosition(
    menu,
    flipLeft ? roomLeft - width : preferredLeft,
    preferredTop,
    view,
    ownerDocument,
    false,
  );
}
