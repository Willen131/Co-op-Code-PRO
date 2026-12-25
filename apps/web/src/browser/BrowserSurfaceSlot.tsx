import { useEffect, useLayoutEffect, useRef } from "react";

import { acquireBrowserSurface, type BrowserSurfaceRect } from "./browserSurfaceStore";
import { observeResize } from "../lib/observeResize";
import {
  getNativeSurfaceBridge,
  useNativeTabReady,
  type NativeSurfaceBridge,
} from "./nativeSurface";
import { useChatWorkspaceMode } from "./workspaceModeStore";

const PORTAL_OCCLUSION_SELECTOR =
  '[data-slot$="-backdrop"], [data-slot$="-popup"], [role="dialog"], [role="menu"], [role="listbox"], [role="tooltip"], [data-slot="toast-viewport"] > *, [data-preview-find-bar], [data-quit-hold-overlay]';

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

function reportOcclusionRects(bridge: NativeSurfaceBridge) {
  if (!bridge.setOcclusionRects) return;
  const slots = [...visibleNativeSlots.values()];
  const rects: BrowserSurfaceRect[] = [];
  if (slots.length > 0) {
    const portals = document.querySelectorAll<HTMLElement>(PORTAL_OCCLUSION_SELECTOR);
    for (const element of portals) {
      if (element.hasAttribute("hidden") || element.hasAttribute("data-closed")) continue;
      const style = window.getComputedStyle(element);
      if (style.display === "none" || style.visibility === "hidden") continue;
      const raw = element.getBoundingClientRect();
      if (raw.width <= 0 || raw.height <= 0) continue;
      const portalRect: BrowserSurfaceRect = {
        x: Math.floor(raw.left),
        y: Math.floor(raw.top),
        width: Math.ceil(raw.right) - Math.floor(raw.left),
        height: Math.ceil(raw.bottom) - Math.floor(raw.top),
      };
      for (const slot of slots) {
        if (element.contains(slot.element)) continue;
        const clipped = intersectRect(slot.rect, portalRect);
        if (clipped) rects.push(clipped);
      }
    }
  }
  const dpr = window.devicePixelRatio || 1;
  const key = `${dpr}@${rects.map((r) => `${r.x},${r.y},${r.width},${r.height}`).join("|")}`;
  if (key === lastOcclusionKey) return;
  lastOcclusionKey = key;
  void bridge.setOcclusionRects(rects)?.catch((error) => {
    if (lastOcclusionKey === key) lastOcclusionKey = "";
    console.warn("Failed to update native occlusion", error);
  });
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
    const mutationObserver = new MutationObserver(schedule);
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
  const visible =
    requested && (!getNativeSurfaceBridge() || (ready && chat === (workspace === "chat")));
  const presentationRef = useRef({ visible, cornerRadius, zIndex });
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
    let lease = workspace === "chat" ? null : acquireBrowserSurface(tabId, fitSourceContent);
    const update = () => {
      const rect = element.getBoundingClientRect();
      const presentation = presentationRef.current;
      const surfaceRect = {
        x: Math.round(rect.x),
        y: Math.round(rect.y),
        width: Math.max(1, Math.round(rect.width)),
        height: Math.max(1, Math.round(rect.height)),
      };
      const isVisible = presentation.visible && rect.width > 0 && rect.height > 0;
      const presented = lease?.present(
        surfaceRect,
        isVisible,
        presentation.cornerRadius,
        presentation.zIndex,
      );
      if (lease && presentation.visible && !presented) {
        lease.release();
        lease = acquireBrowserSurface(tabId, fitSourceContent);
        lease.present(
          surfaceRect,
          rect.width > 0 && rect.height > 0,
          presentation.cornerRadius,
          presentation.zIndex,
        );
      }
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
      const dpr = window.devicePixelRatio || 1;
      const key = [
        surfaceRect.x,
        surfaceRect.y,
        surfaceRect.width,
        surfaceRect.height,
        presentation.cornerRadius,
        presentation.zIndex,
        dpr,
      ].join(",");
      const previous = visibleNativeSlots.get(tabId);
      if (previous?.element === element && previous.key === key) return;
      if (previous) delete previous.element.dataset.nativeSurfaceVisible;
      const entry = { element, rect: surfaceRect, key };
      visibleNativeSlots.set(tabId, entry);
      element.dataset.nativeSurfaceVisible = "true";
      syncNativePreviewAttribute();
      void nativeSurface
        .setBounds(tabId, surfaceRect, true, presentation.cornerRadius, presentation.zIndex, dpr)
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
      lease?.release();
    };
  };

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Hide outgoing native windows before the next slot's layout effect shows its window.
  useLayoutEffect(() => {
    if (visible) return () => hideRef.current?.();
  }, [visible]);

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- synchronize native underlay occlusion rects with DOM portals
  useEffect(() => {
    const nativeSurface = getNativeSurfaceBridge();
    if (!visible || !nativeSurface) return;
    return startOcclusionObserver(nativeSurface);
  }, [visible]);

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- pushes visibility, radius and stacking to the desktop browser surface after layout
  useLayoutEffect(() => {
    presentationRef.current = { visible, cornerRadius, zIndex };
    updateRef.current?.();
  }, [
    cornerRadius,
    // oxlint-disable-next-line react/exhaustive-effect-dependencies -- A layoutVersion bump means the slot moved without resizing, so it re-presents at the new position.
    layoutVersion,
    visible,
    zIndex,
  ]);

  return <div ref={attachSurface} className={className} data-browser-surface-slot={tabId} />;
}
