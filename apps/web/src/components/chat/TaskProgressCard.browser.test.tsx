import {
  EnvironmentId,
  NodeId,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  ThreadId,
  type OrchestrationV2LaunchPhase,
  type OrchestrationV2Subagent,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { userEvent, utils } from "vite-plus/test/browser";
import { expect, it, vi } from "vite-plus/test";
import { render } from "../../../test/render";
import { TaskProgressCard } from "./TaskProgressCard";
import type { TaskPlanItem, TaskProgress, TaskProgressStatus } from "./taskProgress.logic";

const environmentId = EnvironmentId.make("env-1");
const parentThreadId = ThreadId.make("thread-1");
const parentRunId = RunId.make("run-1");
const rootNodeId = NodeId.make("root");
const at = (second: number) => DateTime.makeUnsafe(second * 1000);
const openThread = () => {};

function makeSubagent(
  id: string,
  title: string,
  status: "completed" | "running" | "failed" | "pending" | "waiting",
  driver: ProviderDriverKind = ProviderDriverKind.make("codex"),
  launchPhase?: OrchestrationV2LaunchPhase,
): OrchestrationV2Subagent {
  return {
    id: NodeId.make(`sub-${id}`),
    ...(launchPhase ? { launchPhase } : {}),
    threadId: parentThreadId,
    runId: parentRunId,
    parentNodeId: rootNodeId,
    origin: "app_owned",
    createdBy: "agent",
    driver,
    providerInstanceId: ProviderInstanceId.make(driver),
    providerThreadId: null,
    childThreadId: ThreadId.make(`child-${id}`),
    nativeTaskRef: null,
    prompt: title,
    title,
    model: "gpt-5",
    status,
    result: null,
    startedAt: at(10),
    completedAt: status === "completed" || status === "failed" ? at(20) : null,
    updatedAt: at(20),
  };
}

function buildProgress({
  status,
  previousPlan,
  phase,
  launchPhase,
  planSteps = [],
  subagents = [],
  experts = [],
}: {
  readonly status: TaskProgressStatus;
  readonly previousPlan?: true;
  readonly phase?: TaskProgress["phase"];
  readonly launchPhase?: OrchestrationV2LaunchPhase;
  readonly planSteps?: readonly TaskPlanItem[];
  readonly subagents?: TaskProgress["subagents"];
  readonly experts?: TaskProgress["experts"];
}): TaskProgress {
  return {
    status,
    ...(previousPlan ? { previousPlan: true } : {}),
    ...(phase ? { phase } : {}),
    ...(launchPhase ? { launchPhase } : {}),
    waitingForApproval: false,
    approvalDetail: null,
    activity: null,
    steps: planSteps.map((step) => ({
      id: step.id,
      text: step.title,
      status:
        step.status === "completed"
          ? "completed"
          : step.status === "in_progress"
            ? "running"
            : step.status === "failed"
              ? "failed"
              : "pending",
    })),
    plan: { steps: planSteps },
    planSteps,
    stepActivities: new Map(),
    subagents,
    experts,
  };
}

const quarterDoneSteps: readonly TaskPlanItem[] = [
  { id: "1", title: "Audit state machine", status: "completed" },
  { id: "2", title: "Implement cross-turn spinner", status: "in_progress" },
  { id: "3", title: "Verify replay", status: "pending" },
  { id: "4", title: "Summarize results", status: "pending" },
];

function waitForTaskPlanBody(container: HTMLElement): Promise<HTMLElement> {
  return vi.waitFor(() => {
    const trigger = container.querySelector<HTMLButtonElement>("[data-task-plan-header-trigger]");
    expect(trigger?.getAttribute("aria-expanded")).toBe("true");
    const body = container.querySelector<HTMLElement>("[data-task-plan-body]");
    expect(body).not.toBeNull();
    return body!;
  });
}

it("renders the active spinner arc without Previous plan for a live cross-turn 1/4 plan", async () => {
  const progress = buildProgress({
    status: "running",
    planSteps: quarterDoneSteps,
  });
  await using screen = await render(
    <TaskProgressCard
      progress={progress}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelector("[data-task-plan-spinner-arc]")).not.toBeNull();
  expect(screen.container.textContent).toContain("Implement cross-turn spinner");
  expect(screen.container.textContent).toContain("Completed 1/4");
  expect(screen.container.textContent).not.toContain("Previous plan");
  expect(screen.container.querySelector("[data-task-plan-status]")).toBeNull();
});

it("renders Previous plan without a spinner arc once a cross-turn unfinished plan stops", async () => {
  const progress = buildProgress({
    status: "completed",
    previousPlan: true,
    planSteps: quarterDoneSteps,
  });
  await using screen = await render(
    <TaskProgressCard
      progress={progress}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(screen.container.textContent).toContain("Previous plan");
  expect(screen.container.textContent).toContain("Completed 1/4");
  expect(screen.container.querySelector("[data-task-plan-status]")).toBeNull();
});

it.each(["pending", "in_progress"] as const)(
  "keeps a completed run with a %s step visibly incomplete in both views",
  async (status) => {
    const progress = buildProgress({
      status: "completed",
      planSteps: [
        { id: "1", title: "Inspect", status: "completed" },
        { id: "2", title: "Build", status },
        { id: "3", title: "Publish", status: "pending" },
      ],
    });
    await using screen = await render(
      <TaskProgressCard
        progress={progress}
        environmentId={environmentId}
        onOpenThread={openThread}
      />,
    );
    const trigger = screen.container.querySelector<HTMLButtonElement>(
      "[data-task-plan-header-trigger]",
    )!;
    const badge = screen.getByText("Incomplete", { exact: true });
    await expect.element(badge).toBeVisible();
    expect(trigger.textContent).toContain("Completed 1/3");
    expect(trigger.querySelector("[data-task-plan-spinner-arc]")).toBeNull();

    await userEvent.click(trigger);
    const body = await waitForTaskPlanBody(screen.container);
    await expect.element(badge).toBeVisible();
    expect(trigger.textContent).toContain("Completed 1/3");
    expect(body.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
    expect(body.textContent).toContain("Build");
    expect(body.textContent).toContain("Publish");
  },
);

it.each([
  ["cancelled", "pending", undefined],
  ["cancelled", "stopped", undefined],
  ["interrupted", "pending", "Interrupted"],
  ["interrupted", "stopped", "Interrupted"],
  ["interrupted", "in_progress", "Interrupted"],
  ["completed", "stopped", "Incomplete"],
] as const)("renders a %s plan with a %s step in both views", async (status, stepStatus, badge) => {
  const progress = buildProgress({
    status,
    planSteps: [
      { id: "1", title: "Inspect", status: "completed" },
      { id: "2", title: "Build", status: stepStatus },
      { id: "3", title: "Publish", status: "pending" },
    ],
  });
  await using screen = await render(
    <TaskProgressCard
      progress={progress}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  const trigger = screen.container.querySelector<HTMLButtonElement>(
    "[data-task-plan-header-trigger]",
  )!;
  expect(trigger.textContent).toContain("Build");
  if (status !== "interrupted") expect(trigger.textContent).toContain("Stopped");
  expect(trigger.querySelector("[data-task-plan-status]")?.textContent).toBe(badge);
  expect(trigger.textContent).toContain("Completed 1/3");
  expect(trigger.querySelector('[data-task-plan-icon][data-status="stopped"]')).not.toBeNull();
  expect(
    trigger.querySelector(
      '[data-status="failed"], .text-destructive, [data-task-plan-spinner-arc]',
    ),
  ).toBeNull();

  await userEvent.click(trigger);
  const body = await waitForTaskPlanBody(screen.container);
  expect(trigger.querySelector("[data-task-plan-status]")?.textContent).toBe(badge);
  const stopped = body.querySelector('[data-task-plan-step-title][data-status="stopped"]')!;
  expect(stopped.textContent).toBe("Build");
  const row = stopped.closest("[data-task-plan-step-row]")!;
  expect(row.querySelector("[data-task-plan-step-meta]")?.textContent).toBe("Stopped");
  expect(row.querySelector('[data-task-plan-icon][data-status="stopped"] rect')).not.toBeNull();
  expect(
    body.querySelector('[data-task-plan-step-title][data-status="pending"]')?.textContent,
  ).toBe("Publish");
  expect(
    screen.container.querySelector(
      '[data-status="failed"], .text-destructive, [data-task-plan-spinner-arc]',
    ),
  ).toBeNull();
});

it("keeps an explicit failure red when the run also stops", async () => {
  const progress = buildProgress({
    status: "cancelled",
    planSteps: [
      { id: "1", title: "Audit", status: "stopped" },
      { id: "2", title: "Build", status: "failed" },
      { id: "3", title: "Ship", status: "pending" },
    ],
  });
  await using screen = await render(
    <TaskProgressCard
      progress={progress}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  const trigger = screen.container.querySelector<HTMLButtonElement>(
    "[data-task-plan-header-trigger]",
  )!;
  const card = screen.container.querySelector<HTMLElement>("[data-task-plan-card]")!;
  card.style.setProperty("--task-plan-muted", "rgb(100, 110, 120)");
  card.style.setProperty("--task-plan-title-failed", "rgb(200, 30, 40)");
  card.style.setProperty("--task-plan-failed-stroke", "rgb(210, 40, 50)");
  expect(trigger.textContent).toContain("Build");
  expect(trigger.querySelector('[data-task-plan-icon][data-status="failed"]')).not.toBeNull();
  expect(trigger.querySelector(".text-destructive")?.textContent).toBe("Failed");
  await userEvent.click(trigger);
  const body = await waitForTaskPlanBody(screen.container);
  expect(body.querySelector(".text-destructive")?.textContent).toBe("Failed");
  const failedTitle = body.querySelector('[data-task-plan-step-title][data-status="failed"]')!;
  const stoppedTitle = body.querySelector('[data-task-plan-step-title][data-status="stopped"]')!;
  const failedIcon = body.querySelector('[data-task-plan-icon][data-status="failed"] circle')!;
  const stoppedIcon = body.querySelector('[data-task-plan-icon][data-status="stopped"] circle')!;
  expect(getComputedStyle(failedTitle).color).toBe("rgb(200, 30, 40)");
  expect(getComputedStyle(failedIcon).stroke).toBe("rgb(210, 40, 50)");
  expect(getComputedStyle(stoppedTitle).color).toBe("rgb(100, 110, 120)");
  expect(getComputedStyle(stoppedIcon).stroke).toBe("rgb(100, 110, 120)");
  expect(
    body.querySelector('[data-task-plan-step-title][data-status="pending"]')?.textContent,
  ).toBe("Ship");
  expect(stoppedTitle.textContent).toBe("Audit");
  expect(body.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
});

it("renders failed steps distinctly without a spinner arc or Not started label", async () => {
  const failedSteps: readonly TaskPlanItem[] = [
    { id: "1", title: "Audit logs", status: "completed" },
    { id: "2", title: "Apply hotfix", status: "failed" },
    { id: "3", title: "Verify deployment", status: "pending" },
  ];
  const progress = buildProgress({
    status: "completed",
    planSteps: failedSteps,
  });
  await using screen = await render(
    <TaskProgressCard
      progress={progress}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(
    screen.container.querySelector('[data-task-plan-icon][data-status="failed"]'),
  ).not.toBeNull();
  expect(screen.container.textContent).toContain("Apply hotfix");
  expect(screen.container.textContent).toContain("Failed");

  const trigger = screen.container.querySelector<HTMLButtonElement>(
    "[data-task-plan-header-trigger]",
  );
  expect(trigger).not.toBeNull();
  await userEvent.click(trigger!);
  const body = await waitForTaskPlanBody(screen.container);

  const failedTitle = body.querySelector('[data-task-plan-step-title][data-status="failed"]');
  expect(failedTitle?.textContent).toBe("Apply hotfix");
  const failedRow = failedTitle?.closest("[data-task-plan-step-row]");
  expect(failedRow?.textContent).toContain("Failed");
  expect(failedRow?.textContent).not.toContain("Not started");
  expect(failedRow?.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
});

it("does not show a failed step as actively running during a live turn", async () => {
  const progress = buildProgress({
    status: "running",
    planSteps: [
      { id: "1", title: "Inspect", status: "completed" },
      { id: "2", title: "Build release", status: "failed" },
    ],
  });
  await using screen = await render(
    <TaskProgressCard
      progress={progress}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(
    screen.container.querySelector('[data-task-plan-icon][data-status="failed"]'),
  ).not.toBeNull();
  expect(screen.container.textContent).toContain("Build release");
  expect(screen.container.textContent).toContain("Failed");
});

it("folds completed-only delegated tasks until expanded and unmounts them when collapsed again", async () => {
  const onOpenThread = vi.fn();
  const progress = buildProgress({
    status: "completed",
    subagents: [
      makeSubagent("audit", "Audit auth flow", "completed", ProviderDriverKind.make("antigravity")),
      makeSubagent("docs", "Check release notes", "completed", ProviderDriverKind.make("codex")),
    ],
  });
  await using screen = await render(
    <TaskProgressCard
      progress={progress}
      environmentId={environmentId}
      onOpenThread={onOpenThread}
    />,
  );

  await screen.getByRole("button", { name: /Task progress/ }).click();
  const body = await waitForTaskPlanBody(screen.container);
  const withinBody = utils.getElementLocatorSelectors(body);

  const summary = withinBody.getByText("Completed delegated tasks · 2");
  await expect.element(summary).toBeVisible();
  expect(body.textContent).not.toContain("Delegated tasks");
  expect(body.querySelector("ul")).toBeNull();
  expect(body.textContent).not.toContain("Audit auth flow");
  expect(body.textContent).not.toContain("Check release notes");

  await userEvent.click(summary);

  const auditButton = withinBody.getByRole("button", { name: "Audit auth flow" });
  const docsButton = withinBody.getByRole("button", { name: "Check release notes" });
  await expect.element(auditButton).toBeVisible();
  await expect.element(docsButton).toBeVisible();
  expect(
    auditButton
      .element()
      .closest("li")
      ?.querySelector('[data-thread-relationship-icon="antigravity"]'),
  ).not.toBeNull();
  expect(
    docsButton.element().closest("li")?.querySelector('[data-thread-relationship-icon="codex"]'),
  ).not.toBeNull();
  expect(body.querySelectorAll("ul")).toHaveLength(1);

  await userEvent.click(auditButton);
  expect(onOpenThread).toHaveBeenCalledTimes(1);
  expect(onOpenThread).toHaveBeenCalledWith(ThreadId.make("child-audit"), environmentId);

  await userEvent.click(summary);

  await expect.element(auditButton).not.toBeInTheDocument();
  await expect.element(docsButton).not.toBeInTheDocument();
  expect(body.querySelector("ul")).toBeNull();
  expect(body.textContent).not.toContain("Audit auth flow");
  expect(body.textContent).not.toContain("Check release notes");
});

it("keeps active delegations visible, folds completed ones beside Attempts, and preserves expert Task order", async () => {
  const progress = buildProgress({
    status: "running",
    subagents: [
      makeSubagent("running", "Inspect live worker", "running"),
      makeSubagent("done", "Audit finished module", "completed"),
      makeSubagent("failed", "Retried build check", "failed"),
    ],
    experts: [
      {
        id: "exp-1",
        title: "Review changes",
        status: "completed",
        activity: "Checked schema",
      },
      {
        id: "exp-2",
        title: "Review changes",
        status: "running",
        activity: "Checking auth",
      },
      {
        id: "exp-3",
        title: "Review changes",
        status: "completed",
        activity: "Checked tests",
      },
    ],
  });
  await using screen = await render(
    <TaskProgressCard
      progress={progress}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );

  await screen.getByRole("button", { name: /Task progress/ }).click();
  const body = await waitForTaskPlanBody(screen.container);
  const withinBody = utils.getElementLocatorSelectors(body);

  await expect.element(withinBody.getByText("Delegated tasks")).toBeVisible();
  const completedSummary = withinBody.getByText("Completed delegated tasks · 3");
  const attemptsSummary = withinBody.getByText("Attempts · 1");
  await expect.element(completedSummary).toBeVisible();
  await expect.element(attemptsSummary).toBeVisible();

  const completedSection = completedSummary.element().closest("details")!;
  const attemptsSection = attemptsSummary.element().closest("details")!;
  expect(completedSection).not.toBe(attemptsSection);
  expect(completedSection.parentElement).toBe(attemptsSection.parentElement);
  expect(completedSection.querySelector("ul")).toBeNull();
  await expect
    .element(withinBody.getByRole("button", { name: "Inspect live worker" }))
    .toBeVisible();
  await expect.element(withinBody.getByText("Task 2 · Checking auth")).toBeVisible();
  expect(body.textContent).not.toContain("Audit finished module");
  expect(body.textContent).not.toContain("Task 1");
  expect(body.textContent).not.toContain("Task 3");

  await userEvent.click(completedSummary);
  const withinCompleted = utils.getElementLocatorSelectors(completedSection);
  await expect
    .element(withinCompleted.getByRole("button", { name: "Audit finished module" }))
    .toBeVisible();
  await expect.element(withinCompleted.getByText("Task 1 · Checked schema")).toBeVisible();
  await expect.element(withinCompleted.getByText("Task 3 · Checked tests")).toBeVisible();
  expect(completedSection.textContent).not.toContain("Task 2");
  await expect.element(withinBody.getByText("Task 2 · Checking auth")).toBeVisible();
});

it("updates plan progress live and closes out to 3/3 with zero ghost spinner arcs or pending dots", async () => {
  const stepOneDone: readonly TaskPlanItem[] = [
    { id: "1", title: "Inspect module", status: "completed" },
    { id: "2", title: "Patch handler", status: "in_progress" },
    { id: "3", title: "Report results", status: "pending" },
  ];
  const stepTwoDone: readonly TaskPlanItem[] = [
    { id: "1", title: "Inspect module", status: "completed" },
    { id: "2", title: "Patch handler", status: "completed" },
    { id: "3", title: "Report results", status: "in_progress" },
  ];
  const allClosed: readonly TaskPlanItem[] = [
    { id: "1", title: "Inspect module", status: "completed" },
    { id: "2", title: "Patch handler", status: "completed" },
    { id: "3", title: "Report results", status: "completed" },
  ];
  await using screen = await render(
    <TaskProgressCard
      progress={buildProgress({ status: "running", planSteps: stepOneDone })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelectorAll("[data-task-plan-spinner-arc]")).toHaveLength(1);
  expect(screen.container.textContent).toContain("Patch handler");
  expect(screen.container.textContent).toContain("Completed 1/3");

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({ status: "running", planSteps: stepTwoDone })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelectorAll("[data-task-plan-spinner-arc]")).toHaveLength(1);
  expect(screen.container.textContent).toContain("Report results");
  expect(screen.container.textContent).toContain("Completed 2/3");

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({ status: "completed", planSteps: allClosed })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(screen.container.querySelector("[data-task-plan-icon]")).toBeNull();
  expect(screen.container.textContent).toContain("Completed 3/3");
  expect(screen.container.textContent).not.toContain("Previous plan");
  expect(screen.container.querySelector("[data-task-plan-status]")).toBeNull();

  const trigger = screen.container.querySelector<HTMLButtonElement>(
    "[data-task-plan-header-trigger]",
  )!;
  await userEvent.click(trigger);
  const body = await waitForTaskPlanBody(screen.container);
  const withinBody = utils.getElementLocatorSelectors(body);
  const completedSummary = withinBody.getByText("Completed steps · 3");
  await expect.element(completedSummary).toBeVisible();
  await userEvent.click(completedSummary);
  await expect.element(withinBody.getByText("Inspect module")).toBeVisible();
  expect(body.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(body.querySelector('[data-task-plan-icon][data-status="pending"]')).toBeNull();
  expect(body.querySelectorAll('[data-task-plan-icon][data-status="completed"]')).toHaveLength(3);
});

it("renders zero ghost spinner arcs across expanded previousPlan and interrupted runs", async () => {
  await using screen = await render(
    <TaskProgressCard
      progress={buildProgress({
        status: "completed",
        previousPlan: true,
        planSteps: quarterDoneSteps,
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  const trigger = screen.container.querySelector<HTMLButtonElement>(
    "[data-task-plan-header-trigger]",
  )!;
  await userEvent.click(trigger);
  const body = await waitForTaskPlanBody(screen.container);

  expect(screen.container.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(
    screen.container.querySelector('[data-task-plan-icon][data-status="in_progress"]'),
  ).toBeNull();
  const pendingStepRow = body
    .querySelector('[data-task-plan-step-title][data-status="pending"]')
    ?.closest("[data-task-plan-step-row]");
  expect(pendingStepRow?.textContent).toContain("Implement cross-turn spinner");
  expect(pendingStepRow?.textContent).toContain("Idle");
  expect(pendingStepRow?.textContent).not.toContain("Running");

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({
        status: "interrupted",
        planSteps: quarterDoneSteps,
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(screen.container.querySelector('[data-status="failed"]')).toBeNull();
  const stoppedRow = screen.container
    .querySelector('[data-task-plan-step-title][data-status="stopped"]')
    ?.closest("[data-task-plan-step-row]");
  expect(stoppedRow?.textContent).toContain("Implement cross-turn spinner");
  expect(stoppedRow?.textContent).toContain("Stopped");
});

it("clears ghost waiting spinner and active subagent dot once delegated children settle", async () => {
  const settledSubagent: OrchestrationV2Subagent = {
    ...makeSubagent("settled", "Audit worker", "completed"),
    status: "waiting",
    completedAt: at(25),
  };
  await using screen = await render(
    <TaskProgressCard
      progress={buildProgress({
        status: "waiting",
        planSteps: [{ id: "1", title: "Coordinate workers", status: "in_progress" }],
        subagents: [settledSubagent],
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(screen.container.textContent).not.toContain("Waiting");
  expect(screen.container.querySelector("[data-task-plan-status]")).toBeNull();

  const trigger = screen.container.querySelector<HTMLButtonElement>(
    "[data-task-plan-header-trigger]",
  )!;
  await userEvent.click(trigger);

  const body = await waitForTaskPlanBody(screen.container);
  const withinBody = utils.getElementLocatorSelectors(body);
  expect(body.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(body.textContent).not.toContain("Delegated tasks");
  const completedSummary = withinBody.getByText("Completed delegated tasks · 1");
  await expect.element(completedSummary).toBeVisible();

  await userEvent.click(completedSummary);
  const workerButton = withinBody.getByRole("button", { name: "Audit worker" });
  await expect.element(workerButton).toBeVisible();
  const workerRow = workerButton.element().closest("li");
  expect(workerRow?.textContent).toContain("Done");
  expect(workerRow?.textContent).not.toContain("Waiting");
  const icon = workerRow?.querySelector('[data-thread-relationship-icon="codex"]');
  expect(icon?.querySelector(".bg-success")).not.toBeNull();
  expect(icon?.querySelector(".bg-info")).toBeNull();
});

it("hides empty progress cards and transitions a child thread card from phase to live plan to closeout", async () => {
  await using screen = await render(
    <TaskProgressCard
      progress={buildProgress({ status: "completed" })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelector('[data-testid="task-progress"]')).toBeNull();

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({ status: "running", phase: "reasoning" })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.textContent).toContain("Thinking");
  expect(screen.container.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(screen.container.querySelector("[data-task-plan-icon]")).toBeNull();

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({
        status: "running",
        planSteps: [
          { id: "1", title: "Scan child module", status: "in_progress" },
          { id: "2", title: "Report child findings", status: "pending" },
        ],
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.textContent).toContain("Scan child module");
  expect(screen.container.textContent).toContain("Completed 0/2");
  expect(screen.container.querySelectorAll("[data-task-plan-spinner-arc]")).toHaveLength(1);

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({
        status: "completed",
        planSteps: [
          { id: "1", title: "Scan child module", status: "completed" },
          { id: "2", title: "Report child findings", status: "completed" },
        ],
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.textContent).toContain("Completed 2/2");
  expect(screen.container.querySelector("[data-task-plan-spinner-arc]")).toBeNull();
  expect(screen.container.querySelector("[data-task-plan-icon]")).toBeNull();
});

it("aggregates Completed X/Y in header for subagent-only cards and renders DelegatedTasksSection once", async () => {
  const initial = buildProgress({
    status: "running",
    subagents: [
      makeSubagent("a", "Audit auth", "completed"),
      makeSubagent("b", "Audit routing", "running"),
      makeSubagent("c", "Audit storage", "pending"),
    ],
  });
  await using screen = await render(
    <TaskProgressCard progress={initial} environmentId={environmentId} onOpenThread={openThread} />,
  );
  const trigger = screen.container.querySelector<HTMLButtonElement>(
    "[data-task-plan-header-trigger]",
  )!;
  expect(trigger.querySelector("[data-delegated-progress-count]")?.textContent).toContain(
    "Completed 1/3",
  );

  await userEvent.click(trigger);
  const body = await waitForTaskPlanBody(screen.container);
  expect(body.querySelectorAll("[data-delegated-tasks-section]")).toHaveLength(1);
  expect(body.querySelectorAll("[data-task-plan-list]")).toHaveLength(0);
  expect(trigger.textContent).toContain("Task progress");
  expect(trigger.textContent).toContain("Completed 1/3");

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({
        status: "completed",
        subagents: [
          makeSubagent("a", "Audit auth", "completed"),
          makeSubagent("b", "Audit routing", "completed"),
          makeSubagent("c", "Audit storage", "completed"),
        ],
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(trigger.querySelector("[data-delegated-progress-count]")?.textContent).toContain(
    "Completed 3/3",
  );
  expect(body.querySelectorAll("[data-delegated-tasks-section]")).toHaveLength(1);
  expect(body.querySelectorAll("[data-task-plan-list]")).toHaveLength(0);
});

it("renders distinct queued, rate-limited, and starting launchPhase states on runs and subagents", async () => {
  await using screen = await render(
    <TaskProgressCard
      progress={buildProgress({
        status: "queued",
        launchPhase: "queued_for_slot",
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  const queuedBadge = screen.container.querySelector('[data-launch-phase="queued_for_slot"]');
  expect(queuedBadge?.textContent).toBe("Queued for slot");
  expect(screen.container.textContent).toContain("Waiting for an available slot");

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({
        status: "waiting",
        launchPhase: "rate_limited_backoff",
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelector('[data-launch-phase="queued_for_slot"]')).toBeNull();
  const rateBadge = screen.container.querySelector('[data-launch-phase="rate_limited_backoff"]');
  expect(rateBadge?.textContent).toBe("Rate limited");
  expect(screen.container.textContent).toContain("Waiting for rate limit backoff");

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({
        status: "starting",
        launchPhase: "starting",
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  const startBadge = screen.container.querySelector('[data-launch-phase="starting"]');
  expect(startBadge?.textContent).toBe("Starting");
  expect(screen.container.textContent).toContain("Starting agent session");

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({
        status: "running",
        subagents: [
          makeSubagent(
            "q",
            "Worker queued",
            "pending",
            ProviderDriverKind.make("codex"),
            "queued_for_slot",
          ),
          makeSubagent(
            "r",
            "Worker backed off",
            "waiting",
            ProviderDriverKind.make("codex"),
            "rate_limited_backoff",
          ),
          makeSubagent(
            "s",
            "Worker starting",
            "pending",
            ProviderDriverKind.make("codex"),
            "starting",
          ),
          makeSubagent("d", "Worker done", "completed"),
        ],
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  const trigger = screen.container.querySelector<HTMLButtonElement>(
    "[data-task-plan-header-trigger]",
  )!;
  expect(trigger.querySelector("[data-delegated-progress-count]")?.textContent).toContain(
    "Completed 1/4",
  );
  await userEvent.click(trigger);
  const body = await waitForTaskPlanBody(screen.container);
  const withinBody = utils.getElementLocatorSelectors(body);
  expect(body.querySelectorAll("[data-delegated-tasks-section]")).toHaveLength(1);
  expect(body.querySelectorAll("[data-task-plan-list]")).toHaveLength(0);

  const queuedRow = withinBody
    .getByRole("button", { name: "Worker queued" })
    .element()
    .closest("li");
  expect(queuedRow?.querySelector('[data-launch-phase="queued_for_slot"]')?.textContent).toBe(
    "Queued for slot",
  );
  expect(queuedRow?.textContent).toContain("Waiting for an available slot");

  const rateRow = withinBody
    .getByRole("button", { name: "Worker backed off" })
    .element()
    .closest("li");
  expect(rateRow?.querySelector('[data-launch-phase="rate_limited_backoff"]')?.textContent).toBe(
    "Rate limited",
  );
  expect(rateRow?.textContent).toContain("Waiting for rate limit backoff");

  const startingRow = withinBody
    .getByRole("button", { name: "Worker starting" })
    .element()
    .closest("li");
  expect(startingRow?.querySelector('[data-launch-phase="starting"]')?.textContent).toBe(
    "Starting",
  );
  expect(startingRow?.textContent).toContain("Starting agent session");

  await screen.rerender(
    <TaskProgressCard
      progress={buildProgress({
        status: "completed",
        subagents: [
          makeSubagent("q", "Worker queued", "completed"),
          makeSubagent("r", "Worker backed off", "completed"),
          makeSubagent("s", "Worker starting", "completed"),
          makeSubagent("d", "Worker done", "completed"),
        ],
      })}
      environmentId={environmentId}
      onOpenThread={openThread}
    />,
  );
  expect(screen.container.querySelector("[data-launch-phase]")).toBeNull();
  expect(trigger.querySelector("[data-delegated-progress-count]")?.textContent).toContain(
    "Completed 4/4",
  );
});
