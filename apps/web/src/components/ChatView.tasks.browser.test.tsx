import { createMemoryHistory } from "@tanstack/react-router";
import {
  NodeId,
  ORCHESTRATION_V2_WS_METHODS,
  PlanId,
  ProviderDriverKind,
  TurnItemId,
  type OrchestrationV2PlanArtifact,
  type OrchestrationV2Subagent,
} from "@coop-code/contracts";
import { DEFAULT_CLIENT_SETTINGS } from "@coop-code/contracts/settings";
import type * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import { AppRoot } from "~/AppRoot";
// The route loads ChatView lazily, and its first transform (React Compiler over ~4k lines)
// takes 6-11s; importing it here keeps that out of the test's timeout.
import "~/components/ChatView";
import { TaskProgressCard } from "~/components/chat/TaskProgressCard";
import type { Activity } from "~/components/chat/taskProgress.logic";
import { __setClientSettingsForTests, persistClientSettingsPatch } from "~/hooks/useSettings";
import { getRouter } from "~/router";
import {
  ENVIRONMENT_ID,
  answerRpc,
  assistantItem,
  emitThreadEvent,
  installFakeEnvironment,
  isThreadSubscribed,
  runningRun,
  threadWithHistory,
  type FakeDriver,
} from "../../test/fakeEnvironment";
import { act, render } from "../../test/render";

vi.mock("~/components/sidebar/threadSidebarFusion.storage", { spy: true });

// The socket is the only fake layer; see test/appScenarios.renders.tsx.
vi.mock("../../../../packages/client-runtime/src/connection/driver.ts", async (importOriginal) => {
  const [actual, { fakeDriver }, Layer] = await Promise.all([
    importOriginal<{ readonly ConnectionDriver: Context.Key<unknown, FakeDriver> }>(),
    import("../../test/fakeEnvironment"),
    import("effect/Layer"),
  ]);
  return { ...actual, layer: Layer.succeed(actual.ConnectionDriver, fakeDriver) };
});

vi.mock(import("~/rpc/requestLatencyState"), async (original) => ({
  ...(await original()),
  trackRpcRequestSent: () => {},
}));

it("projects live task progress into the parent and opens the child's own checklist", async () => {
  const parent = threadWithHistory("progress-parent", 1);
  const child = threadWithHistory("progress-child", 1);
  const parentRun = runningRun(parent.id, parent.runs[0]!.id, 1, parent.runs[0]!.userMessageId);
  const childRun = runningRun(child.id, child.runs[0]!.id, 1, child.runs[0]!.userMessageId);
  const startedAt = parentRun.requestedAt;
  const nodeId = NodeId.make("progress-root");
  const childAgent: OrchestrationV2Subagent = {
    id: NodeId.make("progress-child-agent"),
    threadId: parent.id,
    runId: parentRun.id,
    parentNodeId: nodeId,
    origin: "app_owned",
    createdBy: "agent",
    driver: ProviderDriverKind.make("codex"),
    providerInstanceId: parentRun.providerInstanceId,
    providerThreadId: null,
    childThreadId: child.id,
    nativeTaskRef: null,
    prompt: "Inspect dependencies",
    title: "Dependency audit",
    model: null,
    status: "running",
    result: null,
    startedAt,
    completedAt: null,
    updatedAt: startedAt,
  };
  using _environment = installFakeEnvironment([
    { ...parent, runs: [{ ...parentRun, rootNodeId: nodeId }] },
    { ...child, runs: [childRun] },
  ]);
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
  });
  const router = getRouter(
    createMemoryHistory({ initialEntries: [`/${ENVIRONMENT_ID}/${parent.id}`] }),
  );
  await router.load();
  await using _app = await render(<AppRoot router={router} />, {
    // AppRoot brings its own router.
    router: false,
  });
  const card = page.getByTestId("task-progress");
  await vi.waitFor(() => expect(isThreadSubscribed(parent.id)).toBe(true));
  await expect.element(card).not.toBeInTheDocument();
  await emitThreadEvent(parent.id, {
    type: "turn-item.updated",
    payload: {
      ...assistantItem(parent.id, parentRun.id, "progress-search", 6, ""),
      type: "web_search",
      patterns: ["workspace dependency policy"],
    },
  });
  await expect.element(card.getByText(/Web search.*workspace dependency policy/)).toBeVisible();
  const command = {
    ...assistantItem(parent.id, parentRun.id, "progress-command", 8, ""),
    type: "command_execution" as const,
    input: "vp test run",
    status: "running" as const,
    completedAt: null,
  };
  await emitThreadEvent(parent.id, { type: "turn-item.updated", payload: command });
  await expect.element(card.getByText(/Running .*vp test run/)).toBeVisible();
  const otherCommand = {
    ...command,
    id: TurnItemId.make("progress-other-command"),
    ordinal: command.ordinal + 1,
    input: "pnpm lint",
    status: "completed" as const,
    exitCode: 1,
    completedAt: startedAt,
  };
  await emitThreadEvent(parent.id, { type: "turn-item.updated", payload: otherCommand });
  await expect.element(card.getByText(/Running .*vp test run/)).toBeVisible();
  const planNode = NodeId.make("progress-plan-node");
  const readNode = NodeId.make("progress-read-node");
  const editNode = NodeId.make("progress-edit-node");
  for (const [id, kind] of [
    [planNode, "todo_list"],
    [readNode, "tool_call"],
    [editNode, "tool_call"],
  ] as const) {
    await emitThreadEvent(parent.id, {
      type: "node.updated",
      payload: {
        id,
        threadId: parent.id,
        runId: parentRun.id,
        parentNodeId: nodeId,
        rootNodeId: nodeId,
        kind,
        status: "completed",
        countsForRun: false,
        providerThreadId: null,
        providerTurnId: null,
        nativeItemRef: null,
        runtimeRequestId: null,
        checkpointScopeId: null,
        startedAt,
        completedAt: startedAt,
      },
    });
  }
  const parentPlan: OrchestrationV2PlanArtifact = {
    id: PlanId.make("progress-parent-plan"),
    kind: "todo_list",
    threadId: parent.id,
    runId: parentRun.id,
    nodeId: planNode,
    status: "active",
    steps: [
      {
        id: "inspect",
        text: "Inspect workspace",
        status: "running",
        durationAnchorAt: DateTime.formatIso(startedAt),
      },
      { id: "check", text: "Run verification", status: "pending" },
    ],
  };
  await emitThreadEvent(parent.id, { type: "plan.updated", payload: parentPlan });
  await emitThreadEvent(parent.id, {
    type: "turn-item.updated",
    payload: {
      ...assistantItem(parent.id, parentRun.id, "progress-todo", 10, ""),
      nodeId: planNode,
      type: "todo_list",
      planId: parentPlan.id,
      steps: parentPlan.steps,
    },
  });
  await emitThreadEvent(parent.id, { type: "subagent.updated", payload: childAgent });
  for (const [ordinal, title] of [
    "Compare dependency sources",
    "Review license changes",
  ].entries()) {
    await emitThreadEvent(parent.id, {
      type: "turn-item.updated",
      payload: {
        ...assistantItem(parent.id, parentRun.id, `progress-expert-${ordinal}`, 14 + ordinal, ""),
        type: "dynamic_tool",
        toolName: "expert_api_activity",
        title: "API delegation",
        expertTitle: title,
        expertModel: "example-model",
        input: "reasoning_delta",
        output: "private fixture reasoning",
      },
    });
  }
  await emitThreadEvent(parent.id, {
    type: "subagent.updated",
    payload: {
      ...childAgent,
      id: NodeId.make("progress-second-agent"),
      childThreadId: null,
      title: "Documentation review",
      status: "waiting",
      progress: "Waiting for reference material",
    },
  });
  const trigger = card.getByRole("button", { name: /Task progress/ });
  await expect.element(trigger.getByText("Inspect workspace", { exact: true })).toBeVisible();
  await vi.waitFor(() => expect(trigger.element().textContent).toContain("Completed 0/2"));
  const verification = {
    ...command,
    id: TurnItemId.make("progress-verify"),
    ordinal: 11,
    nodeId: planNode,
    parentItemId: TurnItemId.make("progress-todo"),
    status: "completed" as const,
    exitCode: 0,
    startedAt: DateTime.add(startedAt, { milliseconds: 100 }),
    completedAt: DateTime.add(startedAt, { milliseconds: 500 }),
    updatedAt: DateTime.add(startedAt, { milliseconds: 500 }),
  };
  await emitThreadEvent(parent.id, {
    type: "turn-item.updated",
    payload: { ...verification, output: "Verified all dependencies" },
  });
  const read = {
    ...assistantItem(parent.id, parentRun.id, "progress-read", 12, ""),
    nodeId: readNode,
    type: "dynamic_tool" as const,
    toolName: "Read",
    input: { path: "lockfile", privateContext: "private fixture argument" },
    outputOmitted: true,
    startedAt: DateTime.add(startedAt, { seconds: 1 }),
    updatedAt: DateTime.add(startedAt, { seconds: 1 }),
    completedAt: DateTime.add(startedAt, { seconds: 1 }),
  };
  await emitThreadEvent(parent.id, { type: "turn-item.updated", payload: read });
  const edit = {
    ...assistantItem(parent.id, parentRun.id, "progress-edit", 13, ""),
    nodeId: editNode,
    type: "file_change" as const,
    fileName: "dependencies.ts",
    startedAt: DateTime.add(startedAt, { seconds: 2 }),
    updatedAt: DateTime.add(startedAt, { seconds: 3 }),
    completedAt: DateTime.add(startedAt, { seconds: 3 }),
    additions: 1,
  };
  await emitThreadEvent(parent.id, { type: "turn-item.updated", payload: edit });
  const reads: TurnItemId[] = [];
  const syntheticCredential = "glpat-" + "x".repeat(20);
  using _detail = answerRpc(
    ORCHESTRATION_V2_WS_METHODS.getTurnItem,
    (input: { itemId: TurnItemId }) => {
      reads.push(input.itemId);
      if (input.itemId === verification.id) {
        return Effect.succeed({
          item: { ...verification, output: `Verified all dependencies\n${syntheticCredential}` },
        });
      }
      return Effect.succeed({
        item:
          input.itemId === read.id
            ? {
                ...read,
                outputOmitted: false,
                output: [
                  { type: "inputText", text: "3 pinned dependencies" },
                  { type: "inputImage", imageUrl: "private fixture metadata" },
                ],
              }
            : { ...edit, diffStr: "+export const dependencyCount = 3;" },
      });
    },
  );
  await expect.element(trigger).toHaveAttribute("aria-expanded", "false");
  await trigger.click();
  await expect.element(trigger.getByText("Task progress", { exact: true })).toBeVisible();
  await vi.waitFor(() => expect(isThreadSubscribed(child.id)).toBe(true));
  await emitThreadEvent(child.id, {
    type: "turn-item.updated",
    payload: {
      ...assistantItem(child.id, childRun.id, "child-read", 5, ""),
      type: "file_search",
      status: "running",
      pattern: "child-package.json",
    },
  });
  await expect.element(card.getByText(/child-package.json/)).toBeVisible();
  await expect.element(trigger.getByText("Inspect workspace")).not.toBeInTheDocument();
  await expect.element(card.getByText("Run verification", { exact: true })).toBeVisible();
  await expect
    .element(card.getByRole("button", { name: "Load earlier activity" }))
    .not.toBeInTheDocument();
  const step = card.getByRole("button", { name: /Inspect workspace.*Running/ });
  await card.getByText("Completed delegated tasks · 2", { exact: true }).click();
  for (const title of ["Compare dependency sources", "Review license changes"]) {
    const expert = card.getByRole("listitem").filter({ hasText: title });
    await vi.waitFor(() => expect(expert.element().textContent).toContain("example-model"));
  }
  await expect.element(card.getByText(/Task [12]/)).not.toBeInTheDocument();
  await expect.element(step).toHaveAttribute("aria-expanded", "false");
  await expect.element(card.getByText("Done · Changed dependencies.ts")).toBeVisible();
  expect(reads).toEqual([]);
  await step.click();
  await expect.element(card.getByText("+export const dependencyCount = 3;")).toBeVisible();
  expect(reads).toEqual([edit.id]);
  await card.getByRole("button", { name: "Previous activity" }).click();
  await expect.element(card.getByText("3 pinned dependencies")).toBeVisible();
  expect(reads).toEqual([edit.id, read.id]);
  await expect.element(card.getByText(/private fixture/)).not.toBeInTheDocument();
  await card.getByRole("button", { name: "Previous activity" }).click();
  await expect.element(card.getByText("Verified all dependencies")).toBeVisible();
  await emitThreadEvent(parent.id, {
    type: "turn-item.updated",
    payload: {
      ...verification,
      updatedAt: DateTime.add(startedAt, { seconds: 4 }),
      outputOmitted: true,
    },
  });
  await expect.element(card.getByText("Sensitive output hidden")).toBeVisible();
  await expect.element(card.getByText(new RegExp(syntheticCredential))).not.toBeInTheDocument();
  await act(() =>
    persistClientSettingsPatch({ toolCallVisibility: "hideAll" }, () => Promise.resolve()),
  );
  await expect.element(card.getByText("Sensitive output hidden")).not.toBeInTheDocument();
  await expect.element(step).not.toBeInTheDocument();
  await expect.element(card.getByText("Inspect workspace", { exact: true }).last()).toBeVisible();
  expect(reads).toEqual([edit.id, read.id, verification.id]);
  await expect.element(card.getByText("Waiting for reference material")).toBeVisible();
  const childButton = card.getByRole("button", { name: "Dependency audit" });
  await expect.element(childButton).toBeVisible();
  await vi.waitFor(() => expect(isThreadSubscribed(child.id)).toBe(true));
  await emitThreadEvent(child.id, {
    type: "plan.updated",
    payload: {
      ...parentPlan,
      id: PlanId.make("progress-child-plan"),
      threadId: child.id,
      runId: childRun.id,
      steps: [{ id: "deps", text: "Compare dependency versions", status: "running" }],
    },
  });
  await expect.element(card.getByText("Compare dependency versions")).toBeVisible();
  await emitThreadEvent(parent.id, {
    type: "subagent.updated",
    payload: {
      ...childAgent,
      connectionRetry: { attempt: 3, maxAttempts: null, retryDelayMs: 12000 },
    },
  });
  await expect.element(card.getByText("Connection interrupted. Retry 3 in 12s.")).toBeVisible();
  await emitThreadEvent(parent.id, { type: "subagent.updated", payload: childAgent });
  await expect.element(card.getByText("Compare dependency versions")).toBeVisible();
  await childButton.click();
  await expect
    .element(card.getByRole("button", { name: /Task progress.*Compare dependency versions/ }))
    .toBeVisible();
  await expect.element(card.getByText(/vp test run/)).not.toBeInTheDocument();
  await expect.element(card.getByText("Run verification", { exact: true })).not.toBeInTheDocument();
  await emitThreadEvent(child.id, {
    type: "run.updated",
    payload: {
      ...childRun,
      status: "interrupted",
      completedAt: startedAt,
    },
  });
  const interrupted = card.getByRole("button", {
    name: /Compare dependency versions.*Interrupted/,
  });
  await expect.element(interrupted.getByText("Interrupted", { exact: true })).toBeVisible();
  await interrupted.click();
  await expect.element(card.getByRole("listitem").getByText("Stopped")).toBeVisible();
});

it("shows a short recorded step result before opening the command", async () => {
  const thread = threadWithHistory("result-summary", 1);
  const command = {
    ...assistantItem(thread.id, thread.runs[0]!.id, "test-command", 2, ""),
    type: "command_execution" as const,
    input: "vp test filters",
    output: "3 checks passed\n",
  };
  const log = {
    ...command,
    id: TurnItemId.make("long-output"),
    input: "git status",
    output: "first log line\nsecond log line",
  };
  const hidden = {
    ...command,
    id: TurnItemId.make("protected"),
    input: "read config",
    output: "4 checks passed with glpat-" + "s".repeat(20),
  };
  const lastSeen = {
    ...command,
    id: TurnItemId.make("last-seen"),
    input: "",
    status: "running" as const,
    completedAt: null,
    output: "",
  };
  const read = {
    ...assistantItem(thread.id, thread.runs[0]!.id, "read-config", 3, ""),
    type: "dynamic_tool" as const,
    toolName: "Read",
    title: "Reading configuration",
    input: { path: "settings.json" },
    output: "configuration contents",
  };
  await using screen = await render(
    <TaskProgressCard
      environmentId={ENVIRONMENT_ID}
      onOpenThread={() => {}}
      progress={{
        activity: null,
        approvalDetail: null,
        status: "running",
        waitingForApproval: false,
        deferredWork: { threadId: thread.id, anchors: [{ id: "older-checks", cursor: "page-1" }] },
        experts: [],
        subagents: [],
        steps: [
          { id: "tests", text: "Check filters", status: "completed" },
          { id: "log", text: "Check workspace", status: "completed" },
          { id: "config", text: "Check configuration", status: "completed" },
          { id: "snapshot", text: "Inspect snapshot", status: "completed" },
          { id: "report", text: "Report results", status: "pending" },
        ],
        stepActivities: new Map<string, readonly Activity[]>([
          ["tests", [command]],
          ["log", [log]],
          ["config", [hidden]],
          ["snapshot", [read, lastSeen]],
        ]),
      }}
    />,
  );
  await screen.getByRole("button", { name: /Task progress/ }).click();
  await expect.element(screen.getByRole("button", { name: "Load earlier activity" })).toBeVisible();
  await expect.element(screen.getByText("Not started")).toBeVisible();
  await screen.getByText(/Completed steps/).click();
  await expect.element(screen.getByText("3 checks passed")).toBeVisible();
  const snapshot = screen.getByRole("listitem").filter({ hasText: "Inspect snapshot" });
  await expect.element(snapshot.getByText("Activity · Command", { exact: true })).toBeVisible();
  await snapshot.getByRole("button").click();
  await expect.element(snapshot.getByText("Activity · Command", { exact: true })).toBeVisible();
  await snapshot.getByRole("button", { name: "Previous activity" }).click();
  await expect.element(snapshot.getByText("Done · Read · settings.json")).toBeVisible();
  await expect
    .element(screen.getByText(/vp test filters|first log line|glpat-/))
    .not.toBeInTheDocument();
  await screen.getByRole("button", { name: /Check filters/ }).click();
  await expect.element(screen.getByText(/vp test filters/)).toBeVisible();
});
