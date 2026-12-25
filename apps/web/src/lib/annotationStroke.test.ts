import { describe, expect, it } from "vite-plus/test";

import {
  addStrokePoint,
  openStrokePath,
  startStroke,
  strokeBounds,
} from "@coop-code/shared/annotationStroke";

describe("annotationStroke", () => {
  it("builds smoothed quadratic paths and bounds across points", () => {
    const stroke = startStroke({ x: 10, y: 20 });
    expect(openStrokePath(stroke)).toBe("M 10 20 L 10 20");

    expect(addStrokePoint(stroke, { x: 30, y: 40 })).toBeNull();
    expect(addStrokePoint(stroke, { x: 50, y: 10 })).toBeNull();
    expect(openStrokePath(stroke)).toBe("M 10 20 Q 30 40 40 25 L 50 10");

    expect(strokeBounds(stroke, 4)).toEqual({
      x: 3,
      y: 3,
      width: 54,
      height: 44,
    });
  });

  it("closes a path chunk every 100 quadratic segments", () => {
    const stroke = startStroke({ x: 0, y: 0 });
    let closed: string | null = null;
    for (let index = 1; index <= 101; index += 1) {
      closed = addStrokePoint(stroke, { x: index * 2, y: index });
    }
    expect(closed).not.toBeNull();
    expect(closed?.startsWith("M 0 0 Q ")).toBe(true);
    expect(stroke.openSegments).toBe(0);
    expect(stroke.openPath.startsWith("M ")).toBe(true);
  });
});
