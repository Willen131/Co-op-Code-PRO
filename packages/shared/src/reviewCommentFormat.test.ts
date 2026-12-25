import { describe, expect, it } from "vite-plus/test";

import {
  buildReviewCommentTarget,
  formatReviewCommentContext,
  formatReviewSelectedRangeLabel,
  isUserAuthoredReviewComment,
  relocateReviewComment,
  type ReviewCommentLine,
} from "./reviewCommentFormat.ts";

const lines: ReadonlyArray<ReviewCommentLine> = [
  {
    change: "context",
    oldLineNumber: 1,
    newLineNumber: 1,
    oldPosition: 1,
    newPosition: 1,
    content: "const a = 1;",
  },
  {
    change: "add",
    oldLineNumber: null,
    newLineNumber: 2,
    oldPosition: 2,
    newPosition: 2,
    content: "const b = ```fence```;",
  },
  {
    change: "add",
    oldLineNumber: null,
    newLineNumber: 3,
    oldPosition: 2,
    newPosition: 3,
    content: "return a + b;",
  },
];

describe("reviewCommentFormat", () => {
  it("formats range labels and escapes review_comment context with safe backtick fences", () => {
    const target = buildReviewCommentTarget(
      { sectionId: "diff:1", sectionTitle: 'Fix "bug" <now>', filePath: "src/a.ts", lines },
      2,
      1,
    );
    expect(target.startIndex).toBe(1);
    expect(target.endIndex).toBe(2);
    expect(formatReviewSelectedRangeLabel(target)).toBe("+2 to +3");

    const block = formatReviewCommentContext(target, "  Please simplify this  ");
    expect(block).toContain('sectionTitle="Fix &quot;bug&quot; &lt;now&gt;"');
    expect(block).toContain('rangeLabel="+2 to +3"');
    expect(block).toContain("````diff\n");
    expect(block).toContain("Please simplify this");
  });

  it("relocates a review comment when lines shift in a refreshed diff", () => {
    const shifted: ReadonlyArray<ReviewCommentLine> = [
      {
        change: "context",
        oldLineNumber: 1,
        newLineNumber: 1,
        oldPosition: 1,
        newPosition: 1,
        content: "header();",
      },
      {
        change: "context",
        oldLineNumber: 2,
        newLineNumber: 2,
        oldPosition: 2,
        newPosition: 2,
        content: "const a = 1;",
      },
      {
        change: "add",
        oldLineNumber: null,
        newLineNumber: 3,
        oldPosition: 3,
        newPosition: 3,
        content: "const b = ```fence```;",
      },
      {
        change: "add",
        oldLineNumber: null,
        newLineNumber: 4,
        oldPosition: 3,
        newPosition: 4,
        content: "return a + b;",
      },
    ];
    const relocated = relocateReviewComment(
      {
        startIndex: 1,
        endIndex: 2,
        rangeLabel: "+2 to +3",
        label: "src/a.ts +2 to +3",
        diff: "@@ -1,0 +2,2 @@\n+const b = ```fence```;\n+return a + b;",
      },
      shifted,
    );
    expect(relocated).toEqual({
      startIndex: 2,
      endIndex: 3,
      rangeLabel: "+3 to +4",
      label: "src/a.ts +3 to +4",
      diff: "@@ -2,0 +3,2 @@\n+const b = ```fence```;\n+return a + b;",
    });
  });

  it("distinguishes user-authored comments from PR-generated entries", () => {
    expect(isUserAuthoredReviewComment({ sectionId: "working-tree", diff: "" })).toBe(true);
    expect(
      isUserAuthoredReviewComment({
        id: "review-comment_pull-request-finding:1",
        sectionId: "pull-request:42",
        diff: "+line",
      }),
    ).toBe(false);
    expect(
      isUserAuthoredReviewComment({
        id: "review-comment_pull-request-selection:1",
        sectionId: "pull-request:42",
        diff: "",
      }),
    ).toBe(true);
    expect(
      isUserAuthoredReviewComment({
        sectionId: "working-tree",
        diff: "+line",
        pullRequest: { number: 42 },
      }),
    ).toBe(false);
  });
});
