import { describe, expect, it } from "vite-plus/test";
import type { ProviderManagedSkillRow } from "@coop-code/contracts";

import { m } from "../../i18n/messages";
import {
  formatSkillLastUsedDate,
  formatSkillUsageSummary,
  mergeSkillUsageMetadata,
  normalizeSkillLastUsedAt,
  normalizeSkillUsageCount,
  readOptionalSkillUsage,
} from "./skillManager.logic";

describe("skillManager.logic", () => {
  it("normalizes optional usageCount and lastUsedAt without fabricating absent values", () => {
    expect(normalizeSkillUsageCount(undefined)).toBeUndefined();
    expect(normalizeSkillUsageCount(-1)).toBeUndefined();
    expect(normalizeSkillUsageCount(1.5)).toBeUndefined();
    expect(normalizeSkillUsageCount(0)).toBe(0);
    expect(normalizeSkillUsageCount(12)).toBe(12);

    expect(normalizeSkillLastUsedAt(undefined)).toBeUndefined();
    expect(normalizeSkillLastUsedAt(null)).toBeNull();
    expect(normalizeSkillLastUsedAt("")).toBeUndefined();
    expect(normalizeSkillLastUsedAt("not-a-date")).toBeUndefined();
    expect(normalizeSkillLastUsedAt(" 2026-12-28T10:00:00Z ")).toBe("2026-12-28T10:00:00Z");

    expect(readOptionalSkillUsage({ usageCount: 4, lastUsedAt: "2026-12-28T10:00:00Z" })).toEqual({
      usageCount: 4,
      lastUsedAt: "2026-12-28T10:00:00Z",
    });
    expect(readOptionalSkillUsage({ usageCount: -2, lastUsedAt: "bad" })).toEqual({});
  });

  it("formats unified usage summaries across count and lastUsedAt combinations", () => {
    const formattedDate = formatSkillLastUsedDate("2026-12-28T10:00:00Z");
    expect(formattedDate).not.toBeNull();

    expect(
      formatSkillUsageSummary({ usageCount: 3, lastUsedAt: "2026-12-28T10:00:00Z" }, m),
    ).toEqual({
      countLabel: "3 uses",
      lastUsedLabel: `Last used ${formattedDate}`,
      combined: `3 uses · Last used ${formattedDate}`,
    });

    expect(formatSkillUsageSummary({ usageCount: 1, lastUsedAt: null }, m)).toEqual({
      countLabel: "1 use",
      lastUsedLabel: null,
      combined: "1 use",
    });

    expect(formatSkillUsageSummary({ usageCount: 0, lastUsedAt: null }, m)).toEqual({
      countLabel: "0 uses",
      lastUsedLabel: null,
      combined: "0 uses",
    });

    expect(formatSkillUsageSummary({}, m)).toEqual({
      countLabel: null,
      lastUsedLabel: null,
      combined: null,
    });
  });

  it("merges RPC usage metadata into desktop rows by normalized path or name while preserving row values", () => {
    const desktopRows = [
      { name: "review", path: "C:\\Users\\dev\\.skills\\review\\SKILL.md", enabled: true },
      { name: "deploy", path: "/workspace/.skills/deploy/SKILL.md", enabled: true, usageCount: 9 },
      { name: "orphan", enabled: true },
    ];
    const rpcRows: ReadonlyArray<
      Pick<ProviderManagedSkillRow, "name" | "path" | "usageCount" | "lastUsedAt">
    > = [
      {
        name: "review",
        path: "c:/users/dev/.skills/review/SKILL.md",
        usageCount: 5,
        lastUsedAt: "2026-12-20T09:00:00Z",
      },
      {
        name: "deploy",
        path: "/workspace/.skills/deploy/SKILL.md",
        usageCount: 2,
        lastUsedAt: "2026-12-21T09:00:00Z",
      },
      {
        name: "orphan",
        path: "/other/orphan/SKILL.md",
        usageCount: 0,
        lastUsedAt: null,
      },
    ];

    expect(mergeSkillUsageMetadata(desktopRows, rpcRows)).toEqual([
      {
        name: "review",
        path: "C:\\Users\\dev\\.skills\\review\\SKILL.md",
        enabled: true,
        usageCount: 5,
        lastUsedAt: "2026-12-20T09:00:00Z",
      },
      {
        name: "deploy",
        path: "/workspace/.skills/deploy/SKILL.md",
        enabled: true,
        usageCount: 9,
        lastUsedAt: "2026-12-21T09:00:00Z",
      },
      {
        name: "orphan",
        enabled: true,
        usageCount: 0,
        lastUsedAt: null,
      },
    ]);
  });
});
