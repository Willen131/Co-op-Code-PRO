import { describe, expect, it } from "vite-plus/test";

import { formatCompactDuration, UNAVAILABLE_DASH } from "./telemetryFormat";

describe("formatCompactDuration", () => {
  it.each([null, NaN, Infinity, -Infinity, -1, 0])("hides unavailable duration %s", (ms) => {
    expect(formatCompactDuration(ms)).toBe(UNAVAILABLE_DASH);
  });

  it.each([
    [1, "<1s"],
    [999, "<1s"],
    [1000, "1s"],
    [12_499, "12s"],
    [23_500, "24s"],
    [59_600, "1m"],
    [185_000, "3m05s"],
    [300_000, "5m"],
    [2_518_000, "41m58s"],
    [3_599_500, "1h"],
    [3_660_000, "1h01m"],
    [5_820_000, "1h37m"],
    [7_200_000, "2h"],
  ] as const)("formats %i ms as %s", (ms, expected) => {
    expect(formatCompactDuration(ms)).toBe(expected);
  });
});
