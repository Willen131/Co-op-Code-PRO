import { isMemoryScopeEnabled, ProjectId } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  appendCard,
  buildMemoryExportFilename,
  buildMemoryScopeEnabledPatch,
  buildProjectMemoryExportFilename,
  cardsToMarkdown,
  computeProjectMemoryBudget,
  GLOBAL_MEMORY_SELECT_VALUE,
  isLargeMemoryCapacityTier,
  isPresetMemoryCapacity,
  markdownToCards,
  moveCard,
  parseCustomMemoryCapacityKb,
  removeCard,
  resolveSelectedMemoryScope,
  trimMemoryToMaxBytes,
  updateCard,
} from "./ProjectMemoriesSettingsPanel.logic";

describe("ProjectMemoriesSettingsPanel.logic", () => {
  it("supports adding, editing, moving, and removing card entries", () => {
    const idCards = appendCard(markdownToCards("- alpha\n"), "beta");
    expect(idCards).toEqual([
      { id: "mem-1", text: "alpha" },
      { id: "mem-2", text: "beta" },
    ]);
    const edited = updateCard(idCards, "mem-1", "alpha-2");
    expect(cardsToMarkdown(moveCard(edited, 1, -1))).toBe("- beta\n- alpha-2\n");
    expect(removeCard(edited, "mem-1")).toEqual([{ id: "mem-2", text: "beta" }]);
  });

  it("tracks 4 KB UTF-8 capacity thresholds and safe multi-byte truncation", () => {
    expect(computeProjectMemoryBudget("- short rule\n")).toMatchObject({
      status: "normal",
      excessBytes: 0,
    });
    const near = "a".repeat(3600);
    expect(computeProjectMemoryBudget(near)).toMatchObject({
      byteLength: 3600,
      status: "near_limit",
      excessBytes: 0,
    });
    // Multi-byte UTF-8 ("经验" = 6 bytes per pair)
    const exceeded = "经验".repeat(700); // 4200 bytes > 4096
    const budget = computeProjectMemoryBudget(exceeded);
    expect(budget.status).toBe("exceeded");
    expect(budget.excessBytes).toBe(4200 - 4096);

    const trimmed = trimMemoryToMaxBytes(exceeded);
    const trimmedBudget = computeProjectMemoryBudget(trimmed);
    expect(trimmedBudget.byteLength).toBeLessThanOrEqual(4096);
    expect(trimmedBudget.status).not.toBe("exceeded");
    expect(trimmed.includes("\uFFFD")).toBe(false);
  });

  it("formats sanitized export filenames with .md extension", () => {
    expect(buildProjectMemoryExportFilename("Co-op Code: Desktop/Web", "proj-1")).toBe(
      "Co-op-Code-Desktop-Web.md",
    );
    expect(buildProjectMemoryExportFilename("   ", "proj-fallback")).toBe("proj-fallback.md");
    expect(buildMemoryExportFilename({ kind: "global" }, "Ignored")).toBe("_global.md");
    expect(
      buildMemoryExportFilename({ kind: "project", projectId: ProjectId.make("proj-1") }, "App"),
    ).toBe("App.md");
  });

  it("resolves global vs project scope and validates configurable capacity tiers (1..64 KB)", () => {
    const p1 = ProjectId.make("proj-1");
    const p2 = ProjectId.make("proj-2");
    expect(
      resolveSelectedMemoryScope({ selectedOverride: null, scopedProjectId: null, projectIds: [] }),
    ).toEqual({ kind: "global" });
    expect(
      resolveSelectedMemoryScope({
        selectedOverride: null,
        scopedProjectId: null,
        projectIds: [p1],
      }),
    ).toEqual({ kind: "global" });
    expect(
      resolveSelectedMemoryScope({
        selectedOverride: null,
        scopedProjectId: p2,
        projectIds: [p1, p2],
      }),
    ).toEqual({ kind: "project", projectId: p2 });
    expect(
      resolveSelectedMemoryScope({
        selectedOverride: GLOBAL_MEMORY_SELECT_VALUE,
        scopedProjectId: p2,
        projectIds: [p1, p2],
      }),
    ).toEqual({ kind: "global" });

    expect(isPresetMemoryCapacity(4_096)).toBe(true);
    expect(isPresetMemoryCapacity(3_072)).toBe(false);
    expect(parseCustomMemoryCapacityKb("1")).toBe(1_024);
    expect(parseCustomMemoryCapacityKb("64")).toBe(65_536);
    expect(parseCustomMemoryCapacityKb("0")).toBeNull();
    expect(parseCustomMemoryCapacityKb("65")).toBeNull();
    expect(isLargeMemoryCapacityTier(16_384)).toBe(false);
    expect(isLargeMemoryCapacityTier(32_768)).toBe(true);
    expect(computeProjectMemoryBudget("a".repeat(5_000), 8_192).status).toBe("normal");
    expect(trimMemoryToMaxBytes("- line one\n- line two overflow\n", 14)).toBe("- line one");

    const settings = {
      globalMemoryEnabled: false,
      projectMemoryEnabled: { [p1]: false },
    };
    expect(isMemoryScopeEnabled(undefined, { kind: "global" })).toBe(true);
    expect(isMemoryScopeEnabled(settings, { kind: "global" })).toBe(false);
    expect(isMemoryScopeEnabled(settings, { kind: "project", projectId: p1 })).toBe(false);
    expect(isMemoryScopeEnabled(settings, { kind: "project", projectId: p2 })).toBe(true);
    expect(buildMemoryScopeEnabledPatch({ kind: "global" }, false)).toEqual({
      globalMemoryEnabled: false,
    });
    expect(buildMemoryScopeEnabledPatch({ kind: "project", projectId: p1 }, false)).toEqual({
      projectMemoryEnabled: { [p1]: false },
    });
  });
});
