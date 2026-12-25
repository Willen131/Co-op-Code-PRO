import { describe, expect, it } from "vite-plus/test";

import { wholeUploadPercent } from "./uploadProgress.ts";

describe("wholeUploadPercent", () => {
  it("handles exact ratios that undercount under float multiplication and clamps out-of-range inputs", () => {
    expect(wholeUploadPercent(0.57)).toBe(57);
    expect(wholeUploadPercent(0.29)).toBe(29);
    expect(wholeUploadPercent(0.5699)).toBe(56);
    expect(wholeUploadPercent(0.999)).toBe(99);
    expect(wholeUploadPercent(1)).toBe(100);
    expect(wholeUploadPercent(1.5)).toBe(100);
    expect(wholeUploadPercent(-0.2)).toBe(0);
    expect(wholeUploadPercent(Number.NaN)).toBe(0);
    expect(wholeUploadPercent(Number.POSITIVE_INFINITY)).toBe(0);
  });
});
