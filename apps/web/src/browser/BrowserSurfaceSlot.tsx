import { useEffect, useLayoutEffect, useRef } from "react";

import {
  acquireBrowserSurface,
  useBrowserSurfaceStore,
  type BrowserSurfaceContentPresentation,
  type BrowserSurfaceRect,
} from "./browserSurfaceStore";
import { observeResize } from "../lib/observeResize";
import {
  getNativeSurfaceBridge,
  useNativeTabReady,
  type NativeSurfaceBridge,
} from "./nativeSurface";
import { useChatWorkspaceMode } from "./workspaceModeStore";

const MENU_OCCLUSION_SELECTOR = '[data-context-menu], [role="menu"]';
const MENU_OCCLUSION_SHADOW_MARGIN_PX = 12;
const PORTAL_OCCLUSION_SELECTOR =
  '[data-slot$="-backdrop"], [data-slot$="-popup"], [role="dialog"], [data-context-menu], [role="menu"], [role="listbox"], [role="tooltip"], [data-slot="toast-viewport"] > *, [data-preview-find-bar], [data-quit-hold-overlay]';

const visibleNativeSlots = new Map<
  string,
  { element: HTMLElement; rect: BrowserSurfaceRect; key: string }
>();
let activeOcclusionUsers = 0;
let stopOcclusionObserver: (() => void) | null = null;
let lastOcclusionKey = "";

function syncNativePreviewAttribute() {
  if (visibleNativeSlots.size > 0) {
    document.documentElement.dataset.nativePreviewActive = "true";
  } else {
    delete document.documentElement.dataset.nativePreviewActive;
  }
}

function intersectRect(a: BrowserSurfaceRect, b: BrowserSurfaceRect): BrowserSurfaceRect | null {
  const x = Math.max(a.x, b.x);
  const y = Math.max(a.y, b.y);
  const width = Math.min(a.x + a.width, b.x + b.width) - x;
  const height = Math.min(a.y + a.height, b.y + b.height) - y;
  if (width <= 0 || height <= 0) return null;
  return { x, y, width, height };
}

function observeDevicePixelRatio(onChange: () => void): () => void {
  if (typeof window.matchMedia !== "function") return () => {};
  let active = true;
  let media: MediaQueryList | null = null;
  const handleChange = () => {
    if (!active) return;
    watch();
    onChange();
  };
  const watch = () => {
    media?.removeEventListener("change", handleChange);
    const dpr = window.devicePixelRatio || 1;
    media = window.matchMedia(`(resolution: ${dpr}dppx)`);
    media.addEventListener("change", handleChange);
  };
  watch();
  return () => {
    active = false;
    media?.removeEventListener("change", handleChange);
    media = null;
  };
}

function snapRectToDpr(
  left: number,
  top: number,
  right: number,
  bottom: number,
  dpr: number,
  mode: "nearest" | "outward",
): BrowserSurfaceRect {
  const safeDpr = Number.isFinite(dpr) && dpr > 0 ? dpr : 1;
  const leftPx = mode === "outward" ? Math.floor(left * safeDpr) : Math.round(left * safeDpr);
  const topPx = mode === "outward" ? Math.floor(top * safeDpr) : Math.round(top * safeDpr);
  const rightPx = mode === "outward" ? Math.ceil(right * safeDpr) : Math.round(right * safeDpr);
  const bottomPx = mode === "outward" ? Math.ceil(bottom * safeDpr) : Math.round(bottom * safeDpr);
  return {
    x: leftPx / safeDpr,
    y: topPx / safeDpr,
    width: Math.max(0, rightPx - leftPx) / safeDpr,
    height: Math.max(0, bottomPx - topPx) / safeDpr,
  };
}

function resolvePortalOcclusionRect(
  element: HTMLElement,
  style: CSSStyleDeclaration,
  dpr: number,
): BrowserSurfaceRect | null {
  const raw = element.getBoundingClientRect();
  const isMenu = element.matches(MENU_OCCLUSION_SELECTOR);
  if (isMenu) {
    // Use unscaled layout box + shadow margin so popover scale-in never clips menu edges or shadows.
    const width = element.offsetWidth > 0 ? element.offsetWidth : raw.width;
    const height = element.offsetHeight > 0 ? element.offsetHeight : raw.height;
    if (width <= 0 || height <= 0) return null;
    const hasExplicitFixedOrigin =
      element.hasAttribute("data-context-menu") &&
      style.position === "fixed" &&
      element.style.left.endsWith("px") &&
      element.style.top.endsWith("px");
    const left = hasExplicitFixedOrigin
      ? Number.parseFloat(element.style.left)
      : raw.left - Math.max(0, (width - raw.width) / 2);
    const top = hasExplicitFixedOrigin
      ? Number.parseFloat(element.style.top)
      : raw.top - Math.max(0, (height - raw.height) / 2);
    if (!Number.isFinite(left) || !Number.isFinite(top)) return null;
    return snapRectToDpr(
      left - MENU_OCCLUSION_SHADOW_MARGIN_PX,
      top - MENU_OCCLUSION_SHADOW_MARGIN_PX,
      left + width + MENU_OCCLUSION_SHADOW_MARGIN_PX,
      top + height + MENU_OCCLUSION_SHADOW_MARGIN_PX,
      dpr,
      "outward",
    );
  }
  if (raw.width <= 0 || raw.height <= 0) return null;
  return snapRectToDpr(raw.left, raw.top, raw.right, raw.bottom, dpr, "outward");
}

function mutationAffectsMenu(mutations: readonly MutationRecord[]): boolean {
  for (const mutation of mutations) {
    if (
      mutation.target instanceof HTMLElement &&
      mutation.target.matches(MENU_OCCLUSION_SELECTOR)
    ) {
      return true;
    }
    for (const node of [...mutation.addedNodes, ...mutation.removedNodes]) {
      if (!(node instanceof HTMLElement)) continue;
      if (node.matches(MENU_OCCLUSION_SELECTOR) || node.querySelector(MENU_OCCLUSION_SELECTOR)) {
        return true;
      }
    }
  }
  return false;
}

function reportOcclusionRects(bridge: NativeSurfaceBridge) {
  if (!bridge.setOcclusionRects) return;
  const dpr = window.devicePixelRatio || 1;
  const slots = [...visibleNativeSlots.values()];
  const rects: BrowserSurfaceRect[] = [];
  if (slots.length > 0) {
    const portals = document.querySelectorAll<HTMLElement>(PORTAL_OCCLUSION_SELECTOR);
    for (const element of portals) {
      if (element.hasAttribute("hidden") || element.hasAttribute("data-closed")) continue;
      const style = window.getComputedStyle(element);
      if (style.display === "none" || style.visibility === "hidden") continue;
      const portalRect = resolvePortalOcclusionRect(element, style, dpr);
      if (!portalRect) continue;
      for (const slot of slots) {
        if (element.contains(slot.element)) continue;
        const clipped = intersectRect(slot.rect, portalRect);
        if (clipped) rects.push(clipped);
      }
    }
  }
  const key = `${dpr}@${rects
    .map(
      (r) =>
        `${Math.round(r.x * dpr)},${Math.round(r.y * dpr)},${Math.round(r.width * dpr)},${Math.round(r.height * dpr)}`,
    )
    .join("|")}`;
  if (key === lastOcclusionKey) return;
  lastOcclusionKey = key;
  void bridge.setOcclusionRects(rects)?.catch((error) => {
    if (lastOcclusionKey === key) lastOcclusionKey = "";
    console.warn("Failed to update native occlusion", error);
  });
}

export function syncNativeSurfaceOcclusionNow(): void {
  const bridge = getNativeSurfaceBridge();
  if (!bridge || visibleNativeSlots.size === 0) return;
  reportOcclusionRects(bridge);
}

function startOcclusionObserver(bridge: NativeSurfaceBridge): () => void {
  activeOcclusionUsers += 1;
  if (activeOcclusionUsers === 1) {
    let frameId: number | null = null;
    const observedPortals = new Map<Element, () => void>();
    const flush = () => {
      frameId = null;
      for (const [element, dispose] of observedPortals) {
        if (element.isConnected && element.matches(PORTAL_OCCLUSION_SELECTOR)) continue;
        dispose();
        observedPortals.delete(element);
      }
      for (const element of document.querySelectorAll(PORTAL_OCCLUSION_SELECTOR)) {
        if (observedPortals.has(element)) continue;
        observedPortals.set(element, observeResize(element, schedule));
      }
      reportOcclusionRects(bridge);
    };
    const schedule = () => {
      if (frameId === null) frameId = window.requestAnimationFrame(flush);
    };
    const handleMutations = (mutations: MutationRecord[]) => {
      if (mutationAffectsMenu(mutations)) {
        if (frameId !== null) {
          window.cancelAnimationFrame(frameId);
          frameId = null;
        }
        flush();
        return;
      }
      schedule();
    };
    const mutationObserver = new MutationObserver(handleMutations);
    mutationObserver.observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["hidden", "data-open", "data-closed", "style", "class"],
    });
    document.addEventListener("transitionend", schedule, true);
    document.addEventListener("animationend", schedule, true);
    const stopObservingDpr = observeDevicePixelRatio(schedule);
    window.addEventListener("resize", schedule);
    window.addEventListener("scroll", schedule, true);
    flush();
    stopOcclusionObserver = () => {
      if (frameId !== null) window.cancelAnimationFrame(frameId);
      mutationObserver.disconnect();
      for (const dispose of observedPortals.values()) dispose();
      stopObservingDpr();
      document.removeEventListener("transitionend", schedule, true);
      document.removeEventListener("animationend", schedule, true);
      window.removeEventListener("resize", schedule);
      window.removeEventListener("scroll", schedule, true);
      reportOcclusionRects(bridge);
    };
  }
  return () => {
    activeOcclusionUsers = Math.max(0, activeOcclusionUsers - 1);
    if (activeOcclusionUsers === 0 && stopOcclusionObserver) {
      stopOcclusionObserver();
      stopOcclusionObserver = null;
    }
  };
}

function createBrowserSurfaceLease(
  tabId: string,
  workspace: "chat" | "code",
  fitSourceContent: boolean,
) {
  let lease = workspace === "chat" ? null : acquireBrowserSurface(tabId, fitSourceContent);
  return {
    present(
      surfaceRect: BrowserSurfaceRect,
      visible: boolean,
      hasSize: boolean,
      cornerRadius: number,
      zIndex: number,
    ) {
      const presented = lease?.present(surfaceRect, visible && hasSize, cornerRadius, zIndex);
      if (lease && visible && !presented) {
        lease.release();
        lease = acquireBrowserSurface(tabId, fitSourceContent);
        lease.present(surfaceRect, hasSize, cornerRadius, zIndex);
      }
    },
    release() {
      lease?.release();
    },
  };
}

export function BrowserSurfaceSlot(props: {
  readonly tabId: string;
  readonly visible: boolean;
  readonly workspace?: "chat" | "code";
  readonly cornerRadius?: number;
  readonly zIndex?: number;
  readonly layoutVersion?: string | number;
  readonly className?: string;
  readonly fitSourceContent?: boolean;
}) {
  const {
    tabId,
    visible: requested,
    workspace = "code",
    cornerRadius = 0,
    zIndex = 30,
    layoutVersion,
    className,
    fitSourceContent = false,
  } = props;
  const chat = useChatWorkspaceMode();
  const ready = useNativeTabReady(tabId);
  const content = useBrowserSurfaceStore((state) =>
    workspace === "chat" ? null : (state.byTabId[tabId]?.content ?? null),
  );
  const visible =
    requested && (!getNativeSurfaceBridge() || (ready && chat === (workspace === "chat")));
  const presentationRef = useRef<{
    visible: boolean;
    cornerRadius: number;
    zIndex: number;
    content: BrowserSurfaceContentPresentation | null;
  }>({ visible, cornerRadius, zIndex, content });
  const updateRef = useRef<(() => void) | null>(null);
  const hideRef = useRef<(() => void) | null>(null);

  // The lease lives as long as this element for one tab, so the ref callback owns it.
  const attachSurface = (element: HTMLDivElement) => {
    const hide = () => {
      const previous = visibleNativeSlots.get(tabId);
      if (previous?.element !== element) return;
      visibleNativeSlots.delete(tabId);
      delete element.dataset.nativeSurfaceVisible;
      syncNativePreviewAttribute();
      const bridge = getNativeSurfaceBridge();
      if (!bridge) return;
      void bridge
        .setBounds(tabId, previous.rect, false, 0, 0, window.devicePixelRatio || 1)
        ?.catch((error) => console.warn("Failed to hide native tab", error));
      reportOcclusionRects(bridge);
    };
    hideRef.current = hide;
    const lease = createBrowserSurfaceLease(tabId, workspace, fitSourceContent);
    const update = () => {
      const rect = element.getBoundingClientRect();
      const dpr = window.devicePixelRatio || 1;
      const presentation = presentationRef.current;
      const snappedSlot = snapRectToDpr(
        rect.left,
        rect.top,
        rect.right,
        rect.bottom,
        dpr,
        "nearest",
      );
      const surfaceRect: BrowserSurfaceRect = {
        x: snappedSlot.x,
        y: snappedSlot.y,
        width: Math.max(1 / dpr, snappedSlot.width),
        height: Math.max(1 / dpr, snappedSlot.height),
      };
      const hasSize = rect.width > 0 && rect.height > 0;
      const isVisible = presentation.visible && hasSize;
      lease.present(
        surfaceRect,
        presentation.visible,
        hasSize,
        presentation.cornerRadius,
        presentation.zIndex,
      );
      const nativeSurface = getNativeSurfaceBridge();
      if (!nativeSurface) return;
      if (
        !isVisible ||
        document.visibilityState === "hidden" ||
        rect.right <= 0 ||
        rect.bottom <= 0 ||
        rect.left >= window.innerWidth ||
        rect.top >= window.innerHeight ||
        window.getComputedStyle(element).visibility !== "visible"
      ) {
        hide();
        return;
      }
      let nativeRect = surfaceRect;
      if (workspace !== "chat" && presentation.content !== null) {
        const contentLeft =
          surfaceRect.x + presentation.content.x - presentation.content.scrollLeft;
        const contentTop = surfaceRect.y + presentation.content.y - presentation.content.scrollTop;
        const snappedContent = snapRectToDpr(
          contentLeft,
          contentTop,
          contentLeft + presentation.content.width,
          contentTop + presentation.content.height,
          dpr,
          "nearest",
        );
        const clipped = intersectRect(surfaceRect, snappedContent);
        if (!clipped) {
          hide();
          return;
        }
        nativeRect = clipped;
      }
      const key = [
        Math.round(nativeRect.x * dpr),
        Math.round(nativeRect.y * dpr),
        Math.round(nativeRect.width * dpr),
        Math.round(nativeRect.height * dpr),
        presentation.cornerRadius,
        presentation.zIndex,
        dpr,
      ].join(",");
      const previous = visibleNativeSlots.get(tabId);
      if (previous?.element === element && previous.key === key) return;
      if (previous) delete previous.element.dataset.nativeSurfaceVisible;
      const entry = { element, rect: nativeRect, key };
      visibleNativeSlots.set(tabId, entry);
      element.dataset.nativeSurfaceVisible = "true";
      syncNativePreviewAttribute();
      void nativeSurface
        .setBounds(tabId, nativeRect, true, presentation.cornerRadius, presentation.zIndex, dpr)
        ?.catch((error) => {
          if (visibleNativeSlots.get(tabId) === entry) hide();
          console.warn("Failed to place native tab", error);
        });
      reportOcclusionRects(nativeSurface);
    };
    updateRef.current = update;
    update();
    const observed: Element[] = [element];
    // Inline shells animate without resizing the slot, so observe the shell too.
    const panel = element.closest('[data-preview-panel-mode="inline"]');
    if (panel) observed.push(panel);
    // Sidebar width changes move the slot without changing its size or column offset.
    observed.push(...document.querySelectorAll('[data-slot="sidebar-gap"]'));
    const stopObserving = observeResize(observed, update);
    const stopObservingDpr = observeDevicePixelRatio(update);
    document.addEventListener("visibilitychange", update);
    window.addEventListener("resize", update);
    window.addEventListener("scroll", update, true);
    return () => {
      stopObserving();
      stopObservingDpr();
      window.removeEventListener("resize", update);
      window.removeEventListener("scroll", update, true);
      if (updateRef.current === update) updateRef.current = null;
      document.removeEventListener("visibilitychange", update);
      if (hideRef.current === hide) hideRef.current = null;
      hide();
      lease.release();
    };
  };

  // Hide outgoing native windows before the next slot's layout effect shows its window.
  useLayoutEffect(() => {
    if (visible) return () => hideRef.current?.();
  }, [visible]);

  useEffect(() => {
    const nativeSurface = getNativeSurfaceBridge();
    if (!visible || !nativeSurface) return;
    return startOcclusionObserver(nativeSurface);
  }, [visible]);

  useLayoutEffect(() => {
    presentationRef.current = { visible, cornerRadius, zIndex, content };
    updateRef.current?.();
  }, [
    content,
    cornerRadius,
    // oxlint-disable-next-line react/exhaustive-effect-dependencies -- A layoutVersion bump means the slot moved without resizing, so it re-presents at the new position.
    layoutVersion,
    visible,
    zIndex,
  ]);

  return <div ref={attachSurface} className={className} data-browser-surface-slot={tabId} />;
}
