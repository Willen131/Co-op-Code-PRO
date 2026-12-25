import { expect, it, vi } from "vite-plus/test";
import { render } from "../../test/render";
import "../index.css";
import { BrowserSurfaceSlot } from "./BrowserSurfaceSlot";
import { setNativeTabReady } from "./nativeSurface";

it("re-syncs setBounds and setOcclusionRects on cross-DPI matchMedia change", async () => {
  const setBounds = vi.fn();
  const setOcclusionRects = vi.fn();
  vi.stubGlobal("desktopBridge", {
    preview: {
      nativeSurface: {
        setBounds,
        setOcclusionRects,
      },
    },
  });

  let currentDpr = 1;
  using dprSpy = vi.spyOn(window, "devicePixelRatio", "get").mockImplementation(() => currentDpr);
  const originalMatchMedia = window.matchMedia.bind(window);
  const resolutionListeners = new Map<string, Set<EventListener>>();
  using matchMediaSpy = vi.spyOn(window, "matchMedia").mockImplementation((query: string) => {
    if (!query.startsWith("(resolution:")) return originalMatchMedia(query);
    let set = resolutionListeners.get(query);
    if (!set) {
      set = new Set();
      resolutionListeners.set(query, set);
    }
    const target = set;
    return {
      matches: query === `(resolution: ${currentDpr}dppx)`,
      media: query,
      onchange: null,
      addEventListener: (_type: string, listener: EventListener) => target.add(listener),
      removeEventListener: (_type: string, listener: EventListener) => target.delete(listener),
      addListener: () => {},
      removeListener: () => {},
      dispatchEvent: () => true,
    } as unknown as MediaQueryList;
  });

  setNativeTabReady("tab-dpi", true);
  try {
    await using screen = await render(
      <div style={{ position: "relative", width: 400, height: 300 }}>
        <BrowserSurfaceSlot
          tabId="tab-dpi"
          visible={true}
          className="h-[200px] w-[300px]"
        />
        <div
          role="dialog"
          style={{ position: "fixed", left: 10, top: 10, width: 120, height: 80 }}
        />
      </div>,
    );
    await vi.waitFor(() => {
      expect(setBounds).toHaveBeenCalled();
      expect(setOcclusionRects).toHaveBeenCalled();
    });
    expect(setBounds.mock.calls.at(-1)?.[5]).toBe(1);
    const boundsBefore = setBounds.mock.calls.length;
    const occlusionBefore = setOcclusionRects.mock.calls.length;

    currentDpr = 1.5;
    for (const listener of Array.from(resolutionListeners.get("(resolution: 1dppx)") ?? [])) {
      listener(new Event("change"));
    }

    await vi.waitFor(() => {
      expect(setBounds.mock.calls.length).toBeGreaterThan(boundsBefore);
      expect(setOcclusionRects.mock.calls.length).toBeGreaterThan(occlusionBefore);
    });
    expect(setBounds.mock.calls.at(-1)?.[5]).toBe(1.5);
    expect(resolutionListeners.get("(resolution: 1.5dppx)")?.size).toBeGreaterThan(0);

    // Ensure a second cross-DPI transition (1.5 -> 2) also fires via re-armed listener.
    const boundsMid = setBounds.mock.calls.length;
    currentDpr = 2;
    for (const listener of Array.from(resolutionListeners.get("(resolution: 1.5dppx)") ?? [])) {
      listener(new Event("change"));
    }
    await vi.waitFor(() => {
      expect(setBounds.mock.calls.length).toBeGreaterThan(boundsMid);
    });
    expect(setBounds.mock.calls.at(-1)?.[5]).toBe(2);
    expect(screen.container.querySelector('[data-browser-surface-slot="tab-dpi"]')).not.toBeNull();
  } finally {
    setNativeTabReady("tab-dpi", false);
    vi.unstubAllGlobals();
    void dprSpy;
    void matchMediaSpy;
  }
});
