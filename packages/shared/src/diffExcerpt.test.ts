import { describe, expect, it } from "vite-plus/test";

import {
  diffChangeMarker,
  findDiffExcerpt,
  formatDiffExcerpt,
  type DiffExcerptLine,
} from "./diffExcerpt.ts";

const sampleLines: ReadonlyArray<DiffExcerptLine> = [
  {
    change: "context",
    oldLineNumber: 10,
    newLineNumber: 10,
    oldPosition: 10,
    newPosition: 10,
    content: "const a = 1;",
  },
  {
    change: "delete",
    oldLineNumber: 11,
    newLineNumber: null,
    oldPosition: 11,
    newPosition: 11,
    content: "const b = 2;",
  },
  {
    change: "add",
    oldLineNumber: null,
    newLineNumber: 11,
    oldPosition: 12,
    newPosition: 11,
    content: "const b = 3;",
  },
  {
    change: "context",
    oldLineNumber: 12,
    newLineNumber: 12,
    oldPosition: 12,
    newPosition: 12,
    content: "return a + b;",
  },
];

describe("diffExcerpt", () => {
  it("maps change markers and formats contiguous and split hunks", () => {
    expect(diffChangeMarker("add")).toBe("+");
    expect(diffChangeMarker("delete")).toBe("-");
    expect(diffChangeMarker("context")).toBe(" ");

    expect(formatDiffExcerpt(sampleLines)).toBe(
      [
        "@@ -10,3 +10,3 @@",
        " const a = 1;",
        "-const b = 2;",
        "+const b = 3;",
        " return a + b;",
      ].join("\n"),
    );

    const additionOnly: DiffExcerptLine = {
      change: "add",
      oldLineNumber: null,
      newLineNumber: 11,
      oldPosition: 11,
      newPosition: 11,
      content: "added()",
    };
    expect(formatDiffExcerpt([additionOnly])).toBe("@@ -10,0 +11,1 @@\n+added()");

    const nonContiguous: ReadonlyArray<DiffExcerptLine> = [
      sampleLines[0]!,
      {
        change: "context",
        oldLineNumber: 30,
        newLineNumber: 30,
        oldPosition: 30,
        newPosition: 30,
        content: "const tail = true;",
      },
    ];
    expect(formatDiffExcerpt(nonContiguous)).toBe(
      ["@@ -10,1 +10,1 @@", " const a = 1;", "@@ -30,1 +30,1 @@", " const tail = true;"].join("\n"),
    );
  });

  it("locates an excerpt preferring nearIndex and then the closest copy", () => {
    const repeated: ReadonlyArray<Pick<DiffExcerptLine, "change" | "content">> = [
      { change: "add", content: "dup()" },
      { change: "context", content: "mid()" },
      { change: "add", content: "dup()" },
      { change: "add", content: "dup()" },
    ];
    const excerpt = "@@ -0,0 +1,1 @@\n+dup()";

    expect(findDiffExcerpt(repeated, excerpt, 2)).toEqual({ startIndex: 2, endIndex: 2 });
    expect(findDiffExcerpt(repeated, excerpt, 1)).toEqual({ startIndex: 0, endIndex: 0 });
    expect(findDiffExcerpt(repeated, excerpt, 4)).toEqual({ startIndex: 3, endIndex: 3 });
    expect(findDiffExcerpt(repeated, "@@ -0,0 +1,1 @@\n-missing()", 0)).toBeNull();
  });
});
