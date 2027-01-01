import { minuteTick, secondTick } from "@coop-code/client-runtime/clock";
import { scopeThreadRef } from "@coop-code/client-runtime/environment";
import { EnvironmentId, MessageId, ThreadId } from "@coop-code/contracts";
import { disposeHighlighter, getSharedHighlighter } from "@pierre/diffs";
import { toHtml } from "hast-util-to-html";
import type { Root, RootContent } from "mdast";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified, type Plugin } from "unified";
import { VFile } from "vfile";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vite-plus/test";

import {
  computeStableMessagesTimelineRows,
  type MessagesTimelineRow,
} from "./components/chat/MessagesTimeline.logic";
import {
  bucketTimelineMinimapItems,
  deriveTimelineMinimapItems,
  resolveTimelineMinimapPreview,
  TIMELINE_MINIMAP_MAX_SLOTS,
} from "./components/chat/timelineMinimapItems";
import { createSidebarListMotion } from "./components/Sidebar.motion";
import {
  buildSidebarViewModel,
  cleanThreadDisplayTitle,
  resolveVisibleFolderThreads,
} from "./components/sidebar/threadSidebarFusion.logic";
import type {
  SidebarFusionInputFolder,
  SidebarFusionInputThread,
  ThreadLiveAttention,
} from "./components/sidebar/threadSidebarFusion.types";
import {
  createIncrementalHighlightedDocument,
  HIGHLIGHTED_CODE_CHUNK_SIZE,
} from "./lib/incrementalHighlighting";
import { createIncrementalMarkdownPlugin } from "./markdown-incremental";

const ENV_ID = EnvironmentId.make("env-scale");
const BASE_TIMESTAMP = 1_700_000_000_000;

interface RecordedAnimation {
  readonly keyframes: Keyframe[];
  playState: AnimationPlayState;
  cancelled: boolean;
  readonly effect: { readonly getComputedTiming: () => { readonly progress: number } };
  cancel: () => void;
  addEventListener: (_type: string, _listener: () => void) => void;
}

class FakeMotionElement {
  parentElement: FakeMotionElement | null = null;
  offsetParent: FakeMotionElement | null = null;
  offsetLeft = 0;
  offsetWidth = 260;
  offsetHeight = 32;
  clientHeight = 0;
  scrollHeight = 0;
  scrollTop = 0;
  inert = false;
  readonly style: Record<string, string> = {};
  readonly attributes: Array<{ readonly name: string }> = [];
  readonly children: FakeMotionElement[] = [];
  readonly animations: RecordedAnimation[] = [];
  readonly ownerDocument = {
    defaultView: {
      matchMedia: () => ({ matches: false }),
    },
  };
  private topValue = 0;
  private readonly onReadTop?: (() => void) | undefined;
  private rectTop = 0;
  private rectBottom = 0;
  private scroller: FakeMotionElement | null = null;

  constructor(
    readonly key: string,
    options?: {
      readonly top?: number;
      readonly height?: number;
      readonly onReadTop?: () => void;
    },
  ) {
    this.topValue = options?.top ?? 0;
    this.offsetHeight = options?.height ?? 32;
    this.onReadTop = options?.onReadTop;
  }

  get offsetTop(): number {
    this.onReadTop?.();
    return this.topValue;
  }

  set offsetTop(value: number) {
    this.topValue = value;
  }

  setScroller(scroller: FakeMotionElement): void {
    this.scroller = scroller;
  }

  setRect(top: number, bottom: number): void {
    this.rectTop = top;
    this.rectBottom = bottom;
  }

  closest(selector: string): FakeMotionElement | null {
    return selector === "[data-slot=scroll-area-viewport]" ? this.scroller : null;
  }

  getClientRects(): ReadonlyArray<DOMRectReadOnly> {
    return [this.getBoundingClientRect()];
  }

  getBoundingClientRect(): DOMRectReadOnly {
    return {
      top: this.rectTop,
      bottom: this.rectBottom,
      left: 0,
      right: this.offsetWidth,
      width: this.offsetWidth,
      height: this.rectBottom - this.rectTop,
      x: 0,
      y: this.rectTop,
      toJSON: () => ({}),
    };
  }

  animate(keyframes: Keyframe[]): Animation {
    const animation: RecordedAnimation = {
      keyframes,
      playState: "running",
      cancelled: false,
      effect: { getComputedTiming: () => ({ progress: 0 }) },
      cancel: () => {
        animation.cancelled = true;
        animation.playState = "idle";
      },
      addEventListener: () => {},
    };
    this.animations.push(animation);
    return animation as unknown as Animation;
  }

  append(...nodes: FakeMotionElement[]): void {
    for (const node of nodes) {
      node.parentElement = this;
      node.offsetParent = this;
      this.children.push(node);
    }
  }

  remove(): void {
    if (!this.parentElement) return;
    const index = this.parentElement.children.indexOf(this);
    if (index >= 0) this.parentElement.children.splice(index, 1);
    this.parentElement = null;
    this.offsetParent = null;
  }

  cloneNode(): FakeMotionElement {
    return new FakeMotionElement(`${this.key}:clone`, {
      top: this.topValue,
      height: this.offsetHeight,
    });
  }

  querySelectorAll(): ReadonlyArray<FakeMotionElement> {
    return [];
  }

  setAttribute(): void {}
  removeAttribute(): void {}
}

describe("2,500-thread sidebar fusion and motion scale stability", () => {
  it("derives deterministic sidebar view models across 2,500 threads and 30 projects with title cache hits", () => {
    const folders: SidebarFusionInputFolder[] = Array.from({ length: 30 }, (_, index) => ({
      id: `proj-${index}`,
      name: `Project ${index}`,
      path: `/workspaces/project-${index}`,
      isPinned: index < 3,
      keepEmpty: index === 29,
    }));

    const states: readonly ThreadLiveAttention[] = ["idle", "running", "error", "approval"];
    const threads: SidebarFusionInputThread[] = Array.from({ length: 2_500 }, (_, index) => {
      const folderIndex = index % 29;
      const isArchived = index % 5 === 0;
      const liveState = isArchived ? "idle" : index < 24 ? states[(index % 3) + 1]! : "idle";
      const id = `thread-${index}`;
      return {
        id,
        threadRef: scopeThreadRef(ENV_ID, ThreadId.make(id)),
        rawTitle:
          index % 2 === 0
            ? `# 你的角色 你是一位资深工程师，请帮我修复任务 ${index}`
            : `System: **Optimize pipeline batch ${index}**`,
        folderId: `proj-${folderIndex}`,
        folderName: `Project ${folderIndex}`,
        gitBranch: index % 4 === 0 ? "main" : `feat/scale-${index % 17}`,
        liveState,
        isArchived,
        isPinned: index < 10,
        updatedAt: BASE_TIMESTAMP - index * 1_000,
      };
    });

    const firstModel = buildSidebarViewModel({
      mode: "project_tree",
      threads,
      folders,
    });
    const secondModel = buildSidebarViewModel({
      mode: "project_tree",
      threads,
      folders,
    });

    expect(firstModel.totalVisibleCount).toBe(2_500);
    expect(firstModel.folders).toHaveLength(30);
    expect(firstModel.spotlightThreads).toHaveLength(19);
    expect(firstModel.spotlightThreads[0]?.liveState).toBe("approval");
    expect(secondModel.totalVisibleCount).toBe(firstModel.totalVisibleCount);
    expect(secondModel.spotlightThreads).toEqual(firstModel.spotlightThreads);
    expect(secondModel.folders).toEqual(firstModel.folders);

    const streamModel = buildSidebarViewModel({
      mode: "status_stream",
      threads,
      folders,
    });
    expect(
      streamModel.spotlightThreads.length +
        streamModel.streamActiveThreads.length +
        streamModel.streamArchivedThreads.length,
    ).toBe(2_500);

    for (let i = 0; i < 200; i += 1) {
      const thread = threads[i]!;
      expect(cleanThreadDisplayTitle(thread.rawTitle)).toBe(
        i % 2 === 0 ? `修复任务 ${i}` : `Optimize pipeline batch ${i}`,
      );
    }

    const visibleSlice = resolveVisibleFolderThreads({
      folder: firstModel.folders[0]!,
      activeThreadId: null,
      showAllActive: false,
      activeLimit: 10,
      archivedPages: 1,
      archivedPageSize: 10,
    });
    expect(visibleSlice.visibleActiveThreads).toHaveLength(10);
    expect(visibleSlice.remainingActiveCount).toBeGreaterThan(0);
  });

  it("culls 2,500 sidebar rows to the viewport and propagates O(1) ridingDelta", () => {
    vi.stubGlobal("HTMLElement", FakeMotionElement);
    try {
      const rowHeight = 32;
      const totalRows = 2_500;
      let offsetTopReads = 0;
      const scroller = new FakeMotionElement("scroller");
      scroller.clientHeight = 600;
      scroller.scrollHeight = totalRows * rowHeight;
      scroller.scrollTop = 40_000;
      scroller.setRect(0, 600);

      const list = new FakeMotionElement("list");
      list.setScroller(scroller);
      list.setRect(-scroller.scrollTop, totalRows * rowHeight - scroller.scrollTop);

      const rows: FakeMotionElement[] = [];
      for (let i = 0; i < totalRows; i += 1) {
        const row = new FakeMotionElement(`row-${i}`, {
          top: i * rowHeight,
          height: rowHeight,
          onReadTop: () => {
            offsetTopReads += 1;
          },
        });
        rows.push(row);
      }
      list.append(...rows);

      const motion = createSidebarListMotion(list as unknown as HTMLUListElement);
      motion.update(false);
      expect(offsetTopReads).toBeGreaterThan(20);
      expect(offsetTopReads).toBeLessThan(120);

      offsetTopReads = 0;
      const existingMoved = rows[1_245]!;
      const insertedTop = new FakeMotionElement("inserted-top", {
        height: rowHeight,
        onReadTop: () => {
          offsetTopReads += 1;
        },
      });
      const insertedRiding = new FakeMotionElement("inserted-riding", {
        height: rowHeight,
        onReadTop: () => {
          offsetTopReads += 1;
        },
      });
      insertedTop.parentElement = list;
      insertedTop.offsetParent = list;
      insertedRiding.parentElement = list;
      insertedRiding.offsetParent = list;
      list.children.splice(1_245, 0, insertedTop);
      list.children.splice(1_247, 0, insertedRiding);
      for (let i = 1_245; i < list.children.length; i += 1) {
        list.children[i]!.offsetTop = i * rowHeight;
      }

      motion.update(true);
      expect(offsetTopReads).toBeLessThan(120);

      const animatedRows = list.children.filter((row) => row.animations.length > 0);
      expect(animatedRows.length).toBeGreaterThan(10);
      expect(animatedRows.length).toBeLessThan(60);
      expect(rows[100]!.animations).toHaveLength(0);
      expect(rows[2_400]!.animations).toHaveLength(0);
      expect(existingMoved.animations[0]?.keyframes[0]).toEqual({
        transform: "translateY(-32px)",
      });
      expect(insertedRiding.animations[0]?.keyframes[0]).toEqual({
        opacity: 0,
        transform: "translateY(-32px)",
      });

      motion.dispose();
      expect(existingMoved.animations[0]?.cancelled).toBe(true);
      expect(insertedRiding.animations[0]?.cancelled).toBe(true);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

function buildScaleTimelineRows(totalRows: number, userTurnCount: number): MessagesTimelineRow[] {
  const rowsPerTurn = Math.floor(totalRows / userTurnCount);
  const at = "2026-10-01T00:00:00Z";
  const rows = new Array<MessagesTimelineRow>(totalRows);
  for (let index = 0; index < totalRows; index += 1) {
    const turn = Math.floor(index / rowsPerTurn);
    const offset = index % rowsPerTurn;
    if (offset === 0 && turn < userTurnCount) {
      rows[index] = {
        kind: "message",
        id: `user-turn-${turn}`,
        createdAt: at,
        showAssistantMeta: false,
        showAssistantCopyButton: false,
        assistantCopyStreaming: false,
        message: {
          id: MessageId.make(`user-msg-${turn}`),
          role: "user",
          text: `User turn ${turn}: verify **incremental** stability on \`row-${index}\``,
          runId: null,
          streaming: false,
          createdAt: at,
          updatedAt: at,
        },
      };
    } else if (offset === rowsPerTurn - 1) {
      rows[index] = {
        kind: "message",
        id: `assistant-turn-${turn}`,
        createdAt: at,
        showAssistantMeta: true,
        showAssistantCopyButton: true,
        assistantCopyStreaming: false,
        message: {
          id: MessageId.make(`assistant-msg-${turn}`),
          role: "assistant",
          text: `Assistant reply for turn ${turn}.`,
          runId: null,
          streaming: false,
          createdAt: at,
          updatedAt: at,
        },
      };
    } else {
      rows[index] = {
        kind: "sent-message",
        id: `step-row-${index}`,
        createdAt: at,
        text: `Intermediate timeline row ${index}`,
      };
    }
  }
  return rows;
}

describe("12,000-row timeline stability and minimap bucketing cap", () => {
  it("preserves all 11,999 prefix row references on tail append and caps 500 turns to 80 minimap slots", () => {
    const allRows = buildScaleTimelineRows(12_000, 500);
    const initialRows = allRows.slice(0, 11_999);
    const tailRow = allRows[11_999]!;

    const baseState = computeStableMessagesTimelineRows(initialRows, {
      byId: new Map(),
      result: [],
    });
    expect(baseState.result).toHaveLength(11_999);

    const appendedState = computeStableMessagesTimelineRows(
      [...baseState.result, tailRow],
      baseState,
    );
    expect(appendedState.result).toHaveLength(12_000);
    expect(appendedState.byId).toBe(baseState.byId);
    for (let i = 0; i < 11_999; i += 1) {
      expect(appendedState.result[i]).toBe(baseState.result[i]);
    }
    expect(appendedState.result[11_999]).toBe(tailRow);

    let streamedState = appendedState;
    for (let step = 1; step <= 25; step += 1) {
      const updatedTail: MessagesTimelineRow = {
        kind: "sent-message",
        id: "tail-stream-row",
        createdAt: "2026-10-01T00:00:01Z",
        text: `Streaming delta chunk ${step}`,
      };
      streamedState = computeStableMessagesTimelineRows(
        [...appendedState.result, updatedTail],
        streamedState,
        12_000,
      );
    }
    expect(streamedState.result).toHaveLength(12_001);
    expect(streamedState.byId).toBe(baseState.byId);
    for (let i = 0; i < 12_000; i += 1) {
      expect(streamedState.result[i]).toBe(appendedState.result[i]);
    }

    const minimapItems = deriveTimelineMinimapItems(appendedState.result);
    expect(minimapItems).toHaveLength(500);

    const slots = bucketTimelineMinimapItems(minimapItems);
    expect(slots.length).toBeLessThanOrEqual(TIMELINE_MINIMAP_MAX_SLOTS);
    expect(slots).toHaveLength(80);
    expect(slots[0]?.startItemIndex).toBe(0);
    expect(slots.at(-1)?.endItemIndex).toBe(499);
    expect(slots.at(-1)?.nextTurnRowIndex).toBeUndefined();
    for (let i = 1; i < slots.length; i += 1) {
      expect(slots[i]!.startItemIndex).toBe(slots[i - 1]!.endItemIndex + 1);
      expect(slots[i]!.startRowIndex).toBeGreaterThan(slots[i - 1]!.startRowIndex);
    }

    const longPreview = resolveTimelineMinimapPreview({
      id: "turn-long",
      rowIndex: 0,
      userText: "word ".repeat(1_000),
      assistantText: "**bold** ".repeat(1_000),
    });
    expect(longPreview?.userText?.length).toBeLessThanOrEqual(1_500);
    expect(longPreview?.assistantText?.length).toBeLessThanOrEqual(1_500);
  });
});

describe("long Markdown and 1,200-line code block incremental streaming", () => {
  beforeAll(() => disposeHighlighter());
  afterAll(() => disposeHighlighter());

  it("reuses frozen prefix AST nodes without deep cloning across 50 streaming Markdown steps", () => {
    const codeLines = Array.from(
      { length: 1_200 },
      (_, i) => `export function step${i}(input: number): number { return input + ${i}; }`,
    ).join("\n");
    const frozenPrefix =
      `# Scale Stress Document\n\nIntro summary paragraph.\n\n` +
      `| Metric | Value |\n| --- | --- |\n| Lines | 1200 |\n\n` +
      `\`\`\`ts\n${codeLines}\n\`\`\`\n\n`;

    const parsedSources: string[] = [];
    const capturedPrefixNodes: Array<ReadonlyArray<RootContent>> = [];
    const observeParsing: Plugin<[], Root> = function () {
      const original = this.parser;
      if (original) {
        this.parser = (text, file) => {
          parsedSources.push(text);
          return original(text, file);
        };
      }
    };
    const inspectPrefix: Plugin<[], Root> = () => (root) => {
      capturedPrefixNodes.push(root.children.slice(0, 4));
    };

    const processor = unified()
      .use(remarkParse)
      .use(remarkGfm)
      .use(observeParsing)
      .use(inspectPrefix)
      .use(createIncrementalMarkdownPlugin())
      .freeze();

    let tail = "";
    for (let step = 0; step < 50; step += 1) {
      tail += ` token-${step}`;
      const file = new VFile(`${frozenPrefix}Streaming tail:${tail}`);
      processor.runSync(processor.parse(file), file);
    }

    expect(parsedSources).toHaveLength(50);
    expect(parsedSources[0]!.length).toBeGreaterThan(frozenPrefix.length);
    for (let step = 1; step < 50; step += 1) {
      expect(parsedSources[step]!.length).toBeLessThan(1_000);
    }
    expect(capturedPrefixNodes).toHaveLength(50);
    const baseline = capturedPrefixNodes[1]!;
    expect(baseline).toHaveLength(4);
    for (let step = 2; step < 50; step += 1) {
      for (let nodeIndex = 0; nodeIndex < baseline.length; nodeIndex += 1) {
        expect(capturedPrefixNodes[step]![nodeIndex]).toBe(baseline[nodeIndex]);
      }
    }
  });

  it("keeps 50-line highlighted chunks stable across 50 incremental steps up to 1,200 lines", async () => {
    const highlighter = await getSharedHighlighter({
      langs: ["typescript"],
      themes: ["pierre-dark"],
      preferredHighlighter: "shiki-wasm",
    });
    const highlight = createIncrementalHighlightedDocument(
      highlighter,
      "typescript",
      "pierre-dark",
    );
    const allLines = Array.from(
      { length: 1_200 },
      (_, i) => `const value${i}: number = (${i} * 2) + 1;`,
    );

    let accumulated = "";
    let previousDoc: ReturnType<typeof highlight> | undefined;
    let previousNewlines = 0;

    for (let step = 0; step < 50; step += 1) {
      const start = step * 24;
      const batch = allLines.slice(start, start + 24).join("\n");
      accumulated = accumulated.length === 0 ? batch : `${accumulated}\n${batch}`;
      const doc = highlight(accumulated);

      if (previousDoc !== undefined) {
        const stableChunks = Math.floor(previousNewlines / HIGHLIGHTED_CODE_CHUNK_SIZE);
        for (let chunkIndex = 0; chunkIndex < stableChunks; chunkIndex += 1) {
          expect(doc.lineChunks[chunkIndex]).toBe(previousDoc.lineChunks[chunkIndex]);
        }
      }

      previousDoc = doc;
      previousNewlines = (step + 1) * 24 - 1;
    }

    expect(previousDoc).toBeDefined();
    expect(previousDoc!.lineChunks).toHaveLength(24);
    for (const chunk of previousDoc!.lineChunks) {
      expect(chunk).toHaveLength(HIGHLIGHTED_CODE_CHUNK_SIZE);
    }
    expect(toHtml(previousDoc!)).toBe(
      highlighter.codeToHtml(accumulated, { lang: "typescript", theme: "pierre-dark" }),
    );
    highlight.dispose();
  });
});

describe("clock hidden-state zero-wakeup regression", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it("fires zero subscriber notifications while hidden and syncs immediately when visible", () => {
    vi.useFakeTimers({ now: 1_700_000_000_250 });
    const target = new EventTarget();
    let visibilityState: DocumentVisibilityState = "visible";
    vi.stubGlobal("document", {
      get visibilityState() {
        return visibilityState;
      },
      addEventListener: target.addEventListener.bind(target),
      removeEventListener: target.removeEventListener.bind(target),
    });

    const secondListener = vi.fn();
    const minuteListener = vi.fn();
    const unsubscribeSecond = secondTick.subscribe(secondListener);
    const unsubscribeMinute = minuteTick.subscribe(minuteListener);
    expect(vi.getTimerCount()).toBe(2);

    visibilityState = "hidden";
    target.dispatchEvent(new Event("visibilitychange"));
    expect(vi.getTimerCount()).toBe(0);

    vi.advanceTimersByTime(1_000);
    vi.advanceTimersByTime(59_000);
    vi.advanceTimersByTime(540_000);
    expect(secondListener).not.toHaveBeenCalled();
    expect(minuteListener).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);

    visibilityState = "visible";
    target.dispatchEvent(new Event("visibilitychange"));
    expect(secondListener).toHaveBeenCalledTimes(1);
    expect(minuteListener).toHaveBeenCalledTimes(1);
    expect(secondTick.getSnapshot()).toBe(1_700_000_600_000);
    expect(minuteTick.getSnapshot()).toBe("2023-11-14T22:23");
    expect(vi.getTimerCount()).toBe(2);

    vi.advanceTimersByTime(750);
    expect(secondListener).toHaveBeenCalledTimes(2);
    expect(secondTick.getSnapshot()).toBe(1_700_000_601_000);

    unsubscribeSecond();
    unsubscribeMinute();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("arms zero timers when subscribed while already hidden", () => {
    vi.useFakeTimers({ now: 1_700_000_000_000 });
    const target = new EventTarget();
    let visibilityState: DocumentVisibilityState = "hidden";
    vi.stubGlobal("document", {
      get visibilityState() {
        return visibilityState;
      },
      addEventListener: target.addEventListener.bind(target),
      removeEventListener: target.removeEventListener.bind(target),
    });

    const listener = vi.fn();
    const unsubscribe = secondTick.subscribe(listener);
    expect(vi.getTimerCount()).toBe(0);

    vi.advanceTimersByTime(300_000);
    expect(listener).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);

    visibilityState = "visible";
    target.dispatchEvent(new Event("visibilitychange"));
    expect(listener).toHaveBeenCalledTimes(1);
    expect(secondTick.getSnapshot()).toBe(1_700_000_300_000);
    expect(vi.getTimerCount()).toBe(1);

    unsubscribe();
    expect(vi.getTimerCount()).toBe(0);
  });
});
