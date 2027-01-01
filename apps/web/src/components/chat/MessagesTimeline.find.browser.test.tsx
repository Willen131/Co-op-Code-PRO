import {
  type TimelineProps,
  baseProps,
  message,
  renderElement,
  setup,
} from "./MessagesTimeline.harness";

import { describe, expect, it, vi } from "vite-plus/test";

import "~/index.css";

import { render } from "../../../test/render";

import { MessagesTimeline } from "./MessagesTimeline";

import { makeStreamingTimelineFixture } from "../../test-fixtures";
import { deriveTimelineEntriesFromVisibleTurnItems } from "../../session-logic";
import type { Root } from "mdast";

import { remarkThoughtPreview, THOUGHT_PREVIEW_MAX_LENGTH } from "./TimelineWorkEntryRow.logic";

import { parseMarkdownWithMath } from "@coop-code/shared/markdownMath";

import type { TimelineNavigation } from "./timelineViewport";
import { rememberTimelinePosition } from "./timelineScrollAnchoring";

describe("MessagesTimeline thread find", () => {
  it("jumps twice across 10,005 messages without rescanning earlier entries", async () => {
    setup();
    const timelineEntries = Array.from({ length: 10_005 }, (_, i) =>
      message(`History ${String(i).padStart(5, "0")}`, {}, String(i)),
    );
    let reads = 0;
    Object.defineProperty(timelineEntries[100]!, "id", {
      get() {
        reads++;
        return "entry-100";
      },
    });
    const props = { ...baseProps(), timelineEntries, liveFollowEnabled: false };
    await using screen = await renderElement(<MessagesTimeline {...props} />);
    const viewport = props.listRef.current!.getScrollableNode()!;
    const jump = async (i: number) => {
      const target = {
        turnItemId: `entry-${i}`,
        providerTurnId: null,
        runId: null,
        turnOrdinal: null,
        unloaded: false,
      };
      await screen.rerender(
        <MessagesTimeline {...props} telemetryJumpRequest={{ key: String(i), target }} />,
      );
      await vi.waitFor(
        () => {
          const row = screen.container.querySelector(`[data-timeline-row-id="entry-${i}"]`);
          expect(row).not.toBeNull();
          const bounds = viewport.getBoundingClientRect();
          const top = row!.getBoundingClientRect().top;
          expect(top).toBeGreaterThanOrEqual(bounds.top - 1);
          expect(top).toBeLessThan(bounds.bottom);
        },
        { timeout: 3500 },
      );
    };
    await jump(4970);
    reads = 0;
    await jump(8731);
    expect(reads).toBe(0);
  });

  // Opening find is navigation; on a list already showing the thread the open
  // action navigates, so the list itself releases follow only when it starts
  // showing a thread whose find is already open.
  function renderObserved() {
    const navigations: TimelineNavigation[] = [];
    const base = baseProps();
    const element = (next: Partial<TimelineProps>) => (
      <MessagesTimeline
        {...base}
        timelineEntries={[message("Where is the sidebar fix?")]}
        onViewportAttach={(viewport) =>
          viewport.subscribe((navigation) => navigations.push(navigation))
        }
        {...next}
      />
    );
    return { navigations, element };
  }
  const released = { source: "command", releasesFollow: true };

  it("reveals the previous match in a table without scrolling a sibling table", async () => {
    setup();
    const columns = Array.from({ length: 12 }, (_, index) => `DiagnosticsColumn${index}`);
    const cells = ["needle", ...columns.slice(1, -1), "needle"];
    const table = [columns, columns.map(() => "---"), cells]
      .map((row) => `| ${row.join(" | ")} |`)
      .join("\n");
    const entry = message(`${table}\n\n${table}`);
    const props = {
      ...baseProps(),
      timelineEntries: [entry],
      liveFollowEnabled: false,
      findOpen: true,
      findExpanded: true,
      findQuery: "needle",
    };
    const element = (occurrence: number, navigationId: number) => (
      <MessagesTimeline
        {...props}
        activeFindMatch={{ entryId: entry.id, runId: null, occurrence }}
        findNavigationId={navigationId}
      />
    );
    await using screen = await renderElement(element(1, 1));
    const [viewport, sibling] = await vi.waitFor(() => {
      const tables = screen.container.querySelectorAll<HTMLElement>(
        '.chat-markdown-table-container [data-slot="scroll-area-viewport"]',
      );
      expect(tables).toHaveLength(2);
      return [tables[0]!, tables[1]!] as const;
    });
    viewport.scrollLeft = viewport.scrollWidth;
    sibling.scrollLeft = sibling.scrollWidth;
    const siblingOffset = sibling.scrollLeft;
    const clip = viewport.getBoundingClientRect();
    expect(viewport.querySelector("td")!.getBoundingClientRect().right).toBeLessThan(clip.left);
    expect(siblingOffset).toBeGreaterThan(0);

    await screen.rerender(element(0, 2));
    await vi.waitFor(() => {
      const [match] = CSS.highlights.get("coop-thread-find-active") ?? [];
      if (!(match instanceof Range)) throw new Error("Missing active match range");
      expect(match.startContainer.parentElement?.closest("td")).toBe(viewport.querySelector("td"));
      expect(match.getBoundingClientRect().left).toBeGreaterThanOrEqual(clip.left - 1);
    });
    expect(sibling.scrollLeft).toBe(siblingOffset);
  });

  it("reveals a match in a nested table clipped by the outer table", async () => {
    setup();
    const columns = Array.from({ length: 12 }, (_, index) => `<td>DiagnosticsColumn${index}</td>`);
    const entry = message(
      `<table><tbody><tr>${columns.join("")}<td><table><tbody><tr><td>needle</td></tr></tbody></table></td></tr></tbody></table>`,
      { role: "assistant" },
    );
    const props = {
      ...baseProps(),
      timelineEntries: [entry],
      liveFollowEnabled: false,
      findOpen: true,
      findExpanded: true,
      findQuery: "needle",
    };
    await using screen = await renderElement(<MessagesTimeline {...props} />);
    const outerViewport = await vi.waitFor(() => {
      const viewport = screen.container.querySelector(
        '.chat-markdown-table-container [data-slot="scroll-area-viewport"]',
      );
      const nestedCell = viewport?.querySelector("table table td");
      expect(nestedCell?.textContent).toBe("needle");
      expect(nestedCell!.getBoundingClientRect().left).toBeGreaterThan(
        viewport!.getBoundingClientRect().right,
      );
      return viewport!;
    });

    await screen.rerender(
      <MessagesTimeline
        {...props}
        activeFindMatch={{ entryId: entry.id, runId: null, occurrence: 0 }}
        findNavigationId={1}
      />,
    );
    await vi.waitFor(() => {
      const [match] = CSS.highlights.get("coop-thread-find-active") ?? [];
      if (!(match instanceof Range)) throw new Error("Missing active match range");
      const bounds = match.getBoundingClientRect();
      const clip = outerViewport.getBoundingClientRect();
      expect(bounds.left).toBeGreaterThanOrEqual(clip.left - 1);
      expect(bounds.right).toBeLessThanOrEqual(clip.right + 1);
    });
  });

  it("releases follow once when it starts showing a thread whose find is open", async () => {
    setup();
    const { navigations, element } = renderObserved();
    await using screen = await renderElement(element({}));
    expect(navigations).toEqual([]);

    const other = "environment-local:thread-find-open";
    await screen.rerender(element({ routeThreadKey: other, findOpen: true }));
    expect(navigations).toEqual([released]);
    await screen.rerender(element({ routeThreadKey: other, findOpen: false }));
    await screen.rerender(element({ routeThreadKey: other, findOpen: true }));
    expect(navigations).toEqual([released]);
  });

  it("releases follow once when it mounts on a thread whose find is open", async () => {
    setup();
    const { navigations, element } = renderObserved();
    await using screen = await renderElement(element({ findOpen: true }));
    await screen.rerender(element({ findOpen: true }));
    expect(navigations).toEqual([released]);
  });

  it("still restores the position of a thread it switches to whose find is open", async () => {
    setup();
    const base = baseProps();
    const other = "environment-local:thread-find-open-positioned";
    const replies = Array.from({ length: 40 }, (_, index) =>
      message(`Reply ${index}\n\n${"line\n\n".repeat(8)}`, { role: "assistant" }, `r-${index}`),
    );
    rememberTimelinePosition(
      other,
      { rowId: "entry-r-20", offsetWithinRow: 0, scrollOffset: 0, atEnd: false },
      false,
    );
    await using screen = await renderElement(
      <MessagesTimeline {...base} timelineEntries={[message("Short thread")]} />,
    );
    await screen.rerender(
      <MessagesTimeline
        {...base}
        routeThreadKey={other}
        timelineEntries={replies}
        liveFollowEnabled={false}
        findOpen
      />,
    );
    const viewport = base.listRef.current!.getScrollableNode()!;
    await vi.waitFor(() => {
      const row = screen.container.querySelector('[data-timeline-row-id="entry-r-20"]');
      expect(row).not.toBeNull();
      expect(
        Math.abs(row!.getBoundingClientRect().top - viewport.getBoundingClientRect().top),
      ).toBeLessThanOrEqual(2);
    });
  });
  it("reveals find's match, not the remembered row, on a thread it switches to", async () => {
    setup();
    const base = baseProps();
    const other = "environment-local:thread-find-open-match";
    const replies = Array.from({ length: 40 }, (_, index) =>
      message(
        `${index === 5 ? "Needle here" : `Reply ${index}`}\n\n${"line\n\n".repeat(8)}`,
        { role: "assistant" },
        `r-${index}`,
      ),
    );
    rememberTimelinePosition(
      other,
      { rowId: "entry-r-20", offsetWithinRow: 0, scrollOffset: 0, atEnd: false },
      false,
    );
    await using screen = await renderElement(
      <MessagesTimeline {...base} timelineEntries={[message("Short thread")]} />,
    );
    await screen.rerender(
      <MessagesTimeline
        {...base}
        routeThreadKey={other}
        timelineEntries={replies}
        liveFollowEnabled={false}
        findOpen
        findExpanded
        findQuery="Needle"
        activeFindMatch={{ entryId: "entry-r-5", runId: null, occurrence: 0 }}
      />,
    );
    const viewport = base.listRef.current!.getScrollableNode()!;
    await vi.waitFor(() => {
      const row = screen.container.querySelector('[data-timeline-row-id="entry-r-5"]');
      expect(row).not.toBeNull();
      const bounds = viewport.getBoundingClientRect();
      const top = row!.getBoundingClientRect().top;
      expect(top).toBeGreaterThanOrEqual(bounds.top);
      expect(top).toBeLessThan(bounds.bottom);
    });
  });
});

describe("compact reasoning math", () => {
  it.each([
    [
      "## Reasoning\n\nUse **norm** $|x|$ and \\[x^2\\]",
      [
        ["text", "Reasoning Use norm "],
        ["inlineMath", "|x|"],
        ["text", " and "],
        ["inlineMath", "x^2"],
      ],
    ],
    [
      "  Lead   **bold**\n\n   *em*  `code`  \n\n- one\n-   two\n\n> quote\n> more\n\ntrail   ",
      [["text", "Lead bold em code one two quote more trail"]],
    ],
    [
      "$a$ starts, ends with $b$",
      [
        ["inlineMath", "a"],
        ["text", " starts, ends with "],
        ["inlineMath", "b"],
      ],
    ],
    [
      "before   $x$\n\n$$\ny\n$$\n\n   after",
      [
        ["text", "before "],
        ["inlineMath", "x"],
        ["text", " "],
        ["inlineMath", "y"],
        ["text", " after"],
      ],
    ],
    [
      "a *b*$c$**d** e",
      [
        ["text", "a b"],
        ["inlineMath", "c"],
        ["text", "d e"],
      ],
    ],
    [
      "$a$![](x.png)$b$",
      [
        ["inlineMath", "a"],
        ["text", ""],
        ["inlineMath", "b"],
      ],
    ],
    [
      "| a | b |\n| - | - |\n| $x$ | y  z |",
      [
        ["text", "a b "],
        ["inlineMath", "x"],
        ["text", " y z"],
      ],
    ],
    [
      'See [a  link](https://example.com "t") ![alt   text](img.png) <b>bold</b> <!-- c -->\n\n[ref]: https://example.com\n\n:::note\nbody\n:::',
      [["text", "See a link alt text bold :::note body :::"]],
    ],
    [
      "line one\r\nline two\r\n\r\nnext  nbsp　wide 😀𝑥 end",
      [["text", "line one line two next nbsp wide 😀𝑥 end"]],
    ],
    [
      `${"x".repeat(THOUGHT_PREVIEW_MAX_LENGTH - 1)}😀 tail`,
      [["text", "x".repeat(THOUGHT_PREVIEW_MAX_LENGTH - 1)]],
    ],
    ["\\$5 and \\$6, \\*not em\\*", [["text", "$5 and $6, *not em*"]]],
    ["hard  \nbreak\\\nagain", [["text", "hard break again"]]],
    ["<div>only html</div>", [["text", "Reasoning"]]],
  ])("keeps formulas while flattening compact reasoning previews: %j", (source, expected) => {
    const tree = parseMarkdownWithMath(source);
    remarkThoughtPreview("Reasoning")(tree);
    expect(tree.children.map((node) => [node.type, "value" in node ? node.value : null])).toEqual(
      expected,
    );
  });

  it("stops reading the tree once the preview is full", () => {
    const beyondCap = (): string => {
      throw new Error("read beyond cap");
    };
    const head = "x".repeat(THOUGHT_PREVIEW_MAX_LENGTH - 2);
    const tree: Root = {
      type: "root",
      children: [
        {
          type: "paragraph",
          children: [
            { type: "text", value: head },
            { type: "strong", children: [{ type: "text", value: "yz beyond" }] },
            {
              type: "inlineMath",
              get value() {
                return beyondCap();
              },
            },
          ],
        },
        {
          type: "paragraph",
          children: [
            {
              type: "text",
              get value() {
                return beyondCap();
              },
            },
          ],
        },
      ],
    };
    remarkThoughtPreview("Reasoning")(tree);
    expect(tree.children).toEqual([{ type: "text", value: `${head}yz` }]);
  });
});

it("renders automatic compaction as one live divider that finishes with its reason and token delta", async () => {
  setup();
  const fixture = makeStreamingTimelineFixture();
  const prompt = fixture.visibleTurnItems[3]!;
  const assistant = fixture.visibleTurnItems[5]!;
  if (prompt.item.type !== "user_message" || assistant.item.type !== "assistant_message") {
    throw new Error("Expected streaming fixture messages");
  }
  const promptItem = prompt.item;
  const compaction = {
    ...assistant,
    item: {
      ...assistant.item,
      type: "compaction" as const,
      driver: null,
      beforeTokenCount: 899_000,
    },
  };
  const entries = (completed: boolean) =>
    deriveTimelineEntriesFromVisibleTurnItems({
      visibleTurnItems: [
        {
          ...prompt,
          item: { ...promptItem, text: "/compact", idleCompaction: "beforeCacheExpires" },
        },
        {
          ...compaction,
          item: {
            ...compaction.item,
            status: completed ? "completed" : "running",
            afterTokenCount: completed ? 19_000 : undefined,
          },
        },
      ],
      optimisticMessages: [],
    });
  const props = baseProps();
  const ui = (completed: boolean) => (
    <MessagesTimeline
      {...props}
      timelineEntries={entries(completed)}
      isWorking={!completed}
      isCompacting={!completed}
      activeTurnStartedAt={fixture.time(5)}
      latestRun={{
        runId: fixture.runId,
        status: completed ? "completed" : "running",
        startedAt: fixture.time(5),
        completedAt: completed ? fixture.time(9) : null,
      }}
    />
  );
  const container = document.createElement("div");
  container.style.cssText = "height: 1200px; width: 900px; display: flex; flex-direction: column;";
  await using screen = await render(ui(false), { container });
  await expect
    .element(screen.getByRole("separator", { name: "Compacting before the cache expires…" }))
    .toBeVisible();
  expect(container.textContent).not.toContain("/compact");
  expect(container.textContent).not.toContain("Thinking");
  expect(container.textContent).not.toContain("Working");
  expect(container.querySelectorAll('[role="separator"]')).toHaveLength(1);
  await screen.rerender(ui(true));
  await expect
    .element(
      screen.getByRole("separator", {
        name: "Auto-compacted before cache expiry 899K → 19K tokens",
      }),
    )
    .toBeVisible();
  expect(container.querySelectorAll('[role="separator"]')).toHaveLength(1);
  expect(container.textContent).not.toContain("Compacting before");
});

vi.mock(import("~/state/query"), async (original) => {
  const { environmentQuery } = await import("./MessagesTimeline.mockState");
  return {
    ...(await original()),
    useEnvironmentQuery: (() => ({
      data: environmentQuery.data,
      dataUpdatedAt: 0,
      error: environmentQuery.error,
      failure: null,
      isPending: false,
      isSuccess: false,
      refresh: () => {},
    })) as never,
  };
});
