import { describe, expect, it } from "vite-plus/test";

import { isPointInSafePolygon } from "./safePolygon";

const refRect = { left: 20, right: 220, top: 100, bottom: 140, width: 200, height: 40 };
const rightPopup = { left: 224, right: 544, top: 100, bottom: 320, width: 320, height: 220 };
const bottomPopup = { left: 20, right: 260, top: 148, bottom: 260, width: 240, height: 112 };

describe("isPointInSafePolygon", () => {
  it.each([
    {
      name: "right diagonal toward bottom of popup",
      side: "right" as const,
      refRect,
      floatingRect: rightPopup,
      origin: { x: 180, y: 141 },
      point: { x: 200, y: 200 },
      expected: "polygon",
    },
    {
      name: "right straight down",
      side: "right" as const,
      refRect,
      floatingRect: rightPopup,
      origin: { x: 180, y: 141 },
      point: { x: 180, y: 165 },
      expected: "outside",
    },
    {
      name: "trough between reference and bottom popup",
      side: "bottom" as const,
      refRect,
      floatingRect: bottomPopup,
      origin: { x: 120, y: 138 },
      point: { x: 120, y: 144 },
      expected: "trough",
    },
  ])("$name -> $expected", ({ side, refRect, floatingRect, origin, point, expected }) => {
    expect(isPointInSafePolygon({ point, origin, refRect, floatingRect, side })).toBe(expected);
  });
});
