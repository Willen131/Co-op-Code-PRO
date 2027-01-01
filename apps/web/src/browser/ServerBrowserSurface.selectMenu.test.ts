import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import { selectMenuAnchor, type PreviewStreamSelectMenu } from "./ServerBrowserSurface";

const sampleMenu: PreviewStreamSelectMenu = {
  id: "select-1",
  options: [
    { label: "One", disabled: false },
    { label: "Two", disabled: true },
  ],
  selectedIndex: 0,
  x: 100,
  y: 50,
  width: 200,
  height: 32,
};

describe("selectMenuAnchor", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("returns null when canvas or viewport is unavailable or empty", () => {
    expect(selectMenuAnchor(sampleMenu, null, { width: 800, height: 600 })).toBeNull();
    const zeroCanvas = { width: 0, height: 0 } as HTMLCanvasElement;
    expect(selectMenuAnchor(sampleMenu, zeroCanvas, { width: 800, height: 600 })).toBeNull();
    const validCanvas = { width: 800, height: 600 } as HTMLCanvasElement;
    expect(selectMenuAnchor(sampleMenu, validCanvas, null)).toBeNull();
  });

  it("projects page CSS coordinates through an object-contain canvas rect", () => {
    if (typeof globalThis.DOMRect === "undefined") {
      vi.stubGlobal("DOMRect", {
        fromRect: (rect: { x: number; y: number; width: number; height: number }) => rect,
      });
    }
    const canvas = {
      width: 1600,
      height: 800,
      getBoundingClientRect: () => ({
        left: 20,
        top: 10,
        width: 800,
        height: 600,
      }),
    } as unknown as HTMLCanvasElement;
    const anchor = selectMenuAnchor(sampleMenu, canvas, { width: 800, height: 400 });
    expect(anchor).not.toBeNull();
    // fit = min(800/1600, 600/800) = 0.5 => drawn size is 800x400 centered in 800x600 (top pad 100px)
    const rect = anchor!.getBoundingClientRect();
    expect(rect).toMatchObject({
      x: 120,
      y: 160,
      width: 200,
      height: 32,
    });
  });
});
