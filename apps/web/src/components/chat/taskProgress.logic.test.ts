import {
  EnvironmentId,
  formatQuotaFallbackModelThreadTag,
  formatRelayIndexThreadTag,
  formatRelayRootThreadTag,
  MessageId,
  NodeId,
  PlanId,
  ProviderTurnId,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  THREAD_TAG_QUOTA_FALLBACK,
  ThreadId,
  TurnItemId,
  type OrchestrationV2ExecutionNode,
  type OrchestrationV2PlanStep,
  type OrchestrationV2Subagent,
  type OrchestrationV2TurnItem,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "vite-plus/test";
import {
  deriveTaskPlanState,
  extractTaskPlanToolSummary,
  groupRelayDelegatedSubagents,
  indexTaskProgress,
  isPlanManagementTool,
  isSubagentInProgress,
  partitionDelegatedTasks,
  serializeTaskProgressMessageSummary,
  taskActivityStatus,
  type TaskProgress,
} from "./taskProgress.logic";

const threadId = ThreadId.make("thread");
const runId = RunId.make("run");
const root = NodeId.make("root");
const messageId = MessageId.make("prompt");
const at = (second: number) => DateTime.makeUnsafe(second * 1000);
const run = {
  id: runId,
  userMessageId: messageId,
  status: "completed" as const,
  completedAt: at(60),
};
const first = { id: "a", text: "Inspect", status: "running" } as const;
const second = { id: "b", text: "Verify", status: "pending" } as const;

const makeChild = (
  id: string,
  status: OrchestrationV2Subagent["status"],
  completedAt: OrchestrationV2Subagent["completedAt"],
): OrchestrationV2Subagent => ({
  id: NodeId.make(id),
  threadId,
  runId,
  parentNodeId: root,
  origin: "app_owned",
  createdBy: "agent",
  driver: ProviderDriverKind.make("codex"),
  providerInstanceId: ProviderInstanceId.make("codex"),
  providerThreadId: null,
  childThreadId: ThreadId.make(`child-${id}`),
  nativeTaskRef: null,
  prompt: "audit",
  title: `Worker ${id}`,
  model: "gpt-5",
  status,
  result: null,
  startedAt: at(10),
  completedAt,
  updatedAt: at(20),
});

function node(id: string, parent = root): OrchestrationV2ExecutionNode {
  return {
    id: NodeId.make(id),
    parentNodeId: parent,
    rootNodeId: root,
    threadId,
    runId,
    kind: "tool_call",
    status: "completed",
    countsForRun: false,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    runtimeRequestId: null,
    checkpointScopeId: null,
    startedAt: at(0),
    completedAt: at(60),
  };
}
function base(id: string, time: number) {
  return {
    id: TurnItemId.make(id),
    threadId,
    runId,
    nodeId: NodeId.make(id),
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: time,
    title: null,
    status: "completed" as const,
    startedAt: at(time),
    completedAt: at(time + 1),
    updatedAt: at(time + 1),
  };
}
function snapshot(id: string, time: number, steps: readonly OrchestrationV2PlanStep[]) {
  return {
    ...base(id, time),
    type: "todo_list" as const,
    planId: PlanId.make(id),
    updatedAt: at(time),
    steps,
  };
}
function command(id: string, time: number) {
  return { ...base(id, time), type: "command_execution" as const, input: "vp test run" };
}

describe("task progress", () => {
  it.each(["pending", "running", "waiting"] as const)(
    "only presents a %s activity as current in a live step",
    (status) => {
      const item = { ...command("snapshot", 1), status };
      for (const live of ["running", "waiting"] as const) {
        expect(taskActivityStatus(item, live)).toBe(status);
      }
      for (const inactive of [
        "pending",
        "completed",
        "failed",
        "cancelled",
        "interrupted",
      ] as const) {
        expect(taskActivityStatus(item, inactive)).toBeNull();
      }
    },
  );

  it("preserves recorded activity outcomes independently of step completion", () => {
    const item = command("snapshot", 1);
    for (const status of ["completed", "failed", "cancelled", "interrupted"] as const) {
      expect(taskActivityStatus({ ...item, status }, "completed")).toBe(status);
    }
    expect(taskActivityStatus({ ...item, exitCode: 1 }, "completed")).toBe("failed");
  });

  const plan1 = snapshot("plan-1", 10, [first, second]);
  const plan2 = {
    ...snapshot("plan-2", 20, [
      { ...first, status: "completed" },
      { ...second, status: "running" },
    ]),
    planId: plan1.planId,
  };
  const plan3 = {
    ...snapshot(
      "plan-3",
      40,
      plan2.steps.map((step) => ({ ...step, status: "completed" })),
    ),
    planId: plan1.planId,
  };
  const inspect = { ...command("inspect", 15), completedAt: at(35), updatedAt: at(35) };
  const check = { ...base("check", 25), type: "file_change" as const, fileName: "src/main.ts" };
  const items = [plan3, inspect, plan1, check, plan2];
  const source = {
    plans: [],
    runs: [run],
    subagents: [],
    nodes: items.map((item) => node(item.nodeId)),
    turnItems: items,
  };

  it("carries an unfinished plan through recovery and follow-ups until freshContext or completion", () => {
    const resume = {
      ...run,
      id: RunId.make("resume"),
      userMessageId: MessageId.make("resume-prompt"),
      restartContinuationOfRunId: runId,
    };
    const next = {
      ...run,
      id: RunId.make("follow-up"),
      userMessageId: MessageId.make("follow-up-prompt"),
    };
    const fresh = {
      ...run,
      id: RunId.make("fresh"),
      userMessageId: MessageId.make("fresh-prompt"),
      freshContext: true,
    };
    const index = indexTaskProgress(
      { ...source, turnItems: [plan2], runs: [run, resume, next, fresh] },
      "showAll",
    );
    expect(index.forRun(resume.id, "waiting", null)?.steps).toEqual(plan2.steps);
    expect(index.forMessage(messageId, resume.id)).toBeNull();
    expect(index.forMessage(resume.userMessageId, next.id)?.steps).toEqual(plan2.steps);
    expect(index.forMessage(next.userMessageId, fresh.id)).toBeNull();
    const carried = index.forRun(next.id, "running", null);
    expect(carried?.previousPlan).toBeUndefined();
    expect(carried?.steps).toEqual(plan2.steps);
    expect(index.forRun(fresh.id, "running", null)).toBeNull();

    const completedIndex = indexTaskProgress(
      { ...source, turnItems: [plan3], runs: [run, next] },
      "showAll",
    );
    expect(completedIndex.forRun(next.id, "running", null)).toBeNull();
  });

  it("restores a delegated wake's checklist and replaces it when the agent updates the plan", () => {
    const wake = { ...run, id: RunId.make("wake"), userMessageId: MessageId.make("wake-message") };
    const messages = [
      {
        id: wake.userMessageId,
        threadId,
        runId: wake.id,
        nodeId: null,
        role: "user" as const,
        createdBy: "system" as const,
        creationSource: "server" as const,
        text: "",
        attachments: [],
        streaming: false,
        createdAt: at(70),
        updatedAt: at(70),
        delegatedCompletion: { parentRunId: run.id, generation: 1, taskIds: [] },
      },
    ];
    const resumed = { ...source, runs: [run, wake], messages, turnItems: [plan1] };
    expect(indexTaskProgress(resumed, "showAll").forRun(wake.id, "running", null)?.steps).toEqual(
      plan1.steps,
    );
    const updated = { ...resumed, turnItems: [plan1, { ...plan2, runId: wake.id }] };
    expect(indexTaskProgress(updated, "showAll").forRun(wake.id, "running", null)?.steps).toEqual(
      plan2.steps,
    );
  });

  it("labels an unfinished plan as previous on a new manual delegation and drops it on a fresh start", () => {
    const next = {
      ...run,
      id: RunId.make("manual"),
      userMessageId: MessageId.make("manual-prompt"),
    };
    const child = {
      id: NodeId.make("delegate"),
      threadId,
      runId: next.id,
      parentNodeId: root,
      origin: "app_owned" as const,
      createdBy: "agent" as const,
      driver: ProviderDriverKind.make("codex"),
      providerInstanceId: ProviderInstanceId.make("codex"),
      providerThreadId: null,
      childThreadId: ThreadId.make("child"),
      nativeTaskRef: null,
      prompt: "Verify",
      title: "Verify",
      model: null,
      status: "running" as const,
      result: null,
      startedAt: at(70),
      completedAt: null,
      updatedAt: at(70),
    };
    const manual = { ...source, runs: [run, next], turnItems: [plan2], subagents: [child] };
    expect(indexTaskProgress(manual, "showAll").forRun(next.id, "completed", null)).toMatchObject({
      previousPlan: true,
      steps: plan2.steps,
      subagents: [child],
    });
    const fresh = { ...manual, runs: [run, { ...next, freshContext: true }] };
    expect(indexTaskProgress(fresh, "showAll").forRun(next.id, "running", null)?.steps).toEqual([]);
  });

  it("shows the child's live phase even before it emits a plan or tool", () => {
    const index = indexTaskProgress({ ...source, turnItems: [] }, "showAll", false, true);
    expect(index.forRun(runId, "running", null)?.phase).toBe("waiting");
    expect(index.forRun(runId, "completed", null)).toBeNull();
    for (const type of ["reasoning", "assistant_message"] as const) {
      const item = {
        ...base("stream", 2),
        type,
        status: "running" as const,
        messageId,
        streaming: true,
        completedAt: null,
      };
      expect(
        indexTaskProgress({ ...source, turnItems: [item] }, "hideAll", false, true).forRun(
          runId,
          "running",
          null,
        )?.phase,
      ).toBe(type);
    }
  });

  it("restores the historical card by its prompt and attributes work at its start across snapshots", () => {
    const progress = indexTaskProgress(source, "showAll").forMessage(
      messageId,
      RunId.make("later"),
    );
    expect(progress?.steps).toEqual(plan3.steps);
    expect(progress?.stepActivities.get("a")).toEqual([inspect]);
    expect(progress?.stepActivities.get("b")).toEqual([check]);
    expect(progress?.activity).toBeNull();
    expect(indexTaskProgress(source, "showAll").forMessage(messageId, runId)).toBeNull();
  });

  it("requires a unique running step, execution scope, matching step identity and a recorded start", () => {
    const parallel = {
      ...snapshot("parallel", 20, [first, { ...second, status: "running" }]),
      planId: plan1.planId,
    };
    const rename = {
      ...snapshot("renamed", 30, [{ ...first, text: "Different task" }, second]),
      planId: plan1.planId,
    };
    const invalid = [
      command("parallel-work", 24),
      command("too-late", 62),
      command("too-early", 6),
      { ...command("no-start", 35), startedAt: null },
      { ...command("other-run", 35), runId: RunId.make("other") },
      { ...command("other-node", 36), nodeId: NodeId.make("foreign") },
      { ...command("unknown", 37), nodeId: null },
      { ...command("skipped", 37), toolNonExecutionKind: "rejected" },
      {
        ...base("reason", 39),
        type: "reasoning",
        streaming: false,
        text: "private",
      } satisfies OrchestrationV2TurnItem,
    ];
    const valid = command("late", 39);
    const progress = indexTaskProgress(
      {
        ...source,
        turnItems: [inspect, plan1, parallel, rename, ...invalid, valid],
        nodes: [
          ...source.nodes,
          node("parallel"),
          node("renamed"),
          node("foreign", NodeId.make("child")),
          node("late"),
          ...invalid.map((item) => node(item.id)),
        ],
      },
      "showAll",
    ).forMessage(messageId, null);
    expect([...progress!.stepActivities]).toEqual([["a", [valid]]]);
  });

  it("leaves ambiguous work at the exact plan transition unassigned", () => {
    const boundary = { ...command("boundary", 20), nodeId: check.nodeId };
    const progress = indexTaskProgress(
      { ...source, turnItems: [...items, boundary] },
      "showAll",
    ).forMessage(messageId, null);
    expect(progress?.stepActivities.get("a")).toEqual([inspect]);
    expect(progress?.stepActivities.get("b")).toEqual([check]);
  });

  it("checks provider turn ownership on plan and tool nodes when their rows lack it", () => {
    const planTurn = ProviderTurnId.make("plan-turn");
    const otherTurn = ProviderTurnId.make("other-turn");
    const nodes = source.nodes.map((entry) => ({
      ...entry,
      providerTurnId: entry.id === inspect.nodeId ? otherTurn : planTurn,
    }));
    const index = indexTaskProgress({ ...source, nodes }, "showAll");
    expect(index.forMessage(messageId, null)?.stepActivities.get("a")).toBeUndefined();
    expect(index.forMessage(messageId, null)?.stepActivities.get("b")).toEqual([check]);
  });

  it("exposes only this run's deferred cursors and uses the scope of a paged tool without its node", () => {
    const anchor = {
      ...base("anchor", 12),
      type: "reasoning" as const,
      streaming: false,
      text: "private",
      deferredWork: { cursor: "cursor", itemCount: 180, lastOrdinal: 192 },
    };
    const other = {
      ...anchor,
      id: TurnItemId.make("other-anchor"),
      runId: RunId.make("elsewhere"),
    };
    const paged = { ...check, historyExecutionScopeId: root };
    const newer = {
      ...anchor,
      id: TurnItemId.make("newer-anchor"),
      ordinal: 250,
      deferredWork: { cursor: "later-cursor", itemCount: 151, lastOrdinal: 400 },
    };
    const projection = {
      ...source,
      nodes: [],
      turnItems: [newer, anchor, other, { ...plan2, historyExecutionScopeId: root }, paged],
    };
    const progress = indexTaskProgress(projection, "showAll").forMessage(messageId, null);
    expect(progress?.deferredWork).toEqual({
      threadId,
      anchors: [
        { id: anchor.id, cursor: anchor.deferredWork.cursor },
        { id: newer.id, cursor: newer.deferredWork.cursor },
      ],
    });
    expect(progress?.stepActivities.get("b")).toEqual([paged]);
    expect(
      indexTaskProgress(projection, "hideAll").forMessage(messageId, null)?.deferredWork,
    ).toBeUndefined();
  });

  it("keys native child progress by provider turn and root for both the footer and past prompts", () => {
    const native = (name: string) => {
      const rootNodeId = NodeId.make(name);
      const providerTurnId = ProviderTurnId.make(name);
      const origin = { providerTurnId, runId: null };
      const rootNode = {
        ...node(name),
        ...origin,
        rootNodeId,
        kind: "root_turn" as const,
        parentNodeId: null,
      };
      const plan = { ...snapshot(name + "-plan", 10, [first]), ...origin };
      const tool = { ...command(name + "-tool", 19), ...origin };
      const prompt = {
        ...base(name + "-prompt", 5),
        ...origin,
        nodeId: rootNodeId,
        providerTurnId: null,
        type: "user_message" as const,
        inputIntent: "turn_start" as const,
        createdBy: "agent" as const,
        creationSource: "provider" as const,
        messageId: MessageId.make(name),
        text: "Check",
        attachments: [],
      };
      return {
        prompt,
        plan,
        tool,
        nodes: [
          rootNode,
          ...[plan, tool].map((item) => ({
            ...node(item.nodeId, rootNodeId),
            ...origin,
            rootNodeId,
          })),
        ],
      };
    };
    const old = native("earlier");
    const latest = native("latest");
    const conflicting = {
      ...latest.tool,
      id: TurnItemId.make("conflict"),
      providerTurnId: old.tool.providerTurnId,
    };
    const progress = indexTaskProgress(
      {
        ...source,
        runs: [],
        nodes: [...old.nodes, ...latest.nodes],
        turnItems: [
          old.plan,
          latest.prompt,
          old.tool,
          old.prompt,
          latest.plan,
          latest.tool,
          conflicting,
        ],
      },
      "showAll",
      true,
    );
    expect(progress.forRun(null, "running", null)?.stepActivities.get("a")).toEqual([latest.tool]);
    expect(progress.forMessage(old.prompt.messageId, null)?.stepActivities.get("a")).toEqual([
      old.tool,
    ]);
    expect(progress.forMessage(latest.prompt.messageId, null)).toBeNull();
  });

  it("uses paged local prompt and checklist rows when the bounded snapshot omitted the old run", () => {
    const prompt = {
      ...base("prompt", 1),
      type: "user_message" as const,
      createdBy: "user" as const,
      creationSource: "web" as const,
      inputIntent: "turn_start" as const,
      messageId,
      text: "Run checks",
      attachments: [],
    };
    const index = indexTaskProgress(
      { ...source, runs: [], turnItems: [prompt, ...items] },
      "showAll",
    );
    const history = index.forMessage(messageId, RunId.make("new"));
    expect(history?.status).toBeNull();
    expect(history?.steps).toEqual(plan3.steps);
    expect(history?.stepActivities.get("b")).toEqual([check]);
  });

  it("accepts an explicit plan parent on a paged item and excludes other nodes and missing origins", () => {
    const plan = { ...plan1, nodeId: null };
    const attached = { ...inspect, nodeId: null, parentItemId: plan.id };
    const unattached = { ...check, nodeId: null };
    const progress = indexTaskProgress(
      { ...source, nodes: [], turnItems: [plan, attached, unattached] },
      "showAll",
    ).forMessage(messageId, null);
    expect([...progress!.stepActivities]).toEqual([["a", [attached]]]);
  });

  it("does not infer a winner from a partly dated parallel plan", () => {
    const plan = {
      kind: "todo_list" as const,
      status: "active" as const,
      runId,
      threadId,
      nodeId: root,
      id: plan1.planId,
      steps: [
        { ...first, durationAnchorAt: DateTime.formatIso(at(10)) },
        { ...second, status: "running" as const },
      ],
    };
    const progress = indexTaskProgress(
      { ...source, plans: [plan], turnItems: [inspect] },
      "showAll",
    ).forRun(runId, "running", null);
    expect([...progress!.stepActivities]).toEqual([]);
  });

  it("keeps dated history ahead of older retained plan artifacts and excludes concurrent sibling plans", () => {
    const prior = {
      kind: "todo_list" as const,
      status: "active" as const,
      id: PlanId.make("independent"),
      nodeId: plan1.nodeId,
      threadId,
      runId,
      steps: [{ ...first, durationAnchorAt: DateTime.formatIso(at(10)) }, second],
    };
    const actual = { ...prior, id: plan2.planId, nodeId: plan2.nodeId, steps: plan2.steps };
    const progress = indexTaskProgress(
      { ...source, plans: [actual, prior], turnItems: [plan2, check] },
      "showAll",
    ).forRun(runId, "running", null);
    expect(progress?.steps).toEqual(actual.steps);
    expect([...progress!.stepActivities]).toEqual([]);
  });

  it("keeps independent plan lifetimes through a sibling's completion, including explicit parents", () => {
    const a = snapshot("continuous", 10, [first]);
    const b = snapshot("temporary", 40, [
      {
        ...second,
        status: "completed",
        durationAnchorAt: DateTime.formatIso(at(20)),
        durationMs: 20_000,
      },
    ]);
    const unowned = command("ambiguous", 25);
    const linkedB = { ...command("linked-b", 26), parentItemId: b.id };
    const linkedA = { ...command("linked-a", 27), parentItemId: a.id };
    const afterB = command("after-b", 45);
    const bStart = {
      ...b,
      id: TurnItemId.make("b-start"),
      startedAt: at(20),
      updatedAt: at(20),
      steps: [{ ...second, status: "running" as const }],
    };
    const rows = [a, bStart, b, unowned, linkedB, linkedA, afterB];
    const nodes = rows.map((row) => node(row.nodeId));
    const completed = indexTaskProgress(
      { ...source, nodes, turnItems: rows },
      "showAll",
    ).forMessage(messageId, null);
    expect([...completed!.stepActivities]).toEqual([[second.id, [linkedB]]]);
    const stillRunning = {
      ...a,
      updatedAt: at(50),
      steps: [{ ...first, durationAnchorAt: DateTime.formatIso(at(10)) }],
    };
    const latest = indexTaskProgress(
      { ...source, nodes, turnItems: [stillRunning, ...rows.slice(1)] },
      "showAll",
    ).forMessage(messageId, null);
    expect([...latest!.stepActivities]).toEqual([[first.id, [linkedA, afterB]]]);
  });

  it("checks overlapping windows once instead of reading every origin for every command", () => {
    const steps = Array.from({ length: 64 }, (_, i) => ({ ...first, id: String(i) }));
    const plan = snapshot("crowded", 10, steps);
    const commands = Array.from({ length: 40 }, (_, i) => command("command-" + i, 11 + i));
    let originReads = 0;
    const planNode = {
      ...node(plan.nodeId),
      get providerTurnId() {
        originReads++;
        return null;
      },
    };
    const progress = indexTaskProgress(
      {
        ...source,
        nodes: [planNode, ...commands.map((c) => node(c.nodeId))],
        turnItems: [plan, ...commands],
      },
      "showAll",
    ).forMessage(messageId, null);
    expect(originReads).toBe(0);
    const records = progress?.stepActivities;
    expect(records?.size).toBe(0);
    expect(progress?.stepActivities).toBe(records);
    expect(originReads).toBeLessThan(steps.length + commands.length);
  });

  it("restores overwritten plans from explicit running intervals without inventing starts from durations", () => {
    const final = {
      ...plan3,
      steps: [
        {
          ...first,
          status: "completed" as const,
          durationAnchorAt: DateTime.formatIso(at(10)),
          durationMs: 10_000,
        },
        { ...second, status: "completed" as const, durationMs: 15_000 },
      ],
    };
    const plan = {
      id: final.planId,
      nodeId: final.nodeId,
      threadId,
      runId,
      kind: "todo_list" as const,
      status: "completed" as const,
      steps: final.steps,
    };
    const progress = indexTaskProgress(
      { ...source, plans: [plan], turnItems: [inspect, check, { ...final, steps: plan3.steps }] },
      "showAll",
    ).forMessage(messageId, null);
    expect([...progress!.stepActivities]).toEqual([["a", [inspect]]]);
  });

  it("keeps expert labels and legacy titles without exposing reasoning or context previews", () => {
    const expert = {
      ...base("expert", 16),
      type: "dynamic_tool" as const,
      toolName: "expert_api_activity",
      input: "reasoning_delta",
      output: "private reasoning",
      status: "running" as const,
      title: "Research sources",
      expertTitle: "Compare transports",
      expertModel: "model-v2",
    };
    const legacy = {
      ...base("legacy", 17),
      type: "dynamic_tool" as const,
      toolName: "expert_api_activity",
      input: "tool_activity",
      output: "read_file",
      title: "Legacy title",
    };
    const preview = {
      ...expert,
      id: TurnItemId.make("preview"),
      toolName: "expert_context_preview",
      input: "context_preview",
      output: "private prompt",
    };
    const progress = indexTaskProgress(
      { ...source, turnItems: [plan1, expert, legacy, preview] },
      "showAll",
    ).forRun(runId, "running", null);
    expect(progress?.experts).toMatchObject([
      { title: "Compare transports", model: "model-v2", activity: null },
      { title: "Legacy title", activity: null },
    ]);
    expect(progress?.activity?.id).toBe(legacy.id);
    expect(progress?.stepActivities.get("a")).toBeUndefined();
  });

  it.each(["showAll", "hideSuccessful", "hideAll", "zen"] as const)(
    "respects %s for historical records and the current activity",
    (visibility) => {
      const failed = { ...command("failed", 18), exitCode: 1 };
      const index = indexTaskProgress(
        { ...source, nodes: [...source.nodes, node("failed")], turnItems: [...items, failed] },
        visibility,
      );
      const history = index.forMessage(messageId, null);
      const current = index.forRun(runId, "running", null);
      const expected =
        visibility === "showAll"
          ? [inspect, failed]
          : visibility === "hideSuccessful"
            ? [failed]
            : [];
      expect(history?.stepActivities.get("a") ?? []).toEqual(expected);
      expect(current?.activity ?? null).toBe(
        visibility === "showAll" ? inspect : visibility === "hideSuccessful" ? failed : null,
      );
    },
  );
});

describe("multi-source task plan normalization", () => {
  function dynamicTool(
    id: string,
    time: number,
    toolName: string,
    input: unknown,
    extra: Partial<Extract<OrchestrationV2TurnItem, { type: "dynamic_tool" }>> = {},
  ): Extract<OrchestrationV2TurnItem, { type: "dynamic_tool" }> {
    return {
      ...base(id, time),
      type: "dynamic_tool",
      toolName,
      input,
      ...extra,
    };
  }

  it("identifies plan management tool names and prefixed variants case-insensitively", () => {
    for (const name of [
      "TodoWrite",
      "todo_write",
      "write_todos",
      "Run todowrite",
      "functions.write_todos",
      "TaskCreate",
      "TaskUpdate",
      "TaskList",
      "update_plan",
      "update_steps",
      "Run update_steps",
      "default_api:update_steps",
      "task_plan",
      "Run mcp_coop-code_task_plan",
      "mcp_coop-code_task_plan",
      "Call coop-code:task_plan",
      "coop-code/task_plan",
      "coop-code-direct/task_plan",
      "mcp__coop-code__task_plan",
      "coop-code:task_plan",
      "COOP-CODE-DIRECT/TASK_PLAN",
      "mcp__claude__TodoWrite",
      "functions.update_plan",
    ]) {
      expect(isPlanManagementTool(name)).toBe(true);
    }
    for (const name of [null, undefined, "", "read_file", "my_task_plan", "api_delegate"]) {
      expect(isPlanManagementTool(name)).toBe(false);
    }
  });

  it("merges task_plan updates by id or 1-based index and filters plan tools from activities", () => {
    const create = dynamicTool("tp-1", 10, "coop-code-direct/task_plan", {
      mode: "replace",
      steps: [
        { title: "Inspect schema", status: "in_progress" },
        { title: "Update parser", status: "pending" },
      ],
    });
    const merge = dynamicTool(
      "tp-2",
      20,
      "mcp__coop-code__task_plan",
      {
        mode: "merge",
        steps: [
          { id: "1", status: "completed" },
          { id: "2", status: "in_progress", detail: "Editing taskProgress.logic.ts" },
        ],
      },
      { status: "running" },
    );
    const progress = indexTaskProgress(
      {
        plans: [],
        runs: [run],
        subagents: [],
        nodes: [node("tp-1"), node("tp-2")],
        turnItems: [create, merge],
      },
      "showAll",
    ).forRun(runId, "running", null);
    expect(progress?.activity).toBeNull();
    expect(progress?.plan?.steps).toEqual([
      { id: "1", title: "Inspect schema", status: "completed" },
      {
        id: "2",
        title: "Update parser",
        detail: "Editing taskProgress.logic.ts",
        status: "in_progress",
      },
    ]);
  });

  it("normalizes TodoWrite, todo_list snapshots, TaskCreate/TaskUpdate, and Codex update_plan", () => {
    const todoWrite = deriveTaskPlanState({
      turnItems: [
        dynamicTool("tw-1", 10, "TodoWrite", {
          todos: [
            { id: "t1", content: "Read config", status: "completed" },
            { id: "t2", content: "Apply patch", status: "running", activeForm: "Applying patch" },
          ],
        }),
      ],
    });
    expect(todoWrite.steps).toEqual([
      { id: "t1", title: "Read config", status: "completed" },
      { id: "t2", title: "Apply patch", activeForm: "Applying patch", status: "in_progress" },
    ]);

    const fromSnapshot = deriveTaskPlanState({
      turnItems: [snapshot("snap-1", 12, [first, second])],
    });
    expect(fromSnapshot.steps).toEqual([
      { id: "a", title: "Inspect", status: "in_progress" },
      { id: "b", title: "Verify", status: "pending" },
    ]);

    const taskLifecycle = deriveTaskPlanState({
      turnItems: [
        dynamicTool("tc-1", 10, "TaskCreate", { subject: "Draft API" }),
        dynamicTool("tc-2", 11, "TaskCreate", { subject: "Drop me" }),
        dynamicTool("tc-3", 12, "TaskCreate", { subject: "Add tests" }),
        dynamicTool("tu-1", 13, "TaskUpdate", { taskId: "1", status: "completed" }),
        dynamicTool("tu-2", 14, "TaskUpdate", { taskId: "2", status: "deleted" }),
        dynamicTool("tu-3", 15, "TaskUpdate", { taskId: "3", status: "in_progress" }),
      ],
    });
    expect(taskLifecycle.steps).toEqual([
      { id: "1", title: "Draft API", status: "completed" },
      { id: "3", title: "Add tests", status: "in_progress" },
    ]);

    const codexPlan = deriveTaskPlanState({
      turnItems: [
        dynamicTool("up-1", 10, "update_plan", {
          plan: [
            { step: "Audit diff", status: "completed" },
            { step: "Run vitest", status: "in_progress" },
          ],
        }),
      ],
    });
    expect(codexPlan.steps).toEqual([
      { id: "1", title: "Audit diff", status: "completed" },
      { id: "2", title: "Run vitest", status: "in_progress" },
    ]);
  });

  it("falls back to multi-way api_delegate/expert_api_activity only when >=2 exist without explicit plan", () => {
    const delegateA = dynamicTool(
      "del-1",
      10,
      "coop-code-direct/api_delegate",
      { display_title: "Research backend" },
      { status: "completed" },
    );
    const delegateB = dynamicTool("del-2", 11, "expert_api_activity", "reasoning_delta", {
      status: "failed",
      expertTitle: "Audit frontend",
    });
    const delegateC = dynamicTool(
      "del-3",
      12,
      "api_delegate",
      { title: "Benchmark runtime" },
      { status: "running" },
    );
    expect(deriveTaskPlanState({ turnItems: [delegateA] }).steps).toEqual([]);
    expect(deriveTaskPlanState({ turnItems: [delegateA, delegateB, delegateC] }).steps).toEqual([
      { id: "del-1", title: "Research backend", status: "completed" },
      { id: "del-2", title: "Audit frontend", status: "failed" },
      { id: "del-3", title: "Benchmark runtime", status: "in_progress" },
    ]);
  });

  it("separates stopped delegations from a failed worker", () => {
    const turnItems = [
      dynamicTool("uk", 10, "api_delegate", { title: "Build" }, { status: "cancelled" }),
      dynamicTool("int", 11, "expert_api_activity", "delta", {
        expertTitle: "Audit",
        status: "interrupted",
      }),
      dynamicTool("err", 12, "api_delegate", { title: "Test" }, { status: "failed" }),
    ];
    expect(deriveTaskPlanState({ turnItems }).steps).toEqual([
      { id: "uk", title: "Build", status: "stopped" },
      { id: "int", title: "Audit", status: "stopped" },
      { id: "err", title: "Test", status: "failed" },
    ]);
    const progress = indexTaskProgress(
      {
        plans: [],
        runs: [{ ...run, status: "interrupted" }],
        subagents: [],
        nodes: turnItems.map((item) => node(item.id)),
        turnItems,
      },
      "showAll",
    ).forRun(runId, "interrupted", null);
    expect(progress?.plan?.steps.map((step) => step.status)).toEqual([
      "stopped",
      "stopped",
      "failed",
    ]);
    expect(progress?.steps.map((step) => step.status)).toEqual(["stopped", "stopped", "failed"]);
  });

  it("retains stopped steps across status-only plan merges and task updates", () => {
    const turnItems = [
      dynamicTool("init", 10, "task_plan", {
        steps: [
          { id: "1", title: "Build", status: "running" },
          { id: "2", title: "Test", status: "pending" },
          { id: "3", title: "Deploy", status: "pending" },
          { id: "4", title: "Skip", status: "pending" },
        ],
      }),
      dynamicTool("merge", 11, "task_plan", {
        mode: "merge",
        steps: [
          { id: "1", status: "canceled" },
          { id: "2", status: "error" },
          { id: "4", status: "skipped" },
        ],
      }),
      dynamicTool("update", 12, "TaskUpdate", { taskId: "3", status: "cancelled" }),
    ];
    expect(deriveTaskPlanState({ turnItems, runStatus: "completed" }).steps).toEqual([
      { id: "1", title: "Build", status: "stopped" },
      { id: "2", title: "Test", status: "failed" },
      { id: "3", title: "Deploy", status: "stopped" },
    ]);
  });

  it("compensates sequential in_progress transitions but preserves explicit concurrent markings", () => {
    const sequential = deriveTaskPlanState({
      turnItems: [
        dynamicTool("s-1", 10, "task_plan", {
          steps: [
            { id: "1", title: "Step 1", status: "in_progress" },
            { id: "2", title: "Step 2", status: "pending" },
          ],
        }),
        dynamicTool("s-2", 20, "task_plan", {
          mode: "merge",
          steps: [{ id: "2", status: "in_progress" }],
        }),
      ],
    });
    expect(sequential.steps.map((s) => s.status)).toEqual(["completed", "in_progress"]);

    const concurrent = deriveTaskPlanState({
      turnItems: [
        dynamicTool("c-1", 10, "task_plan", {
          steps: [
            { id: "1", title: "Step 1", status: "in_progress" },
            { id: "2", title: "Step 2", status: "pending" },
          ],
        }),
        dynamicTool("c-2", 20, "task_plan", {
          mode: "merge",
          steps: [
            { id: "1", status: "in_progress" },
            { id: "2", status: "in_progress" },
          ],
        }),
      ],
    });
    expect(concurrent.steps.map((s) => s.status)).toEqual(["in_progress", "in_progress"]);
  });

  it("auto-closes lingering steps on clean completion but never on failed, interrupted, or streaming runs", () => {
    const planCalls = [
      dynamicTool("f-1", 10, "task_plan", {
        steps: [
          { id: "1", title: "Inspect logs", status: "completed" },
          { id: "2", title: "Apply fix", status: "in_progress" },
          { id: "3", title: "汇报分析结果", status: "pending" },
        ],
      }),
    ];
    const completed = deriveTaskPlanState({
      turnItems: planCalls,
      runStatus: "completed",
      isStreaming: false,
      hasFinalAssistantText: true,
    });
    expect(completed.steps.map((s) => s.status)).toEqual(["completed", "completed", "completed"]);

    const completedWithoutText = deriveTaskPlanState({
      turnItems: planCalls,
      runStatus: "completed",
      isStreaming: false,
      hasFinalAssistantText: false,
    });
    expect(completedWithoutText.steps.map((s) => s.status)).toEqual([
      "completed",
      "completed",
      "pending",
    ]);

    for (const badStatus of ["failed", "cancelled", "interrupted"] as const) {
      const aborted = deriveTaskPlanState({
        turnItems: planCalls,
        runStatus: badStatus,
        isStreaming: false,
        hasFinalAssistantText: true,
      });
      expect(aborted.steps.map((s) => s.status)).toEqual(["completed", "in_progress", "pending"]);
    }

    const streaming = deriveTaskPlanState({
      turnItems: planCalls,
      runStatus: "completed",
      isStreaming: true,
      hasFinalAssistantText: true,
    });
    expect(streaming.steps.map((s) => s.status)).toEqual(["completed", "in_progress", "pending"]);
  });

  it("merges relay baton subagents into one row and flags quota fallback chains", () => {
    const envId = EnvironmentId.make("env-1");
    const makeSubagent = (
      id: string,
      childId: string,
      status: OrchestrationV2Subagent["status"],
      title: string | null,
    ): OrchestrationV2Subagent => ({
      id: NodeId.make(id),
      threadId,
      runId,
      parentNodeId: root,
      origin: "app_owned",
      createdBy: "agent",
      driver: ProviderDriverKind.make("codex"),
      providerInstanceId: ProviderInstanceId.make("codex"),
      providerThreadId: null,
      childThreadId: ThreadId.make(childId),
      nativeTaskRef: null,
      prompt: "inspect",
      title,
      model: "gpt-5",
      status,
      result: null,
      startedAt: at(10),
      completedAt: status === "completed" ? at(20) : null,
      updatedAt: at(20),
    });

    const tagsByChild = new Map<string, readonly string[]>([
      ["child-baton-0", []],
      [
        "child-baton-1",
        [
          formatRelayRootThreadTag("child-baton-0"),
          formatRelayIndexThreadTag(1),
          THREAD_TAG_QUOTA_FALLBACK,
          formatQuotaFallbackModelThreadTag("claude-haiku-4-5"),
        ],
      ],
      ["child-independent", []],
    ]);

    const merged = groupRelayDelegatedSubagents(
      [
        makeSubagent("sub-0", "child-baton-0", "failed", "Deep repo audit"),
        makeSubagent("sub-1", "child-baton-1", "completed", null),
        makeSubagent("sub-2", "child-independent", "running", "Lint check"),
      ],
      envId,
      (_env, child) => tagsByChild.get(child),
    );

    expect(merged).toHaveLength(2);
    expect(merged[0]).toMatchObject({
      title: "Deep repo audit",
      relayCount: 2,
      quotaFallbackUsed: true,
      quotaFallbackModel: "claude-haiku-4-5",
    });
    expect(merged[0]?.primary.childThreadId).toBe(ThreadId.make("child-baton-1"));
    expect(merged[1]).toMatchObject({
      title: "Lint check",
      relayCount: 1,
      quotaFallbackUsed: false,
    });
    const { active, completed, pastAttempts } = partitionDelegatedTasks(merged, []);
    expect(active.groups).toEqual([merged[1]]);
    expect(completed.groups).toEqual([merged[0]]);
    expect(pastAttempts.groups).toEqual([]);
  });

  it("partitions delegated work in order and preserves original indices for same-title experts", () => {
    const groups = groupRelayDelegatedSubagents(
      [
        makeChild("running", "running", null),
        makeChild("failed", "failed", at(20)),
        makeChild("completed", "completed", null),
        makeChild("waiting", "waiting", null),
        makeChild("interrupted", "interrupted", at(20)),
        makeChild("settled", "waiting", at(20)),
        makeChild("pending", "pending", null),
        makeChild("cancelled", "cancelled", at(20)),
        makeChild("idle", "idle", at(20)),
        makeChild("settled-running", "running", at(20)),
      ],
      EnvironmentId.make("env-1"),
      () => undefined,
    );
    const experts: TaskProgress["experts"] = groups.map(({ primary }) => ({
      id: primary.id,
      title: "Audit",
      status: primary.status,
      activity: null,
    }));
    const indexed = experts.map((expert, index) => ({ expert, index }));
    expect(partitionDelegatedTasks(groups, experts)).toEqual({
      active: {
        groups: [groups[0], groups[3], groups[6], groups[8]],
        experts: [indexed[0], indexed[3], indexed[5], indexed[6], indexed[8], indexed[9]],
      },
      completed: { groups: [groups[2], groups[5], groups[9]], experts: [indexed[2]] },
      pastAttempts: {
        groups: [groups[1], groups[4], groups[7]],
        experts: [indexed[1], indexed[4], indexed[7]],
      },
    });
  });

  it("replays historical Run mcp_coop-code_task_plan across object, JSON string, nested args, and ACP content blocks", () => {
    const createObj = dynamicTool("hist-1", 10, "Run mcp_coop-code_task_plan", {
      mode: "replace",
      steps: [
        { id: "1", title: "Load SQLite history", status: "in_progress" },
        { id: "2", title: "Render task card", status: "pending" },
      ],
    });
    const mergeJson = dynamicTool(
      "hist-2",
      20,
      "Run mcp_coop-code_task_plan",
      JSON.stringify({
        mode: "merge",
        steps: [
          { id: "1", status: "completed" },
          { id: "2", status: "in_progress", detail: "Hydrating progress card" },
        ],
      }),
    );
    const fromAcpContent = dynamicTool(
      "hist-3",
      30,
      "mcp_coop-code_task_plan",
      {
        rawInput: { mode: "merge" },
      },
      {
        toolName: null,
        title: "Run mcp_coop-code_task_plan",
        output: {
          content: [
            {
              type: "content",
              content: {
                type: "text",
                text: JSON.stringify({
                  mode: "merge",
                  toolSummary: "Finalizing replay check",
                  steps: [
                    { id: "2", status: "completed" },
                    { id: "3", title: "Verify UI", status: "running" },
                  ],
                }),
              },
            },
          ],
        },
      },
    );

    const indexed = indexTaskProgress(
      {
        plans: [],
        runs: [run],
        subagents: [],
        nodes: [node("hist-1"), node("hist-2"), node("hist-3")],
        turnItems: [createObj, mergeJson, fromAcpContent],
      },
      "showAll",
    ).forRun(runId, "running", null);

    expect(indexed?.activity).toBeNull();
    expect(indexed?.plan?.steps).toEqual([
      { id: "1", title: "Load SQLite history", status: "completed" },
      {
        id: "2",
        title: "Render task card",
        detail: "Hydrating progress card",
        status: "completed",
      },
      { id: "3", title: "Verify UI", status: "in_progress" },
    ]);
    expect(extractTaskPlanToolSummary(fromAcpContent)).toBe("Finalizing replay check");
    expect(extractTaskPlanToolSummary(createObj)).toBe("Load SQLite history (0/2)");
  });

  it("orders authoritative ACP todo_list/planSteps with dynamic_tool by recency without regressions", () => {
    const earlyTool = dynamicTool("dyn-1", 10, "task_plan", {
      steps: [
        { id: "a", title: "Inspect", status: "in_progress", detail: "Reading files" },
        { id: "b", title: "Verify", status: "pending" },
      ],
    });
    const newerAcpSnapshot = snapshot("acp-2", 25, [
      { id: "a", text: "Inspect", status: "completed" },
      { id: "b", text: "Verify", status: "running" },
      { id: "c", text: "Report", status: "pending" },
    ]);

    const acpWins = deriveTaskPlanState({
      turnItems: [earlyTool, newerAcpSnapshot],
      planSteps: newerAcpSnapshot.steps,
      updatedAt: DateTime.toEpochMillis(newerAcpSnapshot.updatedAt),
    });
    expect(acpWins.steps).toEqual([
      { id: "a", title: "Inspect", detail: "Reading files", status: "completed" },
      { id: "b", title: "Verify", status: "in_progress" },
      { id: "c", title: "Report", status: "pending" },
    ]);

    const newerToolMerge = dynamicTool("dyn-3", 40, "Call coop-code:task_plan", {
      mode: "merge",
      steps: [
        { id: "b", status: "completed" },
        { id: "c", status: "in_progress", detail: "Drafting summary" },
      ],
    });
    const toolWins = deriveTaskPlanState({
      turnItems: [newerAcpSnapshot, newerToolMerge],
      planSteps: newerAcpSnapshot.steps,
      updatedAt: DateTime.toEpochMillis(newerAcpSnapshot.updatedAt),
    });
    expect(toolWins.steps).toEqual([
      { id: "a", title: "Inspect", status: "completed" },
      { id: "b", title: "Verify", status: "completed" },
      { id: "c", title: "Report", detail: "Drafting summary", status: "in_progress" },
    ]);
  });

  it("normalizes built-in todowrite/todo_write/write_todos and rejects malformed or unlisted tools", () => {
    const writeTodos = deriveTaskPlanState({
      turnItems: [
        dynamicTool("wt-1", 10, "functions.write_todos", {
          todos: [
            { content: "Scan repo", status: "done" },
            { content: "Patch logic", status: "in-progress" },
            { content: "Fix lint", status: "error" },
          ],
        }),
      ],
    });
    expect(writeTodos.steps).toEqual([
      { id: "1", title: "Scan repo", status: "completed" },
      { id: "2", title: "Patch logic", status: "in_progress" },
      { id: "3", title: "Fix lint", status: "failed" },
    ]);

    const runTodoWriteSteps = deriveTaskPlanState({
      turnItems: [
        dynamicTool("wt-2", 12, "Run todo_write", {
          steps: [{ title: "Run tests", status: "running" }],
        }),
      ],
    });
    expect(runTodoWriteSteps.steps).toEqual([
      { id: "1", title: "Run tests", status: "in_progress" },
    ]);

    // Rejects empty list, invalid structure, and non-allowlisted custom tools
    expect(
      deriveTaskPlanState({
        turnItems: [
          dynamicTool("bad-1", 10, "todowrite", { todos: [] }),
          dynamicTool("bad-2", 11, "write_todos", { foo: "bar" }),
          dynamicTool("bad-3", 12, "custom_notes", { todos: [{ content: "Ignored" }] }),
          dynamicTool("bad-4", 13, "my_task_plan", { steps: [{ title: "Ignored" }] }),
        ],
      }).steps,
    ).toEqual([]);
  });

  it("isolates sidechain and child-scoped plan tool calls from the parent plan", () => {
    const parentPlan = dynamicTool("parent-1", 10, "task_plan", {
      steps: [
        { id: "1", title: "Parent step A", status: "in_progress" },
        { id: "2", title: "Parent step B", status: "pending" },
      ],
    });
    const childByParentItem = dynamicTool(
      "child-1",
      20,
      "Run mcp_coop-code_task_plan",
      {
        steps: [{ id: "1", title: "Subagent private step", status: "in_progress" }],
      },
      { parentItemId: TurnItemId.make("subagent-item-1") },
    );
    const childByToolUseId = dynamicTool("child-2", 25, "write_todos", {
      parent_tool_use_id: "toolu_parent_subagent",
      todos: [{ content: "Another child step", status: "in_progress" }],
    });
    const childTodoList = {
      ...snapshot("child-snap", 30, [{ id: "x", text: "Child snapshot", status: "running" }]),
      parentItemId: TurnItemId.make("subagent-item-1"),
    };

    const derived = deriveTaskPlanState({
      turnItems: [parentPlan, childByParentItem, childByToolUseId, childTodoList],
    });
    expect(derived.steps).toEqual([
      { id: "1", title: "Parent step A", status: "in_progress" },
      { id: "2", title: "Parent step B", status: "pending" },
    ]);

    const indexed = indexTaskProgress(
      {
        plans: [],
        runs: [run],
        subagents: [],
        nodes: [node("parent-1"), node("child-1"), node("child-2"), node("child-snap")],
        turnItems: [parentPlan, childByParentItem, childByToolUseId, childTodoList],
      },
      "showAll",
    ).forRun(runId, "running", null);
    expect(indexed?.plan?.steps).toEqual(derived.steps);
  });

  it("transitions parent waiting-for-subagents footer cleanly when children settle or Stop completes", () => {
    const waitingRun = {
      ...run,
      status: "waiting" as const,
      completedAt: null,
    };

    const liveChild = makeChild("1", "running", null);
    expect(isSubagentInProgress(liveChild)).toBe(true);
    const forceSettledChild = makeChild("1", "waiting", at(25));
    expect(isSubagentInProgress(forceSettledChild)).toBe(false);

    const activeProgress = indexTaskProgress(
      {
        plans: [],
        runs: [waitingRun],
        subagents: [liveChild],
        nodes: [node("tp-w")],
        turnItems: [
          dynamicTool("tp-w", 10, "task_plan", {
            steps: [{ id: "1", title: "Await subagents", status: "in_progress" }],
          }),
        ],
      },
      "showAll",
    ).forRun(runId, "waiting", null);
    expect(activeProgress?.status).toBe("waiting");

    // Once Stop/force-settle populates completedAt on run and subagents, waiting immediately clears.
    const settledProgress = indexTaskProgress(
      {
        plans: [],
        runs: [{ ...waitingRun, completedAt: at(30) }],
        subagents: [forceSettledChild],
        nodes: [node("tp-w")],
        turnItems: [
          dynamicTool("tp-w", 10, "task_plan", {
            steps: [{ id: "1", title: "Await subagents", status: "in_progress" }],
          }),
        ],
      },
      "showAll",
    ).forRun(runId, "waiting", null);
    expect(settledProgress?.status).toBe("completed");
    expect(settledProgress?.plan?.steps).toEqual([
      { id: "1", title: "Await subagents", status: "completed" },
    ]);
  });

  it("preserves recorded 1/3 todo counts on the completed footer and historical card", () => {
    const todo = snapshot("unfinished", 10, [
      { ...first, status: "completed" },
      { ...second, status: "running" },
      { id: "c", text: "汇报结论", status: "pending" },
    ]);
    const index = indexTaskProgress(
      {
        plans: [],
        runs: [run],
        subagents: [],
        nodes: [node("unfinished")],
        turnItems: [todo],
        messages: [
          {
            id: MessageId.make("a-final"),
            role: "assistant",
            runId,
            streaming: false,
            text: "All done.",
          },
        ],
      },
      "showAll",
    );
    for (const progress of [
      index.forRun(runId, "completed", null),
      index.forMessage(messageId, null),
    ]) {
      expect(progress?.steps).toEqual(todo.steps);
      expect(progress?.plan?.steps.map((step) => step.status)).toEqual([
        "completed",
        "in_progress",
        "pending",
      ]);
    }
  });

  it("retires a native checklist after the final reply without rewriting its recorded steps", () => {
    const next = {
      ...run,
      id: RunId.make("next-prompt"),
      userMessageId: MessageId.make("next-message"),
      status: "running" as const,
      completedAt: null,
    };
    const todo = snapshot("final-todo", 12, [first, { ...second, text: "Summarize findings" }]);
    const retained = {
      id: todo.planId,
      nodeId: todo.nodeId,
      threadId,
      runId,
      kind: "todo_list" as const,
      status: "active" as const,
      steps: todo.steps,
    };
    const source = {
      runs: [run, next],
      subagents: [],
      nodes: [node("final-todo")],
      messages: [
        {
          id: MessageId.make("final-text"),
          role: "assistant" as const,
          runId,
          streaming: false,
          text: "Findings delivered.",
        },
      ],
    };
    const rows = { ...source, plans: [], turnItems: [todo] };
    const projected = { ...source, plans: [retained], turnItems: [] };
    for (const input of [rows, projected]) {
      const index = indexTaskProgress(input, "showAll");
      expect(index.forRun(runId, "completed", null)?.steps).toEqual(todo.steps);
      expect(index.forRun(next.id, "running", null)).toBeNull();
      expect(index.forRun(next.id, "completed", null)).toBeNull();
    }

    const live = {
      ...base("streaming", 15),
      type: "reasoning" as const,
      status: "running" as const,
      streaming: true,
      completedAt: null,
    };
    const stillRunning = indexTaskProgress({ ...rows, turnItems: [todo, live] }, "showAll");
    expect(stillRunning.forRun(next.id, "running", null)?.steps).toEqual(todo.steps);
    const cancelled = indexTaskProgress(
      {
        ...rows,
        runs: [{ ...run, status: "cancelled" }, next],
      },
      "showAll",
    );
    expect(cancelled.forRun(next.id, "running", null)?.steps).toEqual(todo.steps);
    const incomplete = indexTaskProgress(
      {
        ...rows,
        turnItems: [{ ...todo, steps: [first, second] }],
      },
      "showAll",
    );
    expect(incomplete.forRun(next.id, "running", null)?.steps).toEqual([first, second]);
    const noAnswer = indexTaskProgress({ ...rows, messages: [] }, "showAll");
    expect(noAnswer.forRun(next.id, "running", null)?.steps).toEqual(todo.steps);
    const settled = {
      ...base("quiet-reply", 15),
      type: "assistant_message" as const,
      messageId: MessageId.make("quiet-reply"),
      streaming: false,
    };
    const quiet = { ...rows, messages: [], turnItems: [todo, settled] };
    expect(indexTaskProgress(quiet, "showAll").forRun(next.id, "running", null)?.steps).toEqual(
      todo.steps,
    );
    const answered = { ...settled, hasAssistantText: true as const };
    const quietAnswered = indexTaskProgress({ ...quiet, turnItems: [todo, answered] }, "showAll");
    expect(
      quietAnswered.forRun(runId, "completed", null)?.steps.map((step) => step.status),
    ).toEqual(["running", "pending"]);
    expect(quietAnswered.forRun(next.id, "running", null)).toBeNull();
  });

  it("does not skip TaskCreate synthetic IDs on empty streaming inputs or explicit IDs", () => {
    const derived = deriveTaskPlanState({
      turnItems: [
        dynamicTool("tc-partial", 10, "TaskCreate", {}),
        dynamicTool("tc-explicit", 11, "TaskCreate", { id: "custom-1", subject: "Custom task" }),
        dynamicTool("tc-1", 12, "TaskCreate", { subject: "First synthetic" }),
        dynamicTool("tc-2", 13, "TaskCreate", { subject: "Second synthetic" }),
        dynamicTool("tu-1", 14, "TaskUpdate", { taskId: "1", status: "completed" }),
      ],
    });
    expect(derived.steps).toEqual([
      { id: "custom-1", title: "Custom task", status: "pending" },
      { id: "1", title: "First synthetic", status: "completed" },
      { id: "2", title: "Second synthetic", status: "pending" },
    ]);
  });

  it("keeps message summary key stable across streaming deltas and updates on completion or wake", () => {
    const streamingA = serializeTaskProgressMessageSummary([
      { id: MessageId.make("m1"), role: "assistant", runId, streaming: true, text: "Hel" },
    ]);
    const streamingB = serializeTaskProgressMessageSummary([
      { id: MessageId.make("m1"), role: "assistant", runId, streaming: true, text: "Hello world" },
    ]);
    const blankFinal = serializeTaskProgressMessageSummary([
      { id: MessageId.make("m1"), role: "assistant", runId, streaming: false, text: "   \n " },
    ]);
    const finalized = serializeTaskProgressMessageSummary([
      { id: MessageId.make("m1"), role: "assistant", runId, streaming: false, text: "Done" },
    ]);
    const duplicateRunFinal = serializeTaskProgressMessageSummary([
      { id: MessageId.make("m1"), role: "assistant", runId, streaming: false, text: "Done" },
      { id: MessageId.make("m2"), role: "assistant", runId, streaming: false, text: "More" },
    ]);
    const withWake = serializeTaskProgressMessageSummary([
      { id: MessageId.make("m1"), role: "assistant", runId, streaming: false, text: "Done" },
      {
        id: MessageId.make("wake-1"),
        role: "user",
        runId: null,
        streaming: false,
        text: "Wake",
        delegatedCompletion: { parentRunId: runId },
      },
    ]);
    expect(streamingA).toBe("");
    expect(streamingB).toBe(streamingA);
    expect(blankFinal).toBe(streamingA);
    expect(finalized).not.toBe(streamingA);
    expect(duplicateRunFinal).toBe(finalized);
    expect(withWake).not.toBe(finalized);
  });

  it("keeps unfinished 1/4 plan active across turns, promotes first pending step while running, and degrades on stop", () => {
    const followUp = {
      ...run,
      id: RunId.make("follow-up-run"),
      userMessageId: MessageId.make("follow-up-msg"),
      status: "running" as const,
      completedAt: null,
    };
    const pendingOnlyPlan = dynamicTool("tp-pending", 10, "task_plan", {
      steps: [
        { id: "1", title: "Audit", status: "completed" },
        { id: "2", title: "Implement", status: "pending" },
        { id: "3", title: "Verify", status: "pending" },
        { id: "4", title: "Report", status: "pending" },
      ],
    });
    const pendingIndex = indexTaskProgress(
      {
        plans: [],
        runs: [run, followUp],
        subagents: [],
        nodes: [node("tp-pending")],
        turnItems: [pendingOnlyPlan],
      },
      "showAll",
    );
    const activePromoted = pendingIndex.forRun(followUp.id, "running", null);
    expect(activePromoted?.previousPlan).toBeUndefined();
    expect(activePromoted?.status).toBe("running");
    expect(activePromoted?.plan?.steps.map((s) => s.status)).toEqual([
      "completed",
      "in_progress",
      "pending",
      "pending",
    ]);
    expect(activePromoted?.steps.map((s) => s.status)).toEqual([
      "completed",
      "running",
      "pending",
      "pending",
    ]);
    expect(pendingIndex.forMessage(followUp.userMessageId, RunId.make("later"))).toBeNull();

    for (const terminalStatus of ["completed", "interrupted", "failed", "cancelled"] as const) {
      const stopped = pendingIndex.forRun(followUp.id, terminalStatus, null);
      expect(stopped?.previousPlan).toBe(true);
      expect(stopped?.plan?.steps.map((s) => s.status)).toEqual([
        "completed",
        "pending",
        "pending",
        "pending",
      ]);
    }

    const explicitPlan = dynamicTool("tp-explicit", 10, "task_plan", {
      steps: [
        { id: "1", title: "Audit", status: "completed" },
        { id: "2", title: "Implement", status: "in_progress" },
        { id: "3", title: "Verify", status: "pending" },
        { id: "4", title: "Report", status: "pending" },
      ],
    });
    const explicitIndex = indexTaskProgress(
      {
        plans: [],
        runs: [{ ...run, status: "interrupted" as const }, followUp],
        subagents: [],
        nodes: [node("tp-explicit")],
        turnItems: [explicitPlan],
      },
      "showAll",
    );
    const activeExplicit = explicitIndex.forRun(followUp.id, "running", null);
    expect(activeExplicit?.previousPlan).toBeUndefined();
    expect(activeExplicit?.plan?.steps.map((s) => s.status)).toEqual([
      "completed",
      "in_progress",
      "pending",
      "pending",
    ]);
    expect(explicitIndex.forRun(followUp.id, "completed", null)?.previousPlan).toBe(true);
  });

  it("unwraps historical coop_tool_call plan items and preserves stopped TodoWrite entries", () => {
    const gatewayCreate = dynamicTool("gw-1", 10, "mcp__coop-code__coop_tool_call", {
      tool: "task_plan",
      args: {
        steps: [
          { id: "1", title: "Inspect", status: "completed" },
          { id: "2", title: "Patch", status: "pending" },
        ],
      },
    });
    const gatewayMerge = dynamicTool("gw-2", 20, "coop-code.coop_tool_call", {
      tool: "coop-code/task_plan",
      args: {
        mode: "merge",
        steps: [{ id: "2", status: "in_progress" }],
      },
    });
    const replayed = indexTaskProgress(
      {
        plans: [],
        runs: [run],
        subagents: [],
        nodes: [node("gw-1"), node("gw-2")],
        turnItems: [gatewayCreate, gatewayMerge],
      },
      "showAll",
    ).forRun(runId, "running", null);
    expect(replayed?.activity).toBeNull();
    expect(replayed?.plan?.steps).toEqual([
      { id: "1", title: "Inspect", status: "completed" },
      { id: "2", title: "Patch", status: "in_progress" },
    ]);
    expect(extractTaskPlanToolSummary(gatewayCreate)).toBe("Patch (1/2)");

    const todoItem = dynamicTool("tw-cancel", 30, "TodoWrite", {
      todos: [
        { id: "1", content: "Inspect", status: "completed" },
        { id: "2", content: "Dropped UK", status: "cancelled" },
        { id: "3", content: "Dropped US", status: "canceled" },
        { id: "4", content: "Ship fix", status: "in_progress" },
      ],
    });
    const plan = deriveTaskPlanState({ turnItems: [todoItem] });
    expect(plan.steps).toEqual([
      { id: "1", title: "Inspect", status: "completed" },
      { id: "2", title: "Dropped UK", status: "stopped" },
      { id: "3", title: "Dropped US", status: "stopped" },
      { id: "4", title: "Ship fix", status: "in_progress" },
    ]);
    expect(extractTaskPlanToolSummary(todoItem)).toBe("Ship fix (1/4)");
  });

  it("restores historical Run update_steps checklists, filters skipped, and preserves failed steps", () => {
    const updateStepsItem = dynamicTool("us-1", 10, "Run update_steps", {
      steps: [
        { title: "Inspect logs", status: "done" },
        { title: "Optional cleanup", status: "skipped" },
        { title: "Apply patch", status: "failed" },
        { title: "Run tests", status: "pending" },
      ],
    });
    const indexed = indexTaskProgress(
      {
        plans: [],
        runs: [run],
        subagents: [],
        nodes: [node("us-1")],
        turnItems: [updateStepsItem],
      },
      "showAll",
    );

    const completed = indexed.forRun(runId, "completed", null);
    expect(completed?.plan?.steps).toEqual([
      { id: "1", title: "Inspect logs", status: "completed" },
      { id: "3", title: "Apply patch", status: "failed" },
      { id: "4", title: "Run tests", status: "pending" },
    ]);
    expect(completed?.steps).toEqual([
      { id: "1", text: "Inspect logs", status: "completed" },
      { id: "3", text: "Apply patch", status: "failed" },
      { id: "4", text: "Run tests", status: "pending" },
    ]);

    const settledFromWaiting = indexTaskProgress(
      {
        plans: [],
        runs: [{ ...run, status: "waiting" as const, completedAt: at(30) }],
        subagents: [],
        nodes: [node("us-1")],
        turnItems: [updateStepsItem],
      },
      "showAll",
    ).forRun(runId, "waiting", null);
    expect(settledFromWaiting?.status).toBe("completed");
    expect(settledFromWaiting?.plan?.steps.map((s) => s.status)).toEqual([
      "completed",
      "failed",
      "pending",
    ]);

    const onlyFailedLive = indexTaskProgress(
      {
        plans: [],
        runs: [{ ...run, status: "running" as const, completedAt: null }],
        subagents: [],
        nodes: [node("us-f")],
        turnItems: [
          dynamicTool("us-f", 10, "update_steps", {
            steps: [
              { title: "Step 1", status: "done" },
              { title: "Step 2", status: "failed" },
            ],
          }),
        ],
      },
      "showAll",
    ).forRun(runId, "running", null);
    expect(onlyFailedLive?.plan?.steps.map((s) => s.status)).toEqual(["completed", "failed"]);
    expect(onlyFailedLive?.steps.map((s) => s.status)).toEqual(["completed", "failed"]);

    const clearedBySkip = deriveTaskPlanState({
      turnItems: [
        updateStepsItem,
        dynamicTool("us-2", 20, "update_steps", {
          steps: [{ title: "All dropped", status: "skipped" }],
        }),
      ],
    });
    expect(clearedBySkip.steps).toEqual([]);
  });

  it("merges cross-run mode:merge plan updates onto the earlier unfinished checklist without truncating", () => {
    const run1 = {
      ...run,
      id: RunId.make("chain-1"),
      userMessageId: MessageId.make("chain-msg-1"),
      status: "waiting" as const,
      completedAt: null,
    };
    const run2 = {
      ...run,
      id: RunId.make("chain-2"),
      userMessageId: MessageId.make("chain-msg-2"),
      manualContinuationOfRunId: run1.id,
      status: "running" as const,
      completedAt: null,
    };
    const run3 = {
      ...run,
      id: RunId.make("chain-3"),
      userMessageId: MessageId.make("chain-msg-3"),
      manualContinuationOfRunId: run2.id,
      status: "running" as const,
      completedAt: null,
    };
    const initialPlan = dynamicTool(
      "c-plan-1",
      10,
      "task_plan",
      {
        mode: "replace",
        steps: [
          { id: "1", title: "Inspect", status: "completed" },
          { id: "2", title: "Patch", status: "in_progress" },
          { id: "3", title: "Test", status: "pending" },
          { id: "4", title: "Report", status: "pending" },
        ],
      },
      { runId: run1.id },
    );
    const mergeStep2 = dynamicTool(
      "c-plan-2",
      20,
      "task_plan",
      {
        mode: "merge",
        steps: [{ id: "2", status: "completed" }],
      },
      { runId: run2.id },
    );
    const mergeStep3 = dynamicTool(
      "c-plan-3",
      30,
      "task_plan",
      {
        mode: "merge",
        steps: [{ id: "3", status: "failed" }],
      },
      { runId: run3.id },
    );
    const index = indexTaskProgress(
      {
        plans: [],
        runs: [run1, run2, run3],
        subagents: [],
        nodes: [node("c-plan-1"), node("c-plan-2"), node("c-plan-3")],
        turnItems: [initialPlan, mergeStep2, mergeStep3],
      },
      "showAll",
    );
    const atRun3 = index.forRun(run3.id, "completed", null);
    expect(atRun3?.plan?.steps).toEqual([
      { id: "1", title: "Inspect", status: "completed" },
      { id: "2", title: "Patch", status: "completed" },
      { id: "3", title: "Test", status: "failed" },
      { id: "4", title: "Report", status: "pending" },
    ]);
    expect(index.forRun(run2.id, "completed", null)?.plan?.steps).toEqual([
      { id: "1", title: "Inspect", status: "completed" },
      { id: "2", title: "Patch", status: "completed" },
      { id: "3", title: "Test", status: "pending" },
      { id: "4", title: "Report", status: "pending" },
    ]);

    // Exercises >16 unsorted snapshot sorting in both planSnapshots and deriveTaskPlanState.
    const bulkPlanId = PlanId.make("bulk-plan");
    const reversedSnaps = Array.from({ length: 20 }, (_, i) => {
      const idx = 20 - i;
      return {
        ...snapshot(`bulk-${idx}`, idx * 5, [
          {
            id: "1",
            text: `Milestone ${idx}`,
            status: idx === 20 ? ("completed" as const) : ("running" as const),
          },
        ]),
        planId: bulkPlanId,
        runId: run1.id,
      };
    });
    const bulkProgress = indexTaskProgress(
      {
        plans: [],
        runs: [run1],
        subagents: [],
        nodes: reversedSnaps.map((s) => node(s.nodeId)),
        turnItems: reversedSnaps,
      },
      "showAll",
    ).forRun(run1.id, "completed", null);
    expect(bulkProgress?.steps).toEqual([{ id: "1", text: "Milestone 20", status: "completed" }]);

    // Does not merge across freshContext or rolled_back boundaries.
    const freshRun = { ...run2, id: RunId.make("fresh-merge"), freshContext: true };
    const freshMerge = { ...mergeStep2, id: TurnItemId.make("fm-1"), runId: freshRun.id };
    const freshRes = indexTaskProgress(
      {
        plans: [],
        runs: [run1, freshRun],
        subagents: [],
        nodes: [node("c-plan-1"), node("fm-1")],
        turnItems: [initialPlan, freshMerge],
      },
      "showAll",
    ).forRun(freshRun.id, "completed", null);
    expect(freshRes).toBeNull();

    const rolledBackRes = indexTaskProgress(
      {
        plans: [],
        runs: [{ ...run1, status: "rolled_back" as const }, run2],
        subagents: [],
        nodes: [node("c-plan-1"), node("c-plan-2")],
        turnItems: [initialPlan, mergeStep2],
      },
      "showAll",
    ).forRun(run2.id, "completed", null);
    expect(rolledBackRes).toBeNull();
  });

  it("isolates sidechain metadata variants and drives app-owned and native child thread plan lifecycles", () => {
    const parentPlan = dynamicTool("sc-parent", 10, "task_plan", {
      steps: [
        { id: "1", title: "Parent step 1", status: "in_progress" },
        { id: "2", title: "Parent step 2", status: "pending" },
      ],
    });
    const sidechainItems = [
      dynamicTool("sc-1", 15, "task_plan", {
        isSidechain: true,
        steps: [{ id: "1", title: "Sidechain direct", status: "completed" }],
      }),
      dynamicTool("sc-2", 16, "TodoWrite", {
        _meta: { is_sidechain: true },
        todos: [{ id: "1", content: "Sidechain meta", status: "completed" }],
      }),
      dynamicTool("sc-3", 17, "task_plan", {
        metadata: { parentToolUseId: "toolu_parent" },
        steps: [{ id: "1", title: "Sidechain camel", status: "completed" }],
      }),
      dynamicTool("sc-4", 18, "mcp__coop-code__coop_tool_call", {
        tool: "task_plan",
        args: {
          parent_tool_use_id: "toolu_gateway",
          steps: [{ id: "1", title: "Sidechain gateway", status: "completed" }],
        },
      }),
    ];
    const parentIndexed = indexTaskProgress(
      {
        plans: [],
        runs: [run],
        subagents: [],
        nodes: [node("sc-parent"), ...sidechainItems.map((item) => node(item.id))],
        turnItems: [parentPlan, ...sidechainItems],
      },
      "showAll",
    ).forRun(runId, "running", null);
    expect(parentIndexed?.plan?.steps).toEqual([
      { id: "1", title: "Parent step 1", status: "in_progress" },
      { id: "2", title: "Parent step 2", status: "pending" },
    ]);

    const childRun = { ...run, status: "running" as const, completedAt: null };
    const childCreate = dynamicTool("ch-1", 10, "task_plan", {
      steps: [
        { id: "1", title: "Inspect child target", status: "pending" },
        { id: "2", title: "汇报子线程结果", status: "pending" },
      ],
    });
    const childLive = indexTaskProgress(
      {
        plans: [],
        runs: [childRun],
        subagents: [],
        nodes: [node("ch-1")],
        turnItems: [childCreate],
      },
      "showAll",
      false,
      true,
    ).forRun(runId, "running", null);
    expect(childLive?.phase).toBeUndefined();
    expect(childLive?.previousPlan).toBeUndefined();
    expect(childLive?.plan?.steps.map((step) => step.status)).toEqual(["in_progress", "pending"]);
    expect(childLive?.steps.map((step) => step.status)).toEqual(["running", "pending"]);

    const childMerge = dynamicTool("ch-2", 20, "task_plan", {
      mode: "merge",
      steps: [{ id: "1", status: "in_progress" }],
    });
    const childDone = indexTaskProgress(
      {
        plans: [],
        runs: [run],
        subagents: [],
        nodes: [node("ch-1"), node("ch-2")],
        turnItems: [childCreate, childMerge],
        messages: [
          {
            id: MessageId.make("ch-final"),
            role: "assistant",
            runId,
            streaming: false,
            text: "Child completed.",
          },
        ],
      },
      "showAll",
      false,
      true,
    ).forRun(runId, "completed", null);
    expect(childDone?.phase).toBeUndefined();
    expect(childDone?.plan?.steps.map((step) => step.status)).toEqual(["completed", "completed"]);
    expect(childDone?.steps.map((step) => step.status)).toEqual(["completed", "completed"]);

    const nativeRootId = NodeId.make("native-root");
    const nativeTurnId = ProviderTurnId.make("native-turn");
    const nativeRoot = {
      ...node("native-root"),
      id: nativeRootId,
      rootNodeId: nativeRootId,
      parentNodeId: null,
      runId: null,
      kind: "root_turn" as const,
      providerTurnId: nativeTurnId,
      completedAt: null,
    };
    const nativeTodo = dynamicTool(
      "native-todo",
      15,
      "TodoWrite",
      {
        todos: [
          { id: "1", content: "Scan diff", status: "completed" },
          { id: "2", content: "Patch tests", status: "in_progress" },
        ],
      },
      { runId: null, providerTurnId: nativeTurnId },
    );
    const nativeTodoNode = {
      ...node("native-todo", nativeRootId),
      rootNodeId: nativeRootId,
      runId: null,
      providerTurnId: nativeTurnId,
    };
    const nativeIndex = indexTaskProgress(
      {
        plans: [],
        runs: [],
        subagents: [],
        nodes: [nativeRoot, nativeTodoNode],
        turnItems: [nativeTodo],
      },
      "showAll",
      true,
      true,
    );
    expect(nativeIndex.forRun(null, "running", null)?.steps).toEqual([
      { id: "1", text: "Scan diff", status: "completed" },
      { id: "2", text: "Patch tests", status: "running" },
    ]);
    expect(nativeIndex.forRun(null, "completed", null)?.steps).toEqual([
      { id: "1", text: "Scan diff", status: "completed" },
      { id: "2", text: "Patch tests", status: "completed" },
    ]);
  });

  it("closes out cross-run follow-up merges, TaskUpdate deletions, and skipped TodoWrite without leaking stale plans", () => {
    const r1 = { ...run, id: RunId.make("close-1"), userMessageId: MessageId.make("close-m1") };
    const r2 = { ...run, id: RunId.make("close-2"), userMessageId: MessageId.make("close-m2") };
    const r3 = {
      ...run,
      id: RunId.make("close-3"),
      userMessageId: MessageId.make("close-m3"),
      status: "running" as const,
      completedAt: null,
    };
    const r1Plan = dynamicTool(
      "cl-1",
      10,
      "task_plan",
      {
        steps: [
          { id: "1", title: "Audit code", status: "completed" },
          { id: "2", title: "Fix bug", status: "pending" },
          { id: "3", title: "总结改动", status: "pending" },
        ],
      },
      { runId: r1.id },
    );
    const r2Merge = dynamicTool(
      "cl-2",
      20,
      "task_plan",
      {
        mode: "merge",
        steps: [{ id: "2", status: "in_progress" }],
      },
      { runId: r2.id },
    );
    const mergedIndex = indexTaskProgress(
      {
        plans: [],
        runs: [r1, r2, r3],
        subagents: [],
        nodes: [node("cl-1"), node("cl-2")],
        turnItems: [r1Plan, r2Merge],
        messages: [
          {
            id: MessageId.make("cl-final-2"),
            role: "assistant",
            runId: r2.id,
            streaming: false,
            text: "Summary ready.",
          },
        ],
      },
      "showAll",
    );
    const r2Done = mergedIndex.forRun(r2.id, "completed", null);
    expect(r2Done?.previousPlan).toBeUndefined();
    expect(r2Done?.plan?.steps.map((step) => step.status)).toEqual([
      "completed",
      "completed",
      "completed",
    ]);
    expect(r2Done?.steps.map((step) => step.status)).toEqual([
      "completed",
      "completed",
      "completed",
    ]);
    expect(mergedIndex.forRun(r3.id, "running", null)).toBeNull();

    const tc1 = dynamicTool(
      "tu-c1",
      10,
      "TaskCreate",
      { subject: "Write parser" },
      { runId: r1.id },
    );
    const tc2 = dynamicTool(
      "tu-c2",
      11,
      "TaskCreate",
      { subject: "Drop obsolete" },
      { runId: r1.id },
    );
    const tu1 = dynamicTool(
      "tu-u1",
      20,
      "TaskUpdate",
      { taskId: "1", status: "completed" },
      { runId: r2.id },
    );
    const tu2 = dynamicTool(
      "tu-u2",
      21,
      "TaskUpdate",
      { taskId: "2", status: "deleted" },
      { runId: r2.id },
    );
    const taskUpdateIndex = indexTaskProgress(
      {
        plans: [],
        runs: [r1, r2, r3],
        subagents: [],
        nodes: [node("tu-c1"), node("tu-c2"), node("tu-u1"), node("tu-u2")],
        turnItems: [tc1, tc2, tu1, tu2],
      },
      "showAll",
    );
    expect(taskUpdateIndex.forRun(r2.id, "completed", null)?.plan?.steps).toEqual([
      { id: "1", title: "Write parser", status: "completed" },
    ]);
    expect(taskUpdateIndex.forRun(r3.id, "running", null)).toBeNull();

    const twActive = dynamicTool("tw-a", 10, "TodoWrite", {
      todos: [{ id: "1", content: "Old task", status: "in_progress" }],
    });
    const twCleared = dynamicTool("tw-b", 20, "TodoWrite", {
      todos: [{ id: "1", content: "Old task", status: "skipped" }],
    });
    expect(deriveTaskPlanState({ turnItems: [twActive, twCleared] }).steps).toEqual([]);
    expect(extractTaskPlanToolSummary(twCleared)).toBe("Task plan");
    expect(
      indexTaskProgress(
        {
          plans: [],
          runs: [run],
          subagents: [],
          nodes: [node("tw-a"), node("tw-b")],
          turnItems: [twActive, twCleared],
        },
        "showAll",
      ).forRun(runId, "completed", null),
    ).toBeNull();
  });

  it("guards completion closeout for non-summary tails, multiple pending steps, failed steps, and streaming reasoning", () => {
    const nonSummaryTail = deriveTaskPlanState({
      turnItems: [
        dynamicTool("cg-1", 10, "task_plan", {
          steps: [
            { id: "1", title: "Patch module", status: "in_progress" },
            { id: "2", title: "Deploy to production", status: "pending" },
          ],
        }),
      ],
      runStatus: "completed",
      isStreaming: false,
      hasFinalAssistantText: true,
    });
    expect(nonSummaryTail.steps.map((step) => step.status)).toEqual(["completed", "pending"]);

    const twoPendingWithSummary = deriveTaskPlanState({
      turnItems: [
        dynamicTool("cg-2", 10, "task_plan", {
          steps: [
            { id: "1", title: "Inspect", status: "completed" },
            { id: "2", title: "Run checks", status: "pending" },
            { id: "3", title: "Summarize results", status: "pending" },
          ],
        }),
      ],
      runStatus: "completed",
      isStreaming: false,
      hasFinalAssistantText: true,
    });
    expect(twoPendingWithSummary.steps.map((step) => step.status)).toEqual([
      "completed",
      "pending",
      "pending",
    ]);

    const failedAndStreaming = deriveTaskPlanState({
      turnItems: [
        dynamicTool("cg-3", 10, "task_plan", {
          steps: [
            { id: "1", title: "Build target", status: "failed" },
            { id: "2", title: "Retry patch", status: "in_progress" },
          ],
        }),
        {
          ...base("cg-stream", 15),
          type: "reasoning" as const,
          status: "running" as const,
          streaming: true,
          completedAt: null,
        },
      ],
      runStatus: "completed",
      hasFinalAssistantText: true,
    });
    expect(failedAndStreaming.steps.map((step) => step.status)).toEqual(["failed", "in_progress"]);
  });

  it("never turns delegate_task calls into fallback plan steps", () => {
    const delegateCalls = [
      dynamicTool(
        "dt-1",
        10,
        "delegate_task",
        { display_title: "Audit API", title: "Audit API" },
        { status: "completed" },
      ),
      dynamicTool(
        "dt-2",
        11,
        "mcp__coop-code__delegate_task",
        { display_title: "Audit UI", title: "Audit UI" },
        { status: "running" },
      ),
      dynamicTool(
        "dt-3",
        12,
        "coop-code/delegate_task",
        { title: "Audit tests" },
        { status: "running" },
      ),
    ];
    expect(deriveTaskPlanState({ turnItems: delegateCalls }).steps).toEqual([]);
    const indexed = indexTaskProgress(
      {
        plans: [],
        runs: [{ ...run, status: "running", completedAt: null }],
        subagents: [makeChild("sub-1", "completed", at(15)), makeChild("sub-2", "running", null)],
        nodes: delegateCalls.map((item) => node(item.id)),
        turnItems: delegateCalls,
      },
      "showAll",
    ).forRun(runId, "running", null);
    expect(indexed?.steps).toEqual([]);
    expect(indexed?.plan?.steps).toEqual([]);
    expect(indexed?.subagents).toHaveLength(2);
  });

  it("recovers unfinished active plans from source.plans after 75-item history trimming and completes across turns", () => {
    const trimmedRunId = RunId.make("trimmed-r1");
    const activeRun = {
      ...run,
      id: RunId.make("window-r2"),
      userMessageId: MessageId.make("window-m2"),
      status: "running" as const,
      completedAt: null,
    };
    const nextRun = {
      ...run,
      id: RunId.make("window-r3"),
      userMessageId: MessageId.make("window-m3"),
      status: "running" as const,
      completedAt: null,
    };
    const retainedActive = {
      id: PlanId.make("trimmed-active"),
      nodeId: NodeId.make("trimmed-node"),
      threadId,
      runId: trimmedRunId,
      kind: "todo_list" as const,
      status: "active" as const,
      steps: [
        { id: "1", text: "Inspect backend", status: "completed" as const },
        { id: "2", text: "Implement UI", status: "pending" as const },
        { id: "3", text: "Verify tests", status: "pending" as const },
      ],
    };
    const trimmedWindowItems = Array.from({ length: 75 }, (_, i) => ({
      ...command(`trim-cmd-${i}`, 100 + i),
      runId: activeRun.id,
    }));
    const carriedIndex = indexTaskProgress(
      {
        plans: [retainedActive],
        runs: [activeRun],
        subagents: [],
        nodes: trimmedWindowItems.map((item) => ({ ...node(item.id), runId: activeRun.id })),
        turnItems: trimmedWindowItems,
      },
      "showAll",
    );
    const carriedLive = carriedIndex.forRun(activeRun.id, "running", null);
    expect(carriedLive?.previousPlan).toBeUndefined();
    expect(carriedLive?.plan?.steps).toEqual([
      { id: "1", title: "Inspect backend", status: "completed" },
      { id: "2", title: "Implement UI", status: "in_progress" },
      { id: "3", title: "Verify tests", status: "pending" },
    ]);
    expect(carriedIndex.forRun(activeRun.id, "completed", null)?.previousPlan).toBe(true);

    // Completing remaining steps via cross-turn merge closes the checklist and retires it on r3.
    const mergeComplete = dynamicTool(
      "trim-merge-done",
      200,
      "task_plan",
      {
        mode: "merge",
        steps: [
          { id: "2", status: "completed" },
          { id: "3", status: "completed" },
        ],
      },
      { runId: activeRun.id },
    );
    const completedIndex = indexTaskProgress(
      {
        plans: [retainedActive],
        runs: [{ ...activeRun, status: "completed", completedAt: at(210) }, nextRun],
        subagents: [],
        nodes: [{ ...node("trim-merge-done"), runId: activeRun.id }],
        turnItems: [mergeComplete],
      },
      "showAll",
    );
    expect(
      completedIndex.forRun(activeRun.id, "completed", null)?.plan?.steps.map((s) => s.status),
    ).toEqual(["completed", "completed", "completed"]);
    expect(completedIndex.forRun(nextRun.id, "running", null)).toBeNull();

    // Fresh context still drops the trimmed active plan.
    const freshIndex = indexTaskProgress(
      {
        plans: [retainedActive],
        runs: [{ ...activeRun, freshContext: true }],
        subagents: [],
        nodes: [],
        turnItems: [],
      },
      "showAll",
    );
    expect(freshIndex.forRun(activeRun.id, "running", null)).toBeNull();
  });

  it("safely recovers historically mis-marked last unfinished superseded plan while excluding replacements and clears", () => {
    const oldRunId = RunId.make("hist-old-run");
    const followUp = {
      ...run,
      id: RunId.make("hist-follow-up"),
      userMessageId: MessageId.make("hist-follow-msg"),
      status: "running" as const,
      completedAt: null,
    };
    const unfinishedSuperseded = {
      id: PlanId.make("hist-sup-1"),
      nodeId: NodeId.make("hist-node-1"),
      threadId,
      runId: oldRunId,
      kind: "todo_list" as const,
      status: "superseded" as const,
      steps: [
        { id: "1", text: "Audit schema", status: "completed" as const },
        { id: "2", text: "Wire UI", status: "pending" as const },
      ],
    };
    const laterSuperseded = {
      ...unfinishedSuperseded,
      id: PlanId.make("hist-sup-2"),
      nodeId: NodeId.make("hist-node-2"),
      steps: [
        { id: "a", text: "New task A", status: "completed" as const },
        { id: "b", text: "New task B", status: "pending" as const },
      ],
    };

    // Recover last unfinished superseded plan when snapshots were trimmed.
    const recovered = indexTaskProgress(
      {
        plans: [unfinishedSuperseded, laterSuperseded],
        runs: [followUp],
        subagents: [],
        nodes: [],
        turnItems: [],
      },
      "showAll",
    ).forRun(followUp.id, "running", null);
    expect(recovered?.steps.map((s) => s.text)).toEqual(["New task A", "New task B"]);
    expect(recovered?.plan?.steps.map((s) => s.status)).toEqual(["completed", "in_progress"]);

    // Exclude true replacement by a completed plan (even when plan_id ordering puts completed first).
    const replacementCompleted = {
      ...unfinishedSuperseded,
      id: PlanId.make("aaa-completed"),
      runId: RunId.make("hist-replaced-run"),
      status: "completed" as const,
      steps: [{ id: "done", text: "Finished replacement", status: "completed" as const }],
    };
    expect(
      indexTaskProgress(
        {
          plans: [replacementCompleted, unfinishedSuperseded],
          runs: [followUp],
          subagents: [],
          nodes: [],
          turnItems: [],
        },
        "showAll",
      ).forRun(followUp.id, "running", null),
    ).toBeNull();

    // Exclude explicit clear via empty steps on the superseded plan.
    const clearedPlan = { ...unfinishedSuperseded, id: PlanId.make("hist-cleared"), steps: [] };
    expect(
      indexTaskProgress(
        {
          plans: [unfinishedSuperseded, clearedPlan],
          runs: [followUp],
          subagents: [],
          nodes: [],
          turnItems: [],
        },
        "showAll",
      ).forRun(followUp.id, "running", null),
    ).toBeNull();

    // A stopped checklist stays visible on its own run but cannot revive a superseded plan.
    const inRunSuperseded = { ...unfinishedSuperseded, runId };
    const stoppedTodo = dynamicTool("sup-clear", 30, "TodoWrite", {
      todos: [{ id: "1", content: "Wire UI", status: "cancelled" }],
    });
    const stoppedIndex = indexTaskProgress(
      {
        plans: [inRunSuperseded],
        runs: [run, followUp],
        subagents: [],
        nodes: [node("sup-clear")],
        turnItems: [stoppedTodo],
      },
      "showAll",
    );
    expect(stoppedIndex.forRun(runId, "completed", null)?.plan?.steps).toEqual([
      { id: "1", title: "Wire UI", status: "stopped" },
    ]);
    expect(stoppedIndex.forRun(followUp.id, "running", null)).toBeNull();

    // Exclude superseded plans whose steps are already all completed.
    const allDoneSuperseded = {
      ...unfinishedSuperseded,
      steps: [{ id: "1", text: "Done", status: "completed" as const }],
    };
    expect(
      indexTaskProgress(
        {
          plans: [allDoneSuperseded],
          runs: [followUp],
          subagents: [],
          nodes: [],
          turnItems: [],
        },
        "showAll",
      ).forRun(followUp.id, "running", null),
    ).toBeNull();
  });

  it("propagates run launchPhase across queued_for_slot, rate_limited_backoff, and starting without leaking to terminal or historical cards", () => {
    for (const launchPhase of ["queued_for_slot", "rate_limited_backoff", "starting"] as const) {
      const liveRun = {
        ...run,
        status: launchPhase === "starting" ? ("starting" as const) : ("queued" as const),
        launchPhase,
        completedAt: null,
      };
      const indexed = indexTaskProgress(
        {
          plans: [],
          runs: [liveRun],
          subagents: [],
          nodes: [],
          turnItems: [],
        },
        "showAll",
      );
      const liveProgress = indexed.forRun(runId, liveRun.status, null);
      expect(liveProgress?.launchPhase).toBe(launchPhase);
      expect(liveProgress?.phase).toBeUndefined();

      // Terminal status clears launchPhase even if a stale field remained on the run record.
      expect(indexed.forRun(runId, "completed", null)).toBeNull();
    }

    const settledRun = {
      ...run,
      status: "completed" as const,
      launchPhase: "starting" as const,
      completedAt: at(30),
    };
    const nextRun = {
      ...run,
      id: RunId.make("after-launch"),
      userMessageId: MessageId.make("after-launch-msg"),
      status: "running" as const,
      completedAt: null,
    };
    const histTodo = snapshot("launch-hist", 10, [
      { id: "1", text: "Completed step", status: "completed" as const },
    ]);
    const historicalIndex = indexTaskProgress(
      {
        plans: [],
        runs: [settledRun, nextRun],
        subagents: [],
        nodes: [node("launch-hist")],
        turnItems: [histTodo],
      },
      "showAll",
    );
    expect(historicalIndex.forMessage(messageId, nextRun.id)?.launchPhase).toBeUndefined();
  });
});
