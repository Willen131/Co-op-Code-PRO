import { parseDiffFromFile, type FileDiffMetadata } from "@pierre/diffs";
import { StrictMode, type Ref } from "react";
import { describe, expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { act, render } from "../../../test/render";

import { DraftId, useComposerDraftStore } from "~/composerDraftStore";
import { buildFileDiffIdentityKey } from "~/lib/diffRendering";
import { buildDiffReviewComment } from "~/reviewCommentContext";

import { AnnotatableCodeView, type AnnotatableCodeViewHandle } from "./AnnotatableCodeView";
import { switchDiffCommentRangeSide } from "./diffCommentRemap";

const TARGET = DraftId.make("diff-remap-browser");

function makeFullFile(
  oldLines: ReadonlyArray<string>,
  newLines: ReadonlyArray<string>,
  fileVersion: number,
  name = "sample.ts",
) {
  const fileDiff: FileDiffMetadata = parseDiffFromFile(
    { name, contents: `${oldLines.join("\n")}\n`, cacheKey: `${name}:old:v${fileVersion}` },
    { name, contents: `${newLines.join("\n")}\n`, cacheKey: `${name}:new:v${fileVersion}` },
  );
  fileDiff.cacheKey = `${name}:diff:v${fileVersion}`;
  return {
    fileDiff,
    filePath: name,
    fileKey: buildFileDiffIdentityKey(fileDiff),
    fileVersion,
    collapsed: false,
  };
}

function renderAnnotatable(
  files: ReadonlyArray<ReturnType<typeof makeFullFile>>,
  options: {
    diffStyle?: "unified" | "split";
    codeViewKey?: string;
    viewerRef?: Ref<AnnotatableCodeViewHandle>;
  } = {},
) {
  return (
    <StrictMode>
      <AnnotatableCodeView
        codeViewKey={options.codeViewKey ?? "remap-view"}
        {...(options.viewerRef ? { viewerRef: options.viewerRef } : {})}
        className="h-[640px] w-[860px]"
        files={files}
        pendingFiles={[]}
        sectionId="unstaged"
        sectionTitle="Uncommitted"
        composerDraftTarget={TARGET}
        options={{
          theme: "pierre-dark",
          diffStyle: options.diffStyle ?? "split",
        }}
        renderHeaderFilenameSuffix={() => null}
        renderHeaderPrefix={() => null}
        onFileCollapsedChange={() => {}}
      />
    </StrictMode>
  );
}

function resetDrafts(): Disposable {
  const reset = () => useComposerDraftStore.setState(useComposerDraftStore.getInitialState(), true);
  reset();
  return { [Symbol.dispose]: reset };
}

function annotationTextAt(container: HTMLElement, side: "additions" | "deletions", line: number) {
  const slot = container.querySelector(`[slot="annotation-${side}-${line}"]`);
  return slot?.textContent?.trim() ?? null;
}

function annotationTextareaAt(
  container: HTMLElement,
  side: "additions" | "deletions",
  line: number,
): HTMLTextAreaElement | null {
  return container.querySelector<HTMLTextAreaElement>(
    `[slot="annotation-${side}-${line}"] textarea`,
  );
}

async function flushViewer(getViewer: () => AnnotatableCodeViewHandle | null) {
  await act(async () => {
    getViewer()?.getInstance()?.render(true);
  });
}

function storedComment(id: string) {
  return useComposerDraftStore
    .getState()
    .getComposerDraft(TARGET)
    ?.reviewComments.find((comment) => comment.id === id);
}

describe("AnnotatableCodeView edit-aware comment remapping (real browser)", () => {
  it("remaps persisted comments across insertions, edits, deletions, side-switches, and multi-step undo", async () => {
    using _drafts = resetDrafts();
    const base = [
      "const header = 0;",
      "const legacy = 1;",
      "const after = 2;",
      "const footer = 3;",
    ];
    const rev0 = makeFullFile(
      base,
      [
        "const header = 0;",
        "const replaced = 1;",
        "const target = 42;",
        "const after = 2;",
        "const footer = 3;",
      ],
      1,
    );
    const rev1Inserted = makeFullFile(
      base,
      [
        "const topA = 'a';",
        "const topB = 'b';",
        "const header = 0;",
        "const replaced = 1;",
        "const target = 42;",
        "const after = 2;",
        "const footer = 3;",
      ],
      2,
    );
    const rev2Edited = makeFullFile(
      base,
      [
        "const topA = 'a';",
        "const topB = 'b';",
        "const header = 0;",
        "const replaced = 1;",
        "const target = 99;",
        "const after = 2;",
        "const footer = 3;",
      ],
      3,
    );
    const rev3Deleted = makeFullFile(
      base,
      ["const topB = 'b';", "const header = 0;", "const replaced = 1;", "const footer = 3;"],
      4,
    );

    const store = useComposerDraftStore.getState();
    store.addReviewComment(
      TARGET,
      buildDiffReviewComment({
        id: "c-target",
        sectionId: "unstaged",
        sectionTitle: "Uncommitted",
        filePath: "sample.ts",
        fileDiff: rev0.fileDiff,
        range: { start: 3, side: "additions", end: 3, endSide: "additions" },
        text: "Comment on target",
      })!,
    );
    store.addReviewComment(
      TARGET,
      buildDiffReviewComment({
        id: "c-after",
        sectionId: "unstaged",
        sectionTitle: "Uncommitted",
        filePath: "sample.ts",
        fileDiff: rev0.fileDiff,
        range: { start: 4, side: "additions", end: 4, endSide: "additions" },
        text: "Comment on after",
      })!,
    );
    store.addReviewComment(
      TARGET,
      buildDiffReviewComment({
        id: "c-legacy",
        sectionId: "unstaged",
        sectionTitle: "Uncommitted",
        filePath: "sample.ts",
        fileDiff: rev0.fileDiff,
        range: { start: 2, side: "deletions", end: 2, endSide: "deletions" },
        text: "Comment on legacy",
      })!,
    );

    let viewer: AnnotatableCodeViewHandle | null = null;
    await using screen = await render(
      renderAnnotatable([rev0], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
      { router: false },
    );

    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "additions", 3)).toContain("Comment on target");
      expect(annotationTextAt(screen.container, "additions", 4)).toContain("Comment on after");
      expect(annotationTextAt(screen.container, "deletions", 2)).toContain("Comment on legacy");
    });

    // Insert 2 lines at top -> right comments shift by +2, left comment stays on deletions L2.
    await screen.rerender(
      renderAnnotatable([rev1Inserted], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "additions", 5)).toContain("Comment on target");
      expect(annotationTextAt(screen.container, "additions", 6)).toContain("Comment on after");
      expect(annotationTextAt(screen.container, "deletions", 2)).toContain("Comment on legacy");
      expect(storedComment("c-target")?.rangeLabel).toBe("+5");
      expect(storedComment("c-after")?.rangeLabel).toBe("6");
      expect(storedComment("c-legacy")?.rangeLabel).toBe("-2");
    });

    // In-place edit on target line -> stays at additions L5 with updated diff text in store.
    await screen.rerender(
      renderAnnotatable([rev2Edited], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "additions", 5)).toContain("Comment on target");
      expect(storedComment("c-target")?.diff).toContain("+const target = 99;");
    });

    // Delete topA, added target, and context after -> target detaches, after switches to deletions L3.
    await screen.rerender(
      renderAnnotatable([rev3Deleted], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(screen.container.textContent).not.toContain("Comment on target");
      expect(annotationTextAt(screen.container, "deletions", 3)).toContain("Comment on after");
      expect(annotationTextAt(screen.container, "deletions", 2)).toContain("Comment on legacy");
      expect(storedComment("c-after")?.selection).toEqual({
        start: 3,
        side: "deletions",
        end: 3,
        endSide: "deletions",
      });
      expect(storedComment("c-after")?.rangeLabel).toBe("-3");
    });

    // Multi-step undo back to rev1Inserted, then rev0 -> all comments restore to exact lines and sides.
    await screen.rerender(
      renderAnnotatable([rev1Inserted], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "additions", 5)).toContain("Comment on target");
      expect(annotationTextAt(screen.container, "additions", 6)).toContain("Comment on after");
      expect(storedComment("c-after")?.selection).toEqual({
        start: 6,
        side: "additions",
        end: 6,
        endSide: "additions",
      });
    });

    await screen.rerender(
      renderAnnotatable([rev0], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "additions", 3)).toContain("Comment on target");
      expect(annotationTextAt(screen.container, "additions", 4)).toContain("Comment on after");
      expect(annotationTextAt(screen.container, "deletions", 2)).toContain("Comment on legacy");
      expect(storedComment("c-target")?.rangeLabel).toBe("+3");
    });
  });

  it("remaps an active draft through insertion, split/unified toggle, delete, undo, and submission", async () => {
    using _drafts = resetDrafts();
    const base = ["const a = 1;", "const oldLine = 2;", "const c = 3;"];
    const rev0 = makeFullFile(
      base,
      ["const a = 1;", "const newLine = 2;", "const target = 3;", "const c = 3;"],
      1,
    );
    const rev1 = makeFullFile(
      base,
      [
        "const p1 = 0;",
        "const p2 = 0;",
        "const a = 1;",
        "const newLine = 2;",
        "const target = 3;",
        "const c = 3;",
      ],
      2,
    );
    const rev2Deleted = makeFullFile(
      base,
      ["const p1 = 0;", "const p2 = 0;", "const a = 1;", "const newLine = 2;", "const c = 3;"],
      3,
    );

    // Seed a left-side comment so we verify both sides stay visible across split <-> unified toggles.
    useComposerDraftStore.getState().addReviewComment(
      TARGET,
      buildDiffReviewComment({
        id: "c-left-side",
        sectionId: "unstaged",
        sectionTitle: "Uncommitted",
        filePath: "sample.ts",
        fileDiff: rev0.fileDiff,
        range: { start: 2, side: "deletions", end: 2, endSide: "deletions" },
        text: "Left side note",
      })!,
    );

    let viewer: AnnotatableCodeViewHandle | null = null;
    await using screen = await render(
      renderAnnotatable([rev0], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
      { router: false },
    );

    const shadowRoot = () => screen.container.querySelector("diffs-container")?.shadowRoot ?? null;
    await vi.waitFor(() => {
      expect(shadowRoot()?.querySelector('[data-additions] [data-line="3"]')).not.toBeNull();
      expect(annotationTextAt(screen.container, "deletions", 2)).toContain("Left side note");
    });

    // Open a real draft on additions line 3 via Pierre's real hover + gutter utility button.
    const line3 = shadowRoot()!.querySelector<HTMLElement>('[data-additions] [data-line="3"]')!;
    await userEvent.hover(line3);
    const utilityButton = await vi.waitFor(() => {
      const btn = shadowRoot()?.querySelector<HTMLElement>("[data-utility-button]");
      expect(btn).not.toBeNull();
      return btn!;
    });
    await userEvent.click(utilityButton);

    const textarea = await vi.waitFor(() => {
      const el = annotationTextareaAt(screen.container, "additions", 3);
      expect(el).not.toBeNull();
      return el!;
    });
    await userEvent.fill(textarea, "Keep draft across edits");
    expect(textarea.value).toBe("Keep draft across edits");

    // Insert 2 lines above -> active draft shifts from additions L3 to L5 while keeping its text.
    await screen.rerender(
      renderAnnotatable([rev1], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      const shifted = annotationTextareaAt(screen.container, "additions", 5);
      expect(shifted?.value).toBe("Keep draft across edits");
      expect(shifted?.getAttribute("aria-label")).toContain("+5");
    });

    // Switch layout from split -> unified -> split; both left comment and right draft persist.
    await screen.rerender(
      renderAnnotatable([rev1], {
        diffStyle: "unified",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextareaAt(screen.container, "additions", 5)?.value).toBe(
        "Keep draft across edits",
      );
      expect(annotationTextAt(screen.container, "deletions", 2)).toContain("Left side note");
    });

    // Delete drafted line -> draft detaches cleanly; undo back to rev1 -> draft reappears with text!
    await screen.rerender(
      renderAnnotatable([rev2Deleted], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(screen.container.querySelector("textarea")).toBeNull();
    });

    await screen.rerender(
      renderAnnotatable([rev1], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextareaAt(screen.container, "additions", 5)?.value).toBe(
        "Keep draft across edits",
      );
    });

    // Submit the remapped draft -> saved in store at +5 and rendered as a comment annotation.
    const submitButton = Array.from(screen.container.querySelectorAll("button")).find(
      (btn) => btn.textContent?.trim() === "Comment",
    );
    expect(submitButton).toBeDefined();
    await userEvent.click(submitButton!);
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "additions", 5)).toContain(
        "Keep draft across edits",
      );
      const comments =
        useComposerDraftStore.getState().getComposerDraft(TARGET)?.reviewComments ?? [];
      expect(
        comments.some((c) => c.text === "Keep draft across edits" && c.rangeLabel === "+5"),
      ).toBe(true);
    });
  });

  it("handles cross-side ranges, partial multi-line delete with undo, and explicit left/right switching", async () => {
    using _drafts = resetDrafts();
    const base = ["l1", "old2", "l3", "l4"];
    const rev0 = makeFullFile(base, ["l1", "new2", "new3", "new4", "l3", "l4"], 1);
    const rev1PartialDelete = makeFullFile(base, ["l1", "new2", "new4", "l3", "l4"], 2);
    const rev2InsertTop = makeFullFile(base, ["top", "l1", "new2", "new4", "l3", "l4"], 3);

    const store = useComposerDraftStore.getState();
    store.addReviewComment(
      TARGET,
      buildDiffReviewComment({
        id: "c-range",
        sectionId: "unstaged",
        sectionTitle: "Uncommitted",
        filePath: "sample.ts",
        fileDiff: rev0.fileDiff,
        range: { start: 2, side: "additions", end: 4, endSide: "additions" },
        text: "Multi-line note",
      })!,
    );
    store.addReviewComment(
      TARGET,
      buildDiffReviewComment({
        id: "c-cross",
        sectionId: "unstaged",
        sectionTitle: "Uncommitted",
        filePath: "sample.ts",
        fileDiff: rev0.fileDiff,
        range: { start: 2, side: "deletions", end: 2, endSide: "additions" },
        text: "Cross-side note",
      })!,
    );

    let viewer: AnnotatableCodeViewHandle | null = null;
    await using screen = await render(
      renderAnnotatable([rev0], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
      { router: false },
    );
    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "additions", 4)).toContain("Multi-line note");
      expect(annotationTextAt(screen.container, "additions", 2)).toContain("Cross-side note");
    });

    // Partial delete of new3 shrinks multi-line range L2..L4 -> L2..L3; inserting top shifts both by +1.
    await screen.rerender(
      renderAnnotatable([rev1PartialDelete], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "additions", 3)).toContain("Multi-line note");
      expect(storedComment("c-range")?.selection).toEqual({
        start: 2,
        side: "additions",
        end: 3,
        endSide: "additions",
      });
    });

    await screen.rerender(
      renderAnnotatable([rev2InsertTop], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "additions", 4)).toContain("Multi-line note");
      expect(annotationTextAt(screen.container, "additions", 3)).toContain("Cross-side note");
      expect(storedComment("c-cross")?.selection).toEqual({
        start: 2,
        side: "deletions",
        end: 3,
        endSide: "additions",
      });
    });

    // Undo back to rev0 -> multi-line comment restores full L2..L4 and cross-side restores deletions:2..additions:2.
    await screen.rerender(
      renderAnnotatable([rev0], {
        diffStyle: "split",
        viewerRef: (handle) => {
          viewer = handle;
        },
      }),
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "additions", 4)).toContain("Multi-line note");
      expect(storedComment("c-range")?.selection).toEqual({
        start: 2,
        side: "additions",
        end: 4,
        endSide: "additions",
      });
      expect(storedComment("c-cross")?.selection).toEqual({
        start: 2,
        side: "deletions",
        end: 2,
        endSide: "additions",
      });
    });

    // Verify explicit left <-> right switching on context line l3 (additions L5 <-> deletions L3).
    const switchedToLeft = switchDiffCommentRangeSide(rev0.fileDiff, {
      start: 5,
      side: "additions",
      end: 5,
      endSide: "additions",
    });
    expect(switchedToLeft).toEqual({ start: 3, side: "deletions", end: 3, endSide: "deletions" });
    store.addReviewComment(
      TARGET,
      buildDiffReviewComment({
        id: "c-switched",
        sectionId: "unstaged",
        sectionTitle: "Uncommitted",
        filePath: "sample.ts",
        fileDiff: rev0.fileDiff,
        range: switchedToLeft!,
        text: "Switched to left",
      })!,
    );
    await flushViewer(() => viewer);
    await vi.waitFor(() => {
      expect(annotationTextAt(screen.container, "deletions", 3)).toContain("Switched to left");
    });
  });
});
