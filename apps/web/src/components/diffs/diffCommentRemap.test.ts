import { hydratePartialDiff, parseDiffFromFile, type FileDiffMetadata } from "@pierre/diffs";
import { parsePatchFiles } from "@pierre/diffs/utils/parsePatchFiles";
import { describe, expect, it } from "vite-plus/test";

import { buildDiffReviewComment } from "~/reviewCommentContext";

import {
  createDiffCommentRemapState,
  reconcileDiffCommentRemapState,
  remapDetachedCommentAnchor,
  remapDiffCommentRange,
  switchDiffCommentRangeSide,
} from "./diffCommentRemap";
import { buildFileDiffSnapshot, computeLineEditHunks } from "./diffLineEditMap";

function fullDiff(
  oldLines: ReadonlyArray<string>,
  newLines: ReadonlyArray<string>,
  name = "app.ts",
): FileDiffMetadata {
  return parseDiffFromFile(
    { name, contents: oldLines.length > 0 ? `${oldLines.join("\n")}\n` : "" },
    { name, contents: newLines.length > 0 ? `${newLines.join("\n")}\n` : "" },
  );
}

function patchDiff(patch: string, name = "app.ts"): FileDiffMetadata {
  const parsed = parsePatchFiles(
    `diff --git a/${name} b/${name}\n--- a/${name}\n+++ b/${name}\n${patch}`,
    { cacheKeyPrefix: `${name}:${patch.length}` },
  );
  return parsed[0]!.files[0]!;
}

describe("computeLineEditHunks", () => {
  it("computes minimal insertion, deletion, and replacement hunks", () => {
    expect(computeLineEditHunks(["a", "b", "c"], ["a", "x", "y", "b", "c"])).toEqual([
      { oldStart: 2, oldCount: 0, newStart: 2, newCount: 2 },
    ]);
    expect(computeLineEditHunks(["a", "b", "c", "d"], ["a", "d"])).toEqual([
      { oldStart: 2, oldCount: 2, newStart: 2, newCount: 0 },
    ]);
    expect(computeLineEditHunks(["a", "b", "c"], ["a", "B", "c"])).toEqual([
      { oldStart: 2, oldCount: 1, newStart: 2, newCount: 1 },
    ]);
  });
});

describe("remapDiffCommentRange", () => {
  it("shifts single and multi-line comments for insertions above, inside, and below", () => {
    const base = ["l1", "l2", "l3", "l4", "l5"];
    const prev = buildFileDiffSnapshot(fullDiff(base, ["l1", "l2", "added", "l3", "l4", "l5"]));
    const next = buildFileDiffSnapshot(
      fullDiff(base, ["top1", "top2", "l1", "l2", "added", "mid", "l3", "l4", "l5", "bottom"]),
    );

    expect(
      remapDiffCommentRange(prev, next, {
        start: 3,
        side: "additions",
        end: 3,
        endSide: "additions",
      }),
    ).toEqual({
      status: "remapped",
      range: { start: 5, side: "additions", end: 5, endSide: "additions" },
    });

    // Multi-line range L3..L4 expands to L5..L7 when "mid" is inserted inside the range.
    expect(
      remapDiffCommentRange(prev, next, {
        start: 3,
        side: "additions",
        end: 4,
        endSide: "additions",
      }),
    ).toEqual({
      status: "remapped",
      range: { start: 5, side: "additions", end: 7, endSide: "additions" },
    });

    // Comment above any edit stays unchanged.
    const belowOnly = buildFileDiffSnapshot(
      fullDiff(base, ["l1", "l2", "added", "l3", "l4", "l5", "tail"]),
    );
    expect(
      remapDiffCommentRange(prev, belowOnly, {
        start: 3,
        side: "additions",
        end: 3,
        endSide: "additions",
      }),
    ).toEqual({
      status: "unchanged",
      range: { start: 3, side: "additions", end: 3, endSide: "additions" },
    });
  });

  it("handles deletions above, partial deletions inside ranges, and complete deletion", () => {
    const base = ["l1", "l2", "l3", "l4", "l5"];
    const prev = buildFileDiffSnapshot(
      fullDiff(base, ["l1", "ins1", "ins2", "ins3", "l2", "l3", "l4", "l5"]),
    );

    // Delete line above (l1) -> ins1..ins3 shifts from 2..4 to 1..3.
    const deletedAbove = buildFileDiffSnapshot(
      fullDiff(base, ["ins1", "ins2", "ins3", "l2", "l3", "l4", "l5"]),
    );
    expect(
      remapDiffCommentRange(prev, deletedAbove, {
        start: 2,
        side: "additions",
        end: 4,
        endSide: "additions",
      }),
    ).toEqual({
      status: "remapped",
      range: { start: 1, side: "additions", end: 3, endSide: "additions" },
    });

    // Delete first line of range (ins1) -> shrinks to surviving ins2..ins3 at 2..3.
    const deletedStart = buildFileDiffSnapshot(
      fullDiff(base, ["l1", "ins2", "ins3", "l2", "l3", "l4", "l5"]),
    );
    expect(
      remapDiffCommentRange(prev, deletedStart, {
        start: 2,
        side: "additions",
        end: 4,
        endSide: "additions",
      }),
    ).toEqual({
      status: "remapped",
      range: { start: 2, side: "additions", end: 3, endSide: "additions" },
    });

    // Delete all added lines in range -> detached with gap anchor for undo/re-insertion.
    const deletedAll = buildFileDiffSnapshot(fullDiff(base, ["l1", "l2", "l3", "l4", "l5"]));
    const detached = remapDiffCommentRange(prev, deletedAll, {
      start: 2,
      side: "additions",
      end: 4,
      endSide: "additions",
    });
    expect(detached).toEqual({
      status: "deleted",
      range: null,
      detachedAnchor: {
        side: "additions",
        gapLine: 2,
        deletedLines: ["ins1", "ins2", "ins3"],
        reversed: false,
      },
    });
  });
});

describe("in-place edits, side handling, and partial diffs", () => {
  it("keeps comments anchored on in-place edits and simultaneous insertions", () => {
    const base = ["a", "b", "c", "d"];
    const prev = buildFileDiffSnapshot(fullDiff(base, ["a", "b", "const x = 1;", "d"]));
    const next = buildFileDiffSnapshot(
      fullDiff(base, ["header1", "header2", "a", "b", "const x = 2;", "d"]),
    );

    expect(
      remapDiffCommentRange(prev, next, {
        start: 3,
        side: "additions",
        end: 3,
        endSide: "additions",
      }),
    ).toEqual({
      status: "remapped",
      range: { start: 5, side: "additions", end: 5, endSide: "additions" },
    });
  });

  it("keeps deletions-side comments stable on right edits and remaps cross-side endpoints independently", () => {
    const base = ["old1", "old2", "old3", "old4"];
    const prev = buildFileDiffSnapshot(fullDiff(base, ["old1", "NEW2", "old3", "old4"]));
    const next = buildFileDiffSnapshot(
      fullDiff(base, ["pre1", "pre2", "old1", "NEW2", "old3", "old4"]),
    );

    // Pure deletions comment stays on old line 2.
    expect(
      remapDiffCommentRange(prev, next, {
        start: 2,
        side: "deletions",
        end: 2,
        endSide: "deletions",
      }),
    ).toEqual({
      status: "unchanged",
      range: { start: 2, side: "deletions", end: 2, endSide: "deletions" },
    });

    // Cross-side range (deletions:2 -> additions:2) keeps start at 2 and shifts end to 4.
    expect(
      remapDiffCommentRange(prev, next, {
        start: 2,
        side: "deletions",
        end: 2,
        endSide: "additions",
      }),
    ).toEqual({
      status: "remapped",
      range: { start: 2, side: "deletions", end: 4, endSide: "additions" },
    });

    // When the base itself changes (+2 lines inserted in old file), deletions comments shift too.
    const rebased = buildFileDiffSnapshot(
      fullDiff(["base0", "base1", ...base], ["pre1", "pre2", "old1", "NEW2", "old3", "old4"]),
    );
    expect(
      remapDiffCommentRange(next, rebased, {
        start: 2,
        side: "deletions",
        end: 2,
        endSide: "deletions",
      }),
    ).toEqual({
      status: "remapped",
      range: { start: 4, side: "deletions", end: 4, endSide: "deletions" },
    });
  });

  it("switches context lines from additions to deletions on delete and maps explicit side switches with offset", () => {
    const base = ["l1", "l2", "l3", "l4"];
    const prevDiff = fullDiff(base, ["extra1", "extra2", "l1", "l2", "l3", "L4"]);
    const prev = buildFileDiffSnapshot(prevDiff);

    // Explicit side switch on context line l2: old line 2 <-> new line 4.
    expect(
      switchDiffCommentRangeSide(prevDiff, {
        start: 4,
        side: "additions",
        end: 4,
        endSide: "additions",
      }),
    ).toEqual({ start: 2, side: "deletions", end: 2, endSide: "deletions" });
    expect(
      switchDiffCommentRangeSide(prevDiff, {
        start: 2,
        side: "deletions",
        end: 2,
        endSide: "deletions",
      }),
    ).toEqual({ start: 4, side: "additions", end: 4, endSide: "additions" });

    // Explicit side switch on paired change block (l4 <-> L4): old line 4 <-> new line 6.
    expect(
      switchDiffCommentRangeSide(prevDiff, {
        start: 6,
        side: "additions",
        end: 6,
        endSide: "additions",
      }),
    ).toEqual({ start: 4, side: "deletions", end: 4, endSide: "deletions" });

    // Pure insertion (extra1 at new line 1) has no deletions peer -> null.
    expect(
      switchDiffCommentRangeSide(prevDiff, {
        start: 1,
        side: "additions",
        end: 1,
        endSide: "additions",
      }),
    ).toBeNull();

    // Deleting context line l2 on additions moves comment to deletions line 2.
    const afterDelete = buildFileDiffSnapshot(
      fullDiff(base, ["extra1", "extra2", "l1", "l3", "L4"]),
    );
    expect(
      remapDiffCommentRange(prev, afterDelete, {
        start: 4,
        side: "additions",
        end: 4,
        endSide: "additions",
      }),
    ).toEqual({
      status: "side-switched",
      range: { start: 2, side: "deletions", end: 2, endSide: "deletions" },
    });
  });

  it("remaps partial git patches across newly created earlier hunks and hydration", () => {
    const prevPartial = patchDiff(
      [
        "@@ -10,4 +10,5 @@",
        " line 10",
        "+target line",
        " line 11",
        " line 12",
        " line 13",
        "",
      ].join("\n"),
    );
    const nextPartial = patchDiff(
      [
        "@@ -1,3 +1,5 @@",
        " line 1",
        "+ins 1",
        "+ins 2",
        " line 2",
        " line 3",
        "@@ -10,4 +12,5 @@",
        " line 10",
        "+target line edited",
        " line 11",
        " line 12",
        " line 13",
        "",
      ].join("\n"),
    );

    expect(
      remapDiffCommentRange(
        buildFileDiffSnapshot(prevPartial),
        buildFileDiffSnapshot(nextPartial),
        { start: 11, side: "additions", end: 11, endSide: "additions" },
      ),
    ).toEqual({
      status: "remapped",
      range: { start: 13, side: "additions", end: 13, endSide: "additions" },
    });

    // Hydrating a partial diff without edits produces zero shift.
    const oldLines = Array.from({ length: 15 }, (_, i) => `line ${i + 1}\n`);
    const newLines = [...oldLines.slice(0, 10), "target line\n", ...oldLines.slice(10)];
    const hydrated = patchDiff(
      [
        "@@ -10,4 +10,5 @@",
        " line 10",
        "+target line",
        " line 11",
        " line 12",
        " line 13",
        "",
      ].join("\n"),
    );
    hydratePartialDiff("merge", hydrated, {
      oldFile: { name: "app.ts", contents: oldLines.join("") },
      newFile: { name: "app.ts", contents: newLines.join("") },
    });
    expect(
      remapDiffCommentRange(buildFileDiffSnapshot(prevPartial), buildFileDiffSnapshot(hydrated), {
        start: 11,
        side: "additions",
        end: 11,
        endSide: "additions",
      }),
    ).toEqual({
      status: "unchanged",
      range: { start: 11, side: "additions", end: 11, endSide: "additions" },
    });
  });
});

describe("undo restoration and state reconciliation", () => {
  it("restores deleted, partially deleted, and side-switched comments on exact undo", () => {
    const base = ["l1", "l2", "l3", "l4", "l5"];
    const rev0 = fullDiff(base, ["l1", "insA", "insB", "l2", "l3", "l4", "l5"]);
    const rev1 = fullDiff(base, ["l1", "l2", "l3", "l4", "l5"]); // insA & insB deleted
    const rev2 = fullDiff(base, ["l1", "l3", "l4", "l5"]); // context l2 deleted -> moves to deletions

    const addedComment = buildDiffReviewComment({
      id: "c-added",
      sectionId: "unstaged",
      sectionTitle: "Uncommitted",
      filePath: "app.ts",
      fileDiff: rev0,
      range: { start: 2, side: "additions", end: 3, endSide: "additions" },
      text: "Check inserted block",
    })!;
    const contextComment = buildDiffReviewComment({
      id: "c-ctx",
      sectionId: "unstaged",
      sectionTitle: "Uncommitted",
      filePath: "app.ts",
      fileDiff: rev0,
      range: { start: 4, side: "additions", end: 4, endSide: "additions" },
      text: "Check context line",
    })!;

    let comments = [addedComment, contextComment];
    let state = createDiffCommentRemapState();
    const run = (fileDiff: FileDiffMetadata) => {
      const result = reconcileDiffCommentRemapState({
        state,
        files: [{ fileDiff, filePath: "app.ts", fileKey: "app.ts" }],
        pendingFilePaths: new Set(),
        sectionId: "unstaged",
        sectionTitle: "Uncommitted",
        reviewComments: comments,
        draft: null,
        selectedLines: null,
      });
      state = result.state;
      for (const updated of result.storeUpdates) {
        comments = comments.map((c) => (c.id === updated.id ? updated : c));
      }
      return result;
    };

    // Initial mount at rev0.
    const r0 = run(rev0);
    expect(r0.resolvedRangesById.get("c-added")).toEqual({
      start: 2,
      side: "additions",
      end: 3,
      endSide: "additions",
    });
    expect(r0.resolvedRangesById.get("c-ctx")).toEqual({
      start: 4,
      side: "additions",
      end: 4,
      endSide: "additions",
    });

    // rev1: insA..insB deleted -> c-added detaches, c-ctx shifts from L4 to L2.
    const r1 = run(rev1);
    expect(r1.resolvedRangesById.get("c-added")).toBeNull();
    expect(r1.resolvedRangesById.get("c-ctx")).toEqual({
      start: 2,
      side: "additions",
      end: 2,
      endSide: "additions",
    });

    // rev2: context l2 deleted -> c-ctx switches from additions L2 to deletions L2.
    const r2 = run(rev2);
    expect(r2.resolvedRangesById.get("c-ctx")).toEqual({
      start: 2,
      side: "deletions",
      end: 2,
      endSide: "deletions",
    });
    expect(comments.find((c) => c.id === "c-ctx")?.rangeLabel).toBe("-2");

    // Undo back to rev0 -> c-added re-attaches at L2..L3 and c-ctx switches back to additions L4!
    const rUndo = run(rev0);
    expect(rUndo.resolvedRangesById.get("c-added")).toEqual({
      start: 2,
      side: "additions",
      end: 3,
      endSide: "additions",
    });
    expect(rUndo.resolvedRangesById.get("c-ctx")).toEqual({
      start: 4,
      side: "additions",
      end: 4,
      endSide: "additions",
    });
    expect(comments.find((c) => c.id === "c-ctx")?.rangeLabel).toBe("4");
  });

  it("re-attaches a detached comment after intervening edits when deleted lines are re-inserted", () => {
    const base = ["a", "b", "c"];
    const rev0 = buildFileDiffSnapshot(fullDiff(base, ["a", "target", "b", "c"]));
    const rev1 = buildFileDiffSnapshot(fullDiff(base, ["a", "b", "c"]));
    const rev2 = buildFileDiffSnapshot(fullDiff(base, ["top1", "top2", "a", "b", "c"]));
    const rev3 = buildFileDiffSnapshot(fullDiff(base, ["top1", "top2", "a", "target", "b", "c"]));

    const step1 = remapDiffCommentRange(rev0, rev1, {
      start: 2,
      side: "additions",
      end: 2,
      endSide: "additions",
    });
    expect(step1.status).toBe("deleted");
    const step2 = remapDetachedCommentAnchor(rev1, rev2, step1.detachedAnchor!);
    expect(step2.status).toBe("deleted");
    expect(step2.detachedAnchor?.gapLine).toBe(4);
    const step3 = remapDetachedCommentAnchor(rev2, rev3, step2.detachedAnchor!);
    expect(step3).toEqual({
      status: "remapped",
      range: { start: 4, side: "additions", end: 4, endSide: "additions" },
    });
  });
});
