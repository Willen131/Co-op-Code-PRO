import { create } from "zustand";

import type { BrowserSurfaceRect } from "./browserSurfaceStore";

export interface NativeSurfaceBridge {
  readonly saveChatLayout?: (layout: Readonly<Record<string, readonly unknown[]>>) => Promise<void>;
  readonly setBounds: (
    tabId: string,
    rect: BrowserSurfaceRect,
    visible: boolean,
    cornerRadius: number,
    zIndex: number,
    dpr: number,
  ) => Promise<void> | void;
  readonly setOcclusionRects?: (rects: readonly BrowserSurfaceRect[]) => Promise<void> | void;
}

export function getNativeSurfaceBridge(): NativeSurfaceBridge | undefined {
  if (typeof window === "undefined") return undefined;
  const surface = (
    window.desktopBridge?.preview as { nativeSurface?: NativeSurfaceBridge } | undefined
  )?.nativeSurface;
  return typeof surface?.setBounds === "function" ? surface : undefined;
}

const useReadyTabs = create<ReadonlySet<string>>(() => new Set<string>());

export function useNativeTabReady(tabId: string) {
  return useReadyTabs((tabs) => tabs.has(tabId));
}

export function setNativeTabReady(tabId: string, ready: boolean) {
  useReadyTabs.setState((tabs) => {
    if (tabs.has(tabId) === ready) return tabs;
    const next = new Set(tabs);
    if (ready) next.add(tabId);
    else next.delete(tabId);
    return next;
  }, true);
}
