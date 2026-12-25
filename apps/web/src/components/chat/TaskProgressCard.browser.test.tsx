import {
  EnvironmentId,
  NodeId,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  ThreadId,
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
  status: "completed" | "running" | "failed",
  driver: ProviderDriverKind = ProviderDriverKind.make("codex"),
): OrchestrationV2Subagent {
  return {
    id: NodeId.make(`sub-${id}`),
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
    completedAt: status === "running" ? null : at(20),
    updatedAt: at(20),
  };
}

function buildProgress({
  status,
  previousPlan,
  planSteps = [],
  subagents = [],
  experts = [],
}: {
  readonly status: TaskProgressStatus;
  readonly previousPlan?: true;
  readonly planSteps?: readonly TaskPlanItem[];
  readonly subagents?: TaskProgress["subagents"];
  readonly experts?: TaskProgress["experts"];
}): TaskProgress {
  return {
    status,
    ...(previousPlan ? { previousPlan: true } : {}),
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

  const failedTitle = screen.container.querySelector(
    '[data-task-plan-step-title][data-status="failed"]',
  );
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
  const body = screen.container.querySelector<HTMLElement>("[data-task-plan-body]")!;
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
  const body = screen.container.querySelector<HTMLElement>("[data-task-plan-body]")!;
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
