import { describe, expect, it } from "vite-plus/test";

import { setMarkdownTaskChecked, taskListMarkerOffset } from "./markdownTaskEdits.ts";

describe("markdownTaskEdits", () => {
  it("finds task markers for bullet, ordered, and blockquote-wrapped items", () => {
    const bullet = "- [ ] ship feature";
    const bulletOffset = taskListMarkerOffset(bullet, 0);
    expect(bulletOffset).toBe(2);
    expect(setMarkdownTaskChecked(bullet, bulletOffset!, true)).toBe("- [x] ship feature");

    const ordered = "  12. [X] done";
    const orderedOffset = taskListMarkerOffset(ordered, 0);
    expect(orderedOffset).toBe(6);
    expect(setMarkdownTaskChecked(ordered, orderedOffset!, false)).toBe("  12. [ ] done");

    const wrapped = "> -\n>   [ ] next line task";
    const wrappedOffset = taskListMarkerOffset(wrapped, 2);
    expect(wrappedOffset).toBe(8);
    expect(setMarkdownTaskChecked(wrapped, wrappedOffset!, true)).toBe(
      "> -\n>   [x] next line task",
    );
  });

  it("returns null or leaves markdown unchanged for non-task offsets", () => {
    expect(taskListMarkerOffset("- plain item", 0)).toBeNull();
    expect(setMarkdownTaskChecked("- [y] invalid", 2, true)).toBe("- [y] invalid");
    expect(setMarkdownTaskChecked("- [ ] ok", -1, true)).toBe("- [ ] ok");
  });
});
