import { RunId } from "@coop-code/contracts";
import type { TimestampFormat } from "@coop-code/contracts/settings";
import { describe, expect, it, vi } from "vite-plus/test";

import { usageLimitRecoveryBannerItem } from "./UsageLimitRecoveryBanner";

const stoppedAt = new Date(2026, 9, 20, 12, 0);

function bannerDescription(resetAt: Date, timestampFormat: TimestampFormat) {
  return usageLimitRecoveryBannerItem({
    runId: RunId.make("run-1"),
    errorCode: null,
    resetAt: resetAt.toISOString(),
    stoppedAt: stoppedAt.toISOString(),
    settled: false,
    requestPending: false,
    snoozedUntil: null,
    recovery: null,
    timestampFormat,
    onChange: async () => {},
  }).description;
}

describe("usageLimitRecoveryBannerItem", () => {
  it.each([
    [
      "12-hour",
      `Resets ${new Intl.DateTimeFormat(undefined, {
        hour: "numeric",
        minute: "2-digit",
        hour12: true,
        timeZone: "UTC",
      }).format(new Date("2026-10-20T17:30:00Z"))}`,
    ],
    ["24-hour", "Resets 17:30"],
  ] as const)("formats a same-day reset with the %s setting", (timestampFormat, expected) => {
    using _now = vi.spyOn(Date, "now").mockReturnValue(stoppedAt.getTime());
    expect(bannerDescription(new Date(2026, 9, 20, 17, 30), timestampFormat)).toBe(expected);
  });

  it("names the day when the reset is tomorrow", () => {
    using _now = vi.spyOn(Date, "now").mockReturnValue(stoppedAt.getTime());
    expect(bannerDescription(new Date(2026, 9, 21, 17, 30), "24-hour")).toBe(
      "Resets tomorrow at 17:30",
    );
  });

  it.each([
    ["same-day past reset", new Date(2026, 9, 20, 18, 0)],
    ["next-day past reset", new Date(2026, 9, 21, 10, 0)],
  ] as const)("shows expired copy when %s has passed", (_label, now) => {
    using _now = vi.spyOn(Date, "now").mockReturnValue(now.getTime());
    expect(bannerDescription(new Date(2026, 9, 20, 17, 30), "24-hour")).toBe(
      "The reset time has passed. Retry the thread manually.",
    );
  });

  it("keeps showing a future snoozed resume time even after resetAt passes", () => {
    const resetAt = new Date(2026, 9, 20, 17, 30);
    const snoozedUntil = new Date(2026, 9, 20, 19, 0);
    using _now = vi.spyOn(Date, "now").mockReturnValue(new Date(2026, 9, 20, 18, 0).getTime());
    const item = usageLimitRecoveryBannerItem({
      runId: RunId.make("run-1"),
      errorCode: null,
      resetAt: resetAt.toISOString(),
      stoppedAt: stoppedAt.toISOString(),
      settled: false,
      requestPending: false,
      snoozedUntil: snoozedUntil.toISOString(),
      recovery: {
        runId: RunId.make("run-1"),
        resetAt: resetAt.toISOString(),
        autoResume: true,
        snooze: true,
      },
      timestampFormat: "24-hour",
      onChange: async () => {},
    });
    expect(item.description).toBe("Resumes 19:00");
  });
});
