import { describe, expect, it } from "vite-plus/test";
import {
  computeDualScopeMemoryPreviews,
  computeMergedProjectMemory,
  createEditableMemoryCandidates,
} from "./extractProjectMemory.logic";

describe("extractProjectMemory.logic", () => {
  it("normalizes candidates, skips unchecked or blank rows, deduplicates existing lessons, and tracks UTF-8 byte limits", () => {
    const candidates = createEditableMemoryCandidates([
      "  Always   run vp lint before commit  ",
      "   ",
      "Prefer pure logic helpers beside components",
    ]);
    expect(candidates).toHaveLength(2);
    expect(candidates[0]?.targetScope).toBe("project");

    const merged = computeMergedProjectMemory(
      "- Existing rule\n- always run vp lint before commit\n",
      [
        candidates[0]!,
        { ...candidates[1]!, checked: true },
        { id: "c-blank", checked: true, text: "   " },
        { id: "c-off", checked: false, text: "Ignored lesson" },
      ],
    );

    expect(merged.selectedCount).toBe(2);
    expect(merged.content).toBe(
      "- Existing rule\n- always run vp lint before commit\n- Prefer pure logic helpers beside components\n",
    );
    expect(merged.nearLimit).toBe(false);
    expect(merged.overLimit).toBe(false);

    const near = computeMergedProjectMemory("", [
      { id: "big", checked: true, text: "a".repeat(3700) },
    ]);
    expect(near.nearLimit).toBe(true);
    expect(near.overLimit).toBe(false);

    const over = computeMergedProjectMemory("", [
      { id: "huge", checked: true, text: "a".repeat(4200) },
    ]);
    expect(over.overLimit).toBe(true);
    expect(over.nearLimit).toBe(false);
  });

  it("splits candidate previews across project and global scopes with configurable maxBytes", () => {
    const dual = computeDualScopeMemoryPreviews({
      existingProjectContent: "- Existing project rule\n",
      existingGlobalContent: "- Existing global rule\n",
      maxBytes: 8_192,
      candidates: [
        { id: "c-1", checked: true, text: "Project rule two", targetScope: "project" },
        { id: "c-2", checked: true, text: "Global rule two", targetScope: "global" },
      ],
    });
    expect(dual.totalSelectedCount).toBe(2);
    expect(dual.project.content).toBe("- Existing project rule\n- Project rule two\n");
    expect(dual.global.content).toBe("- Existing global rule\n- Global rule two\n");
    expect(dual.anyOverLimit).toBe(false);

    const unchosenOverLimitProject = computeDualScopeMemoryPreviews({
      existingProjectContent: "a".repeat(5_000),
      existingGlobalContent: "",
      maxBytes: 4_096,
      candidates: [{ id: "c-g", checked: true, text: "Global rule only", targetScope: "global" }],
    });
    expect(unchosenOverLimitProject.project.overLimit).toBe(true);
    expect(unchosenOverLimitProject.anyOverLimit).toBe(false);
  });
});
