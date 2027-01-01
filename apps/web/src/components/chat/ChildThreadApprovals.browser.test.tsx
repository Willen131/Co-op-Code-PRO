import "~/index.css";
import type { ChildThreadApproval } from "@coop-code/client-runtime/state/thread-requests";
import { EnvironmentId, RuntimeRequestId, ThreadId } from "@coop-code/contracts";
import * as Cause from "effect/Cause";
import * as DateTime from "effect/DateTime";
import { AsyncResult, Atom } from "effect/reactivity";
import { expect, it, vi } from "vite-plus/test";

import { useComposerDraftStore } from "../../composerDraftStore";
import { page } from "vite-plus/test/browser";
import { render } from "../../../test/render";

const state = vi.hoisted(() => ({
  respond: vi.fn(),
  takeover: vi.fn(),
  setMode: vi.fn(),
  respondToken: { kind: "respond" },
  takeoverToken: { kind: "takeover" },
  live: true,
  approvalsAtom: null as unknown,
}));

vi.mock("../../state/entities", () => ({
  useQuietThreadShell: () => ({ providerInstanceId: "codex", runtimeMode: "approval-required" }),
  useQuietThreadProjection: () => ({
    projection: {
      providerSessions: [
        {
          status: "ready",
          capabilities: { sessions: { supportsRuntimeModeSwitchInSession: state.live } },
        },
      ],
    },
  }),
}));
vi.mock("../../state/environments", () => ({
  useEnvironmentProviders: () =>
    new Map([
      ["child-env", [{ instanceId: "codex", supportedRuntimeModes: ["auto", "full-access"] }]],
    ]),
}));
vi.mock("../../state/managedPolicy", () => ({ useManagedPolicy: () => undefined }));
vi.mock("../../state/use-orchestration-command", () => ({
  useOrchestrationCommand: () => state.setMode,
}));

vi.mock("../../state/session", () => ({ useEnvironmentScope: () => true }));
vi.mock("../../state/use-atom-command", () => ({
  useAtomCommand: (command: unknown) =>
    command === state.takeoverToken ? state.takeover : state.respond,
}));
vi.mock("../../state/threads", () => ({
  childThreadApprovalsAtom: () => state.approvalsAtom,
  threadEnvironment: {
    respondToApproval: state.respondToken,
    takeoverApprovalReview: state.takeoverToken,
  },
}));

import { ChildThreadApprovals } from "./ChildThreadApprovals";

function setup(parentReview?: ChildThreadApproval["approval"]["parentReview"]) {
  state.live = true;
  state.setMode.mockReset().mockResolvedValue(AsyncResult.success(undefined));
  state.takeover.mockReset().mockResolvedValue(AsyncResult.success(undefined));
  state.respond.mockReset();
  state.respond
    .mockResolvedValueOnce(AsyncResult.failure(Cause.fail(new Error("Child environment offline"))))
    .mockResolvedValueOnce(AsyncResult.success(undefined));
  const thread = {
    environmentId: EnvironmentId.make("child-env"),
    threadId: ThreadId.make("child"),
  };
  state.approvalsAtom = Atom.make<ReadonlyArray<ChildThreadApproval>>([
    {
      thread,
      title: "Compile task",
      approval: {
        requestId: RuntimeRequestId.make("approval"),
        requestKind: "command",
        detail: "Run compiler",
        createdAt: "2026-11-01T00:00:00.000Z",
        responseCapability: "live",
        ...(parentReview ? { parentReview } : {}),
      },
    },
  ]);
  return thread;
}

it("shows a failed decision and clears the error when the user retries", async () => {
  const thread = setup();
  await using screen = await render(<ChildThreadApprovals threadRef={thread} />);
  await screen.getByRole("button", { name: "Allow once", exact: true }).click();
  await expect.element(screen.getByRole("alert")).toHaveTextContent("Child environment offline");
  await screen.getByRole("button", { name: "Allow once", exact: true }).click();
  await expect.element(screen.getByRole("alert")).not.toBeInTheDocument();
});

it.each([
  { label: "Auto", mode: "auto" },
  { label: "Full access", mode: "full-access" },
])(
  "switches the requesting child to $mode before allowing once when live switch is supported",
  async ({ label, mode }) => {
    const thread = setup();
    const order: string[] = [];
    state.setMode
      .mockReset()
      .mockResolvedValueOnce(
        AsyncResult.failure(Cause.fail(new Error("Policy ceiling blocks mode switch"))),
      )
      .mockImplementationOnce(async () => {
        order.push("setMode");
        return AsyncResult.success(undefined);
      });
    state.respond.mockReset().mockImplementation(async () => {
      order.push("respond");
      return AsyncResult.success(undefined);
    });
    using draftMode = vi
      .spyOn(useComposerDraftStore.getState(), "setRuntimeMode")
      .mockImplementation(() => {});
    await using screen = await render(<ChildThreadApprovals threadRef={thread} />);
    const choose = async () => {
      await screen.getByRole("button", { name: "More approval options" }).click();
      await page
        .getByRole("menuitem", { name: new RegExp("Allow and switch to " + label) })
        .click();
    };
    await choose();
    await expect
      .element(screen.getByRole("alert"))
      .toHaveTextContent("Policy ceiling blocks mode switch");
    expect(state.respond).not.toHaveBeenCalled();
    expect(draftMode).not.toHaveBeenCalled();

    await choose();
    expect(order).toEqual(["setMode", "respond"]);
    expect(state.setMode).toHaveBeenLastCalledWith({
      environmentId: thread.environmentId,
      input: { threadId: thread.threadId, runtimeMode: mode, createdAt: expect.any(String) },
    });
    expect(state.respond).toHaveBeenLastCalledWith({
      environmentId: thread.environmentId,
      input: { threadId: thread.threadId, requestId: "approval", decision: "accept" },
    });
    expect(draftMode).toHaveBeenCalledWith(thread, mode);
    await expect.element(screen.getByRole("alert")).not.toBeInTheDocument();
  },
);

it("allows once before updating next-turn draft mode when live switch is unsupported", async () => {
  const thread = setup();
  state.live = false;
  using draftMode = vi
    .spyOn(useComposerDraftStore.getState(), "setRuntimeMode")
    .mockImplementation(() => {});
  await using screen = await render(<ChildThreadApprovals threadRef={thread} />);
  const choose = async () => {
    await screen.getByRole("button", { name: "More approval options" }).click();
    const item = page.getByRole("menuitem", { name: /Allow and switch to Full access/ });
    await expect
      .element(item.getByText(/Applies from the next turn without interrupting this turn\./))
      .toBeVisible();
    await item.click();
  };
  await choose();
  expect(state.setMode).not.toHaveBeenCalled();
  expect(draftMode).not.toHaveBeenCalled();
  await choose();
  expect(state.respond).toHaveBeenLastCalledWith({
    environmentId: thread.environmentId,
    input: { threadId: thread.threadId, requestId: "approval", decision: "accept" },
  });
  expect(state.setMode).not.toHaveBeenCalled();
  expect(draftMode).toHaveBeenCalledWith(thread, "full-access");
});

it("renders a lightweight reviewing strip and dispatches takeover on click", async () => {
  const thread = setup({
    status: "reviewing",
    parentThreadId: ThreadId.make("parent"),
    updatedAt: DateTime.makeUnsafe("2026-11-01T00:00:01.000Z"),
  });
  state.takeover
    .mockReset()
    .mockResolvedValueOnce(AsyncResult.failure(Cause.fail(new Error("Takeover failed"))))
    .mockResolvedValueOnce(AsyncResult.success(undefined));
  await using screen = await render(<ChildThreadApprovals threadRef={thread} />);
  await expect
    .element(screen.getByText(/Parent agent is reviewing permission request for Compile task/))
    .toBeVisible();
  await expect
    .element(screen.getByRole("button", { name: "Allow once", exact: true }))
    .not.toBeInTheDocument();

  await screen.getByRole("button", { name: "Take over now" }).click();
  await expect.element(screen.getByRole("alert")).toHaveTextContent("Takeover failed");
  await screen.getByRole("button", { name: "Take over now" }).click();
  expect(state.takeover).toHaveBeenLastCalledWith({
    environmentId: thread.environmentId,
    input: { threadId: thread.threadId, requestId: "approval" },
  });
  await expect.element(screen.getByRole("alert")).not.toBeInTheDocument();
});

it("renders the full approval card with escalatedReason when escalated", async () => {
  const thread = setup({
    status: "escalated",
    parentThreadId: ThreadId.make("parent"),
    escalatedReason: "Command modifies files outside workspace",
    updatedAt: DateTime.makeUnsafe("2026-11-01T00:00:02.000Z"),
  });
  await using screen = await render(<ChildThreadApprovals threadRef={thread} />);
  await expect.element(screen.getByText(/Approval needed from Compile task/)).toBeVisible();
  await expect
    .element(
      screen.getByText(/Escalated by parent agent: Command modifies files outside workspace/),
    )
    .toBeVisible();
  await expect
    .element(screen.getByRole("button", { name: "Allow once", exact: true }))
    .toBeVisible();
});

it("distinguishes user takeover from parent agent escalation", async () => {
  const thread = setup({
    status: "escalated",
    parentThreadId: ThreadId.make("parent"),
    escalatedReason: "User took over approval review",
    updatedAt: DateTime.makeUnsafe("2026-11-01T00:00:03.000Z"),
  });
  await using screen = await render(<ChildThreadApprovals threadRef={thread} />);
  await expect
    .element(screen.getByText("You took over approval review from the parent agent."))
    .toBeVisible();
  await expect.element(screen.getByText(/Escalated by parent agent/)).not.toBeInTheDocument();
  await expect
    .element(screen.getByRole("button", { name: "Allow once", exact: true }))
    .toBeVisible();
});

it("exposes child-thread-approvals slot and 44-48px wrapping touch buttons on narrow viewports", async () => {
  const previousViewport = { width: window.innerWidth, height: window.innerHeight };
  await page.viewport(390, 844);
  await using _viewport = {
    [Symbol.asyncDispose]: () => page.viewport(previousViewport.width, previousViewport.height),
  };

  const thread = setup();
  await using screen = await render(<ChildThreadApprovals threadRef={thread} />);
  const root = screen.container.querySelector<HTMLElement>('[data-slot="child-thread-approvals"]');
  expect(root).not.toBeNull();
  expect(root!.scrollWidth).toBeLessThanOrEqual(root!.clientWidth + 1);

  for (const button of [
    screen.getByRole("button", { name: "Decline", exact: true }).element(),
    screen.getByRole("button", { name: "Allow once", exact: true }).element(),
    screen.getByRole("button", { name: "More approval options" }).element(),
  ]) {
    const rect = button.getBoundingClientRect();
    expect(rect.height).toBeGreaterThanOrEqual(44);
    expect(rect.height).toBeLessThanOrEqual(48);
    expect(getComputedStyle(button).whiteSpace).toBe("normal");
  }

  const reviewingThread = setup({
    status: "reviewing",
    parentThreadId: ThreadId.make("parent"),
    updatedAt: DateTime.makeUnsafe("2026-11-01T00:00:04.000Z"),
  });
  await using reviewingScreen = await render(<ChildThreadApprovals threadRef={reviewingThread} />);
  const reviewingRoot = reviewingScreen.container.querySelector<HTMLElement>(
    '[data-slot="child-thread-approvals"]',
  );
  expect(reviewingRoot).not.toBeNull();
  const takeoverButton = reviewingScreen.getByRole("button", { name: "Take over now" }).element();
  const takeoverRect = takeoverButton.getBoundingClientRect();
  expect(takeoverRect.height).toBeGreaterThanOrEqual(44);
  expect(takeoverRect.height).toBeLessThanOrEqual(48);
  expect(getComputedStyle(takeoverButton).whiteSpace).toBe("normal");
});
