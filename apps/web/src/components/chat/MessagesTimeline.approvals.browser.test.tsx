import {
  type TimelineProps,
  baseProps,
  message,
  renderElement,
  click,
  setup,
} from "./MessagesTimeline.harness";

import { flushSync } from "react-dom";
import { LegendList } from "@legendapp/list/react";

import { page, userEvent } from "vite-plus/test/browser";
import { RunId, RuntimeRequestId, TurnItemId } from "@coop-code/contracts";

import { useState, type CSSProperties } from "react";

import { GTProvider } from "gt-react";
import { describe, expect, it, vi } from "vite-plus/test";

import "~/index.css";

import { act, render } from "../../../test/render";
import { ChangedFilesCard } from "./ChangedFilesTree";
import { MessagesTimeline } from "./MessagesTimeline";

import { makeStreamingTimelineFixture } from "../../test-fixtures";
import {
  type PendingApproval,
  deriveTimelineEntriesFromVisibleTurnItems,
} from "../../session-logic";

import type { TimelineNavigation } from "./timelineViewport";

function TimelineChangedFilesCard() {
  const [expanded, setExpanded] = useState(true);
  return (
    <ChangedFilesCard
      runId={RunId.make("run-1")}
      files={["src/a.ts", "src/b.ts", "src/c.ts"].map((path) => ({
        path,
        kind: "modified",
        additions: 1,
        deletions: 0,
      }))}
      totals={{ count: 3, additions: 3, deletions: 0 }}
      allDirectoriesExpanded={expanded}
      resolvedTheme="light"
      onToggleAllDirectories={() => setExpanded((value) => !value)}
      onOpenTurnDiff={() => {}}
    />
  );
}

function ChangedFilesTimeline() {
  return (
    <LegendList
      data={["files", "after"]}
      keyExtractor={(item) => item}
      estimatedItemSize={100}
      recycleItems={false}
      className="h-[600px]"
      renderItem={({ item }) =>
        item === "files" ? <TimelineChangedFilesCard /> : <div data-testid="after">After</div>
      }
    />
  );
}

describe("ChangedFilesCard", () => {
  it.each(["folder", "all folders"])(
    "measures %s collapse and expansion in the same commit",
    async (toggle) => {
      await using screen = await render(<ChangedFilesTimeline />);
      const after = () =>
        screen.container.querySelector('[data-testid="after"]')!.getBoundingClientRect().top;
      const cardBottom = () =>
        screen.container.querySelector("[data-changed-files-state]")!.getBoundingClientRect()
          .bottom;
      await vi.waitFor(() => expect(after()).toBe(cardBottom()));
      const topBefore = after();
      const button = () =>
        screen.container.querySelector<HTMLButtonElement>(
          toggle === "folder"
            ? '[data-changed-file-row="src"] button'
            : 'button[aria-label$="all folders"]',
        )!;
      await act(() => {
        flushSync(() => button().click());
        expect(screen.container.textContent).not.toContain("a.ts");
        expect(after()).toBe(topBefore - 3 * 28);
      });
      await act(() => {
        flushSync(() => button().click());
        expect(screen.container.textContent).toContain("a.ts");
        expect(after()).toBe(topBefore);
      });
    },
  );
});

it("keeps concurrent approvals actionable outside collapsed work and restores settled rows", async () => {
  await page.viewport(390, 844);
  setup();
  const fixture = makeStreamingTimelineFixture();
  const source = fixture.visibleTurnItems[4]!;
  if (source.item.type !== "dynamic_tool") throw new Error("Expected fixture tool");
  const sourceItem = source.item;
  const commandRequest = RuntimeRequestId.make("command-approval");
  const appRequest = RuntimeRequestId.make("app-approval");
  const approvals: PendingApproval[] = [
    {
      requestId: commandRequest,
      requestKind: "command",
      createdAt: fixture.time(6),
      detail: "printf '" + "long-command ".repeat(80) + "'",
      reason: "Needs permission to run the command",
      fullAccessOverride: "ask_rule",
      responseCapability: "live",
    },
    {
      requestId: appRequest,
      requestKind: "permission",
      createdAt: fixture.time(6),
      detail: "Open the current tab",
      appName: "Safari",
      options: [
        { decision: "decline", label: "Deny" },
        { decision: "accept", label: "Allow Safari once" },
        {
          decision: "acceptAlways",
          label: "Always allow Safari",
          warning: "Applies to future requests",
        },
      ],
      responseCapability: "live",
    },
  ];
  const entries = (completed = false) =>
    deriveTimelineEntriesFromVisibleTurnItems({
      visibleTurnItems: [
        { ...source, item: { ...sourceItem, status: completed ? "completed" : sourceItem.status } },
        ...approvals.map((approval, index) => ({
          ...source,
          position: source.position + index + 1,
          sourceItemId: TurnItemId.make(`approval-${index}`),
          item: {
            ...sourceItem,
            id: TurnItemId.make(`approval-${index}`),
            type: "approval_request" as const,
            status: completed ? ("completed" as const) : ("waiting" as const),
            requestId: approval.requestId,
            requestKind: approval.requestKind,
            prompt: approval.detail,
          },
        })),
      ],
      optimisticMessages: [],
    });
  const props = baseProps();
  const onRespondToApproval = vi.fn(async () => {});
  const ui = (overrides: Partial<TimelineProps> = {}) => (
    <MessagesTimeline
      {...props}
      timelineEntries={entries()}
      pendingApprovals={approvals}
      canOperateThread
      onRespondToApproval={onRespondToApproval}
      isWorking
      runningRunId={fixture.runId}
      {...overrides}
    />
  );
  await using screen = await renderElement(ui());
  await expect.element(screen.getByRole("group", { name: "Command approval" })).toBeVisible();
  await expect
    .element(screen.getByRole("group", { name: "App permission approval" }))
    .toBeVisible();
  await expect.element(screen.getByText(approvals[0]!.detail!, { exact: true })).toBeVisible();
  await expect.element(screen.getByText("Needs permission to run the command")).toBeVisible();
  await vi.waitFor(() => {
    expect(
      getComputedStyle(screen.getByLabelText("Command", { exact: true }).element()).userSelect,
    ).toBe("text");
    expect(
      getComputedStyle(screen.getByText("Needs permission to run the command").element())
        .userSelect,
    ).toBe("text");
  });
  await expect.element(screen.getByText("Safari", { exact: true })).toBeVisible();
  const approvalCard = screen.getByRole("group", { name: "Command approval" }).element();
  expect(approvalCard.scrollWidth).toBeLessThanOrEqual(approvalCard.clientWidth);
  for (const name of ["Decline", "Allow Safari once"]) {
    expect(
      screen.getByRole("button", { name }).element().getBoundingClientRect().height,
    ).toBeGreaterThanOrEqual(44);
  }
  await click(screen.button("Why am I being asked this?"));
  await expect.element(page.getByText(/an ask rule in the agent's own settings/)).toBeVisible();
  await click(screen.button("Why am I being asked this?"));
  await click(screen.buttons("More approval options")[1]!);
  await expect.element(page.getByRole("menuitem", { name: "Always allow Safari" })).toBeVisible();
  await page.getByRole("menuitem", { name: "Always allow Safari" }).click();
  expect(onRespondToApproval).toHaveBeenLastCalledWith(appRequest, "acceptAlways");
  await click(screen.buttons("More approval options")[0]!);
  await expect.element(page.getByRole("menuitem", { name: "Cancel", exact: true })).toBeVisible();
  await page.getByRole("menuitem", { name: "Always allow this session" }).click();
  expect(onRespondToApproval).toHaveBeenLastCalledWith(commandRequest, "acceptForSession");
  await click(screen.button("Decline"));
  expect(onRespondToApproval).toHaveBeenLastCalledWith(commandRequest, "decline");
  await click(screen.button("Allow Safari once"));
  expect(onRespondToApproval).toHaveBeenLastCalledWith(appRequest, "accept");
  const responsesBeforeKeyboard = onRespondToApproval.mock.calls.length;
  screen.getByLabelText("Command", { exact: true }).element().focus();
  await userEvent.keyboard("{Enter}");
  expect(onRespondToApproval).toHaveBeenCalledTimes(responsesBeforeKeyboard);
  const commandApproval = screen.getByRole("group", { name: "Command approval" }).element();
  commandApproval.focus();
  await userEvent.keyboard("{Enter}{Escape}");
  expect(onRespondToApproval.mock.calls.slice(responsesBeforeKeyboard)).toEqual([
    [commandRequest, "accept"],
    [commandRequest, "decline"],
  ]);
  for (const timelineEntries of [entries(), []]) {
    await screen.rerender(
      ui({ timelineEntries, heldApprovalRequestIds: new Set([commandRequest]) }),
    );
    await expect
      .element(screen.getByRole("group", { name: "Command approval" }))
      .not.toBeInTheDocument();
    await vi.waitFor(() => expect(screen.buttons("Allow once")).toHaveLength(0));
    await expect
      .element(screen.getByRole("button", { name: "Allow Safari once", exact: true }))
      .toBeVisible();
    await screen.rerender(ui({ timelineEntries }));
    await expect.element(screen.getByRole("group", { name: "Command approval" })).toBeVisible();
    await vi.waitFor(() => expect(screen.buttons("Allow once")).toHaveLength(1));
  }
  await screen.rerender(ui({ timelineEntries: [], isWorking: false }));
  await expect.element(screen.getByRole("group", { name: "Command approval" })).toBeVisible();
  await click(screen.button("Allow once"));
  expect(onRespondToApproval).toHaveBeenLastCalledWith(commandRequest, "accept");
  await click(screen.button("Deny"));
  expect(onRespondToApproval).toHaveBeenLastCalledWith(appRequest, "decline");
  await screen.rerender(
    ui({
      timelineEntries: [],
      isWorking: false,
      pendingApprovals: [{ ...approvals[0]!, detail: "" }],
    }),
  );
  await expect
    .element(screen.getByLabelText("Command", { exact: true }))
    .toHaveTextContent("Command approval");
  await screen.rerender(ui({ canOperateThread: false }));
  await expect
    .element(screen.getByRole("button", { name: "Allow once", exact: true }))
    .toBeDisabled();
  await vi.waitFor(() => {
    const options = screen.buttons("More approval options");
    expect(options).toHaveLength(2);
    expect(options.every((button) => button.hasAttribute("disabled"))).toBe(true);
  });
  await screen.rerender(ui({ respondingRequestIds: [commandRequest] }));
  await expect
    .element(screen.getByRole("button", { name: "Allow once", exact: true }))
    .toBeDisabled();
  await expect
    .element(screen.getByRole("button", { name: "Allow Safari once", exact: true }))
    .toBeEnabled();
  await screen.rerender(
    ui({ pendingApprovals: [{ ...approvals[0]!, responseCapability: "not_resumable" }] }),
  );
  await expect
    .element(screen.getByText("Provider process is gone. Interrupt or restart the run to respond."))
    .toBeVisible();
  await vi.waitFor(() => expect(screen.buttons("Allow once")).toHaveLength(0));
  await screen.rerender(
    ui({ pendingApprovals: [], timelineEntries: entries(true), isWorking: false }),
  );
  await expect
    .element(screen.getByRole("group", { name: "Command approval" }))
    .not.toBeInTheDocument();
  await vi.waitFor(() => expect(screen.text()).not.toContain("Waiting for approval"));
  await screen.getByRole("button", { expanded: false }).click();
  await expect
    .element(screen.getByRole("button", { name: approvals[0]!.detail!, exact: true }))
    .toBeVisible();
  await expect
    .element(screen.getByRole("button", { name: "Open the current tab", exact: true }))
    .toBeVisible();
});

it("dispatches cancel and marks cancelled approvals and questions on the timeline", async () => {
  await page.viewport(390, 844);
  setup();
  const fixture = makeStreamingTimelineFixture();
  const source = fixture.visibleTurnItems[4]!;
  if (source.item.type !== "dynamic_tool") throw new Error("Expected fixture tool");
  const sourceItem = source.item;
  const approvalId = RuntimeRequestId.make("cancel-approval");
  const questionId = RuntimeRequestId.make("cancel-question");
  const approval: PendingApproval = {
    requestId: approvalId,
    requestKind: "permission",
    createdAt: fixture.time(6),
    detail: "Run migration",
    options: [
      { decision: "cancel", label: "Cancel" },
      { decision: "decline", label: "Decline" },
      { decision: "accept", label: "Allow once" },
    ],
    responseCapability: "live",
  };
  const makeEntries = (
    approvalStatus: "waiting" | "cancelled",
    includeCancelledQuestion: boolean,
  ) =>
    deriveTimelineEntriesFromVisibleTurnItems({
      visibleTurnItems: [
        {
          ...source,
          item: {
            ...sourceItem,
            status: approvalStatus === "waiting" ? sourceItem.status : "completed",
          },
        },
        {
          ...source,
          position: source.position + 1,
          sourceItemId: TurnItemId.make("cancel-approval-item"),
          item: {
            ...sourceItem,
            id: TurnItemId.make("cancel-approval-item"),
            type: "approval_request" as const,
            status: approvalStatus,
            requestId: approvalId,
            requestKind: approval.requestKind,
            prompt: approval.detail,
          },
        },
        ...(includeCancelledQuestion
          ? [
              {
                ...source,
                position: source.position + 2,
                sourceItemId: TurnItemId.make("cancel-question-item"),
                item: {
                  ...sourceItem,
                  id: TurnItemId.make("cancel-question-item"),
                  type: "user_input_request" as const,
                  status: "cancelled" as const,
                  requestId: questionId,
                  questions: [],
                },
              },
            ]
          : []),
      ],
      optimisticMessages: [],
    });
  const onRespondToApproval = vi.fn(async () => {});
  const props = baseProps();
  const ui = (overrides: Partial<TimelineProps> = {}) => (
    <MessagesTimeline
      {...props}
      timelineEntries={makeEntries("waiting", false)}
      pendingApprovals={[approval]}
      canOperateThread
      onRespondToApproval={onRespondToApproval}
      isWorking
      runningRunId={fixture.runId}
      {...overrides}
    />
  );

  await using screen = await renderElement(ui());
  await click(screen.button("More approval options"));
  await expect
    .element(page.getByRole("menuitem", { name: "Always allow this session" }))
    .not.toBeInTheDocument();
  await page.getByRole("menuitem", { name: "Cancel", exact: true }).click();
  expect(onRespondToApproval).toHaveBeenLastCalledWith(approvalId, "cancel");

  await screen.rerender(
    ui({ pendingApprovals: [], timelineEntries: makeEntries("cancelled", false), isWorking: true }),
  );
  await expect
    .element(screen.getByRole("group", { name: "App permission approval" }))
    .not.toBeInTheDocument();
  await vi.waitFor(() => expect(screen.text()).toContain("Run migration · Cancelled"));

  await screen.rerender(
    ui({ pendingApprovals: [], timelineEntries: makeEntries("cancelled", true), isWorking: false }),
  );
  await screen.getByRole("button", { expanded: false }).click();
  await expect
    .element(screen.getByRole("button", { name: "Run migration · Cancelled", exact: true }))
    .toBeVisible();
  await expect
    .element(screen.getByText("Input requested · Cancelled", { exact: true }))
    .toBeVisible();
});

it("translates exact standard acceptAlways label, preserves custom labels, and guards rapid double-clicks", async () => {
  await page.viewport(390, 844);
  setup();
  const fixture = makeStreamingTimelineFixture();
  const standardRequest = RuntimeRequestId.make("standard-always-approval");
  const customRequest = RuntimeRequestId.make("custom-always-approval");
  const approvals: PendingApproval[] = [
    {
      requestId: standardRequest,
      requestKind: "permission",
      createdAt: fixture.time(6),
      detail: "Grant workspace access",
      options: [
        { decision: "decline", label: "Decline" },
        { decision: "acceptAlways", label: "Always allow" },
        { decision: "accept", label: "Allow once" },
      ],
      responseCapability: "live",
    },
    {
      requestId: customRequest,
      requestKind: "permission",
      createdAt: fixture.time(6),
      detail: "Grant Safari access",
      options: [
        { decision: "decline", label: "Decline" },
        { decision: "acceptAlways", label: "Always allow Safari" },
        { decision: "accept", label: "Always allow" },
      ],
      responseCapability: "live",
    },
  ];
  let resolveInFlight!: () => void;
  let blockNext = false;
  const onRespondToApproval = vi.fn(() =>
    blockNext
      ? new Promise<void>((resolve) => {
          resolveInFlight = resolve;
        })
      : Promise.resolve(),
  );
  const translations: Record<string, Record<string, string>> = {
    "zh-CN": {
      "9fe9687b0d482c7d": "取消",
      be5989cafc1c0759: "拒绝",
      "98392ae1bfb83082": "本次会话始终允许",
      "1d160d4ad1e53219": "允许一次",
      b031a0756856e051: "更多审批选项",
      "0ea88bab90b019ce": "始终允许",
      ec6991a9cf83e3c1: "不应翻译的第三方标签",
    },
  };
  await using screen = await renderElement(
    <GTProvider locale="zh-CN" translations={translations}>
      <MessagesTimeline
        {...baseProps()}
        timelineEntries={[]}
        pendingApprovals={approvals}
        canOperateThread
        onRespondToApproval={onRespondToApproval}
        isWorking
        runningRunId={fixture.runId}
      />
    </GTProvider>,
  );

  // Mismatched decision carrying "Always allow" must stay untranslated.
  await expect
    .element(screen.getByRole("button", { name: "Always allow", exact: true }))
    .toBeVisible();

  await click(screen.buttons("更多审批选项")[0]!);
  await expect.element(page.getByRole("menuitem", { name: "始终允许", exact: true })).toBeVisible();
  await page.getByRole("menuitem", { name: "始终允许", exact: true }).click();
  expect(onRespondToApproval).toHaveBeenLastCalledWith(standardRequest, "acceptAlways");

  await click(screen.buttons("更多审批选项")[1]!);
  await expect
    .element(page.getByRole("menuitem", { name: "Always allow Safari", exact: true }))
    .toBeVisible();
  await page.getByRole("menuitem", { name: "Always allow Safari", exact: true }).click();
  expect(onRespondToApproval).toHaveBeenLastCalledWith(customRequest, "acceptAlways");

  // Synchronous double-click while a response is in-flight must only dispatch once.
  const callsBeforeDoubleClick = onRespondToApproval.mock.calls.length;
  blockNext = true;
  const allowOnceButton = screen.button("允许一次");
  await act(async () => {
    allowOnceButton.click();
    allowOnceButton.click();
  });
  expect(onRespondToApproval).toHaveBeenCalledTimes(callsBeforeDoubleClick + 1);
  expect(onRespondToApproval).toHaveBeenLastCalledWith(standardRequest, "accept");
  await expect
    .element(screen.getByRole("button", { name: "允许一次", exact: true }))
    .toBeDisabled();

  // Settling the in-flight response re-enables actions for retry if still pending.
  blockNext = false;
  await act(async () => {
    resolveInFlight();
  });
  await expect.element(screen.getByRole("button", { name: "允许一次", exact: true })).toBeEnabled();
});

it("detects pointerdown on the shifted scrollbar when timeline scrollbar inset is active", async () => {
  const navigations: TimelineNavigation[] = [];
  let stopSubscribing: (() => void) | undefined;
  const entries = Array.from({ length: 12 }, (_, idx) =>
    message(`Message line ${idx}\n`.repeat(4), {}, `shifted-msg-${idx}`),
  );
  await using screen = await render(
    <div
      data-chat-canvas=""
      data-timeline-scrollbar-inset="true"
      className="relative flex h-[400px] w-[1200px] flex-col"
      style={
        {
          "--chat-timeline-scrollbar-inset-end": "304px",
          "--chat-timeline-padding-start": "120px",
          "--chat-timeline-padding-end": "120px",
        } as CSSProperties
      }
    >
      <MessagesTimeline
        {...baseProps()}
        timelineEntries={entries}
        onViewportAttach={(viewport) => {
          stopSubscribing = viewport.subscribe((nav) => navigations.push(nav));
          return () => stopSubscribing?.();
        }}
      />
    </div>,
  );
  const canvas = screen.container.querySelector<HTMLElement>("[data-chat-canvas]")!;
  const scroller = canvas.querySelector<HTMLElement>(".messages-timeline-scroll")!;
  await vi.waitFor(() => {
    expect(
      canvas.getBoundingClientRect().right - scroller.getBoundingClientRect().right,
    ).toBeCloseTo(304, 0);
  });
  const rect = scroller.getBoundingClientRect();
  scroller.dispatchEvent(
    new PointerEvent("pointerdown", {
      bubbles: true,
      clientX: rect.right - 2,
      clientY: rect.top + 60,
    }),
  );
  expect(navigations.at(-1)).toEqual({ source: "pointer", onScrollbar: true });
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
