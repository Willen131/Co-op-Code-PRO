import { ThreadId, type WorktreeSetupSnapshot } from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { act, fakeTimers, render } from "../../../test/render";
import { WorktreeSetupCard } from "./WorktreeSetupCard";

const NOW = new Date("2026-10-26T12:00:10.000Z");

function snapshot(overrides: Partial<WorktreeSetupSnapshot>): WorktreeSetupSnapshot {
  return {
    threadId: ThreadId.make("thread-1"),
    phase: "running",
    startedAt: "2026-10-26T12:00:00.000Z",
    endedAt: null,
    branch: "coop/feature",
    baseRef: "main",
    worktreePath: "/repo/.coop-code/worktrees/feature",
    setupScript: null,
    stages: [
      {
        id: "fetch",
        status: "done",
        startedAt: "2026-10-26T12:00:00.000Z",
        endedAt: "2026-10-26T12:00:03.000Z",
        percent: null,
        detail: null,
        tail: [],
      },
      {
        id: "checkout",
        status: "running",
        startedAt: "2026-10-26T12:00:03.000Z",
        endedAt: null,
        percent: null,
        detail: null,
        tail: [],
      },
    ],
    error: null,
    sequence: 1,
    ...overrides,
  };
}

const card = (value: WorktreeSetupSnapshot) => (
  <WorktreeSetupCard snapshot={value} onCancel={null} onWorkLocally={null} onOpenTerminal={null} />
);

it("ticks the running stage while finished stages keep their duration", async () => {
  using _timers = fakeTimers();
  vi.setSystemTime(NOW);
  await using screen = await render(card(snapshot({})));
  // Assert synchronously: expect.element polls on timers these tests fake.
  const section = screen.getByRole("region", { name: "Worktree setup" });

  expect(section.element().textContent).toContain("Fetch base branch3s");
  expect(section.element().textContent).toContain("Check out files7s");

  await act(async () => {
    await vi.advanceTimersByTimeAsync(5_000);
  });
  expect(section.element().textContent).toContain("Fetch base branch3s");
  expect(section.element().textContent).toContain("Check out files12s");
});

it("stops a stage interrupted by the setup ending at the setup's end", async () => {
  using _timers = fakeTimers();
  vi.setSystemTime(NOW);
  const failed = snapshot({ phase: "failed", endedAt: "2026-10-26T12:00:05.000Z" });
  await using screen = await render(card(failed));
  const section = screen.getByRole("region", { name: "Worktree setup" });

  expect(section.element().textContent).toContain("Check out files2s");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(5_000);
  });
  expect(section.element().textContent).toContain("Check out files2s");
});

it("displays a script label and prevents a second cancellation until the first fails", async () => {
  const request = Promise.withResolvers<boolean>();
  const onCancel = vi.fn(() => request.promise);
  await using screen = await render(
    <WorktreeSetupCard
      snapshot={snapshot({ setupScript: "Install dependencies" })}
      onCancel={onCancel}
      onWorkLocally={null}
      onOpenTerminal={null}
    />,
  );
  await expect.element(screen.getByText("Install dependencies")).toBeVisible();
  await screen.getByRole("button", { name: "Cancel" }).click();
  const pending = screen.getByRole("button", { name: "Cancelling…" });
  await expect.element(pending).toBeDisabled();
  pending.element().dispatchEvent(new MouseEvent("click", { bubbles: true }));
  expect(onCancel).toHaveBeenCalledOnce();
  request.resolve(false);
  await expect.element(screen.getByRole("button", { name: "Cancel" })).toBeEnabled();
});

it("displays setupScript details and wires terminal, work-locally, and cancel actions", async () => {
  const onCancel = vi.fn();
  const onWorkLocally = vi.fn();
  const onOpenTerminal = vi.fn();
  const runningSetup = snapshot({
    setupScript: {
      name: "Install deps",
      command: "pnpm install --frozen-lockfile",
      terminalId: "term-setup-1",
    },
    stages: [
      {
        id: "fetch",
        status: "done",
        startedAt: "2026-10-26T12:00:00.000Z",
        endedAt: "2026-10-26T12:00:02.000Z",
        percent: null,
        detail: null,
        tail: [],
      },
      {
        id: "setup-script",
        status: "running",
        startedAt: "2026-10-26T12:00:02.000Z",
        endedAt: null,
        percent: null,
        detail: null,
        tail: [],
      },
    ],
  });

  await using screen = await render(
    <WorktreeSetupCard
      snapshot={runningSetup}
      onCancel={onCancel}
      onWorkLocally={onWorkLocally}
      onOpenTerminal={onOpenTerminal}
    />,
  );

  await vi.waitFor(() => {
    const stage = screen.container.querySelector('[data-worktree-setup-stage="setup-script"]');
    expect(stage?.getAttribute("data-worktree-setup-status")).toBe("running");
    expect(stage?.textContent).toContain("Install deps");
    expect(stage?.textContent).not.toContain("Run setup script");
  });
  expect(screen.container.querySelector("pre")).toBeNull();

  const detailsButton = screen.getByRole("button", { name: "Details" });
  await expect.element(detailsButton).toHaveAttribute("aria-expanded", "false");
  await userEvent.click(detailsButton);
  await expect.element(detailsButton).toHaveAttribute("aria-expanded", "true");
  await expect.element(screen.getByText("Setup", { exact: true })).toBeVisible();
  await expect.element(screen.getByText("pnpm install --frozen-lockfile")).toBeVisible();

  await userEvent.click(screen.getByRole("button", { name: "Open terminal" }));
  await userEvent.click(screen.getByRole("button", { name: "Work locally" }));
  await userEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(onOpenTerminal).toHaveBeenCalledOnce();
  expect(onWorkLocally).toHaveBeenCalledOnce();
  expect(onCancel).toHaveBeenCalledOnce();

  const cancelledSetup = snapshot({
    ...runningSetup,
    phase: "cancelled",
    endedAt: "2026-10-26T12:00:08.000Z",
  });
  await screen.rerender(
    <WorktreeSetupCard
      snapshot={cancelledSetup}
      onCancel={onCancel}
      onWorkLocally={null}
      onOpenTerminal={onOpenTerminal}
    />,
  );
  await expect.element(screen.getByRole("button", { name: "Cancel" })).not.toBeInTheDocument();
  await expect
    .element(screen.getByRole("button", { name: "Work locally" }))
    .not.toBeInTheDocument();
  await expect.element(screen.getByText("Worktree setup cancelled")).toBeVisible();
});

it("renders only the last four setup-script output lines and pads failed tails to four rows", async () => {
  const runningTail = snapshot({
    setupScript: {
      name: "Bootstrap",
      command: "npm run setup",
      terminalId: "term-setup-2",
    },
    stages: [
      {
        id: "setup-script",
        status: "running",
        startedAt: "2026-10-26T12:00:01.000Z",
        endedAt: null,
        percent: null,
        detail: null,
        tail: ["line-1", "line-2", "line-3", "line-4", "line-5", "line-6"],
      },
    ],
  });

  await using screen = await render(card(runningTail));
  const preEl = screen.container.querySelector("pre");
  expect(preEl).not.toBeNull();
  if (!preEl) return;
  await expect.element(page.elementLocator(preEl)).toBeVisible();
  expect(Array.from(preEl.querySelectorAll("div")).map((row) => row.textContent)).toEqual([
    "line-3",
    "line-4",
    "line-5",
    "line-6",
  ]);
  await expect.element(screen.getByText("line-1")).not.toBeInTheDocument();
  await expect.element(screen.getByText("line-2")).not.toBeInTheDocument();

  const failedTail = snapshot({
    ...runningTail,
    phase: "failed",
    endedAt: "2026-10-26T12:00:09.000Z",
    error: "Setup script exited with code 1",
    stages: [
      {
        id: "setup-script",
        status: "failed",
        startedAt: "2026-10-26T12:00:01.000Z",
        endedAt: "2026-10-26T12:00:09.000Z",
        percent: null,
        detail: "exit 1",
        tail: ["err-1", "err-2"],
      },
    ],
  });
  await screen.rerender(card(failedTail));
  await expect.element(screen.getByText("Worktree setup failed")).toBeVisible();
  await expect.element(screen.getByText("Setup script exited with code 1")).toBeVisible();
  const failedPreEl = screen.container.querySelector("pre");
  expect(failedPreEl).not.toBeNull();
  if (!failedPreEl) return;
  expect(Array.from(failedPreEl.querySelectorAll("div")).map((row) => row.textContent)).toEqual([
    "\u00a0",
    "\u00a0",
    "err-1",
    "err-2",
  ]);
});
