import { UserInputQuestion } from "./providerRuntime.ts";
import { describe, expect, it } from "@effect/vitest";
import * as DateTime from "effect/DateTime";
import * as Schema from "effect/Schema";

import {
  CommandId,
  EnvironmentId,
  NodeId,
  OrchestratorMcpDelegateTaskInput,
  ProviderDriverKind,
  RunAttemptId,
  RuntimeRequestId,
  ScheduledTaskId,
  ThreadId,
  TrimmedNonEmptyString,
} from "./index.ts";
import {
  isLiveSubagentShell,
  latestProviderTurnForAttempt,
  OrchestrationV2CheckpointFileSummary,
  type OrchestrationV2InternalCommand,
  OrchestrationV2PlanStep,
  OrchestrationV2ProviderCapabilities,
  OrchestrationV2ProviderThread,
  OrchestrationV2ProviderThreadJson,
  OrchestrationV2ProviderTurn,
  OrchestrationV2ThreadTelemetry,
  OrchestrationV2RpcSchemas,
  OrchestrationV2RuntimeRequest,
  OrchestrationV2RuntimeRequestJson,
  OrchestrationV2Subagent,
  OrchestrationV2ThreadShellJson,
  OrchestrationV2SubagentJson,
  OrchestrationV2ThreadHistoryPage,
  OrchestrationV2TurnItem,
  OrchestrationV2TurnItemJson,
  withMessageSenderNote,
} from "./orchestrationV2.ts";

const now = DateTime.makeUnsafe("2026-04-20T00:00:00.000Z");

const decodeQuestion = Schema.decodeUnknownSync(UserInputQuestion);
const decodeLive = Schema.decodeUnknownSync(OrchestrationV2TurnItem);
const decodeOrchestrationV2TurnItemJson = Schema.decodeUnknownSync(OrchestrationV2TurnItemJson);
const encodeOrchestrationV2TurnItemJson = Schema.encodeSync(OrchestrationV2TurnItemJson);
const decodeOrchestrationV2Subagent = Schema.decodeUnknownSync(OrchestrationV2Subagent);
const decodeOrchestrationV2SubagentJson = Schema.decodeSync(OrchestrationV2SubagentJson);
const decodeCheckpointFileSummary = Schema.decodeSync(OrchestrationV2CheckpointFileSummary);
const encodeOrchestrationV2SubagentJson = Schema.encodeSync(OrchestrationV2SubagentJson);
const decodeOrchestrationV2ProviderThreadJson = Schema.decodeUnknownSync(
  OrchestrationV2ProviderThreadJson,
);
const encodeOrchestrationV2ProviderThreadJson = Schema.encodeSync(
  OrchestrationV2ProviderThreadJson,
);
const decodeOrchestrationV2ProviderThread = Schema.decodeUnknownSync(OrchestrationV2ProviderThread);
const decodeOrchestrationV2ProviderCapabilities = Schema.decodeUnknownSync(
  OrchestrationV2ProviderCapabilities,
);
const decodeOrchestrationV2PlanStep = Schema.decodeUnknownSync(OrchestrationV2PlanStep);
const encodeOrchestrationV2PlanStep = Schema.encodeSync(OrchestrationV2PlanStep);
const encodeProviderTurn = Schema.encodeSync(OrchestrationV2ProviderTurn);
const decodeTelemetry = Schema.decodeSync(OrchestrationV2ThreadTelemetry);

describe("orchestration V2 contracts", () => {
  it("round-trips question constraints across provider, live and stored items", () => {
    const question = {
      id: "animal",
      header: "Animals",
      question: "Which animals?",
      options: [
        { label: "Cat", description: "", value: "cat" },
        { label: "Other", description: "", isOther: true },
      ],
      multiSelect: true,
      allowCustomAnswer: true,
      allowCustomAnswerWithOptions: false,
      minSelections: 1,
      maxSelections: 2,
      maxCustomLength: 500,
    };
    expect(decodeQuestion(question)).toEqual(question);
    const wire = {
      id: "item",
      type: "user_input_request",
      requestId: "request",
      threadId: "thread",
      runId: "run",
      nodeId: null,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 1,
      status: "waiting",
      title: null,
      startedAt: null,
      completedAt: null,
      updatedAt: "2026-04-20T00:00:00.000Z",
      questions: [question],
    };
    const stored = decodeOrchestrationV2TurnItemJson(wire);
    expect(encodeOrchestrationV2TurnItemJson(stored)).toEqual(wire);
    expect(decodeLive(stored)).toEqual(stored);
    for (const invalid of [{ minSelections: -1 }, { maxSelections: 1.5 }]) {
      const malformed = { ...question, ...invalid };
      expect(() => decodeQuestion(malformed)).toThrow();
      expect(() =>
        decodeOrchestrationV2TurnItemJson({ ...wire, questions: [malformed] }),
      ).toThrow();
    }
  });

  it("preserves ACP edit kinds through live and history decoding", () => {
    const wire = {
      id: "acp",
      type: "dynamic_tool",
      threadId: "thread",
      runId: "run",
      nodeId: null,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 1,
      status: "completed",
      title: null,
      startedAt: null,
      completedAt: null,
      updatedAt: "2026-04-20T00:00:00.000Z",
      toolName: null,
      kind: "edit",
      input: { locations: [{ path: "src/文件.ts" }] },
    };
    const item = decodeOrchestrationV2TurnItemJson(wire);
    expect(encodeOrchestrationV2TurnItemJson(item)).toEqual(wire);
    expect(decodeLive(item)).toMatchObject({ kind: "edit", input: wire.input });
  });

  it("preserves interrupt sources in live items and JSON history, including legacy results", () => {
    const result = {
      id: "interrupt",
      type: "run_interrupt_result",
      threadId: "thread",
      runId: "run",
      nodeId: null,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 1,
      status: "interrupted",
      title: null,
      startedAt: null,
      completedAt: null,
      updatedAt: "2026-04-20T00:00:00.000Z",
      message: "",
    };
    for (const interruptSource of ["user", "parent_cancel", "budget_guard", "system"]) {
      const wire = { ...result, interruptSource };
      const item = decodeOrchestrationV2TurnItemJson(wire);
      expect(encodeOrchestrationV2TurnItemJson(item)).toEqual(wire);
      expect(decodeLive(item)).toEqual(item);
    }
    expect(decodeLive(decodeOrchestrationV2TurnItemJson(result))).not.toHaveProperty(
      "interruptSource",
    );
    expect(() =>
      decodeOrchestrationV2TurnItemJson({ ...result, interruptSource: "unknown" }),
    ).toThrow();
  });

  it("retains sparse interrupted ledgers separately from context and compaction", () => {
    const usage = {
      usageScope: "main_agent",
      usageStatus: "partial",
      hasSubagents: true,
      outputTokens: 7,
      ttftMs: 43,
      outputDurationMs: 190,
      cacheCreationTokens: 9,
      compactionUsage: { inputTokens: 500, outputTokens: 55 },
      otherUsage: { inputTokens: 15, outputTokens: 2 },
    };
    const decode = Schema.decodeUnknownSync(OrchestrationV2ProviderTurn);
    const turn = {
      id: "turn-1",
      providerThreadId: "pt-1",
      nodeId: "node-1",
      runAttemptId: null,
      nativeTurnRef: null,
      ordinal: 1,
      status: "rolled_back",
      startedAt: null,
      completedAt: null,
      turnTokenUsage: usage,
    };
    expect(encodeProviderTurn(decode(turn))).toEqual(turn);
    for (const invalid of [{ ttftMs: -1 }, { outputDurationMs: 0.5 }, { totalCostUsd: Infinity }]) {
      expect(() => decode({ ...turn, turnTokenUsage: { ...usage, ...invalid } })).toThrow();
    }
    const telemetry = {
      turnCount: 1,
      stepCount: 2,
      totalInputTokens: 35,
      totalCachedInputTokens: 9,
      totalOutputTokens: 7,
      totalOutputDurationMs: 190,
      subagentInputTokens: 15,
      compactionUsage: usage.compactionUsage,
      skillUsages: [{ name: "repo:review", usageCount: 1, lastUsedAt: "2026-12-01T00:00:00Z" }],
    };
    expect(decodeTelemetry(telemetry)).toEqual(telemetry);
  });

  it("keeps parent review timestamps and attribution in stored and wire requests", () => {
    const request = {
      id: "request",
      nodeId: "node",
      providerTurnId: null,
      nativeRequestRef: null,
      kind: "command",
      status: "pending",
      responseCapability: { type: "local_approval" },
      createdAt: DateTime.formatIso(now),
      resolvedAt: null,
    };
    const review = { parentThreadId: "parent", updatedAt: DateTime.formatIso(now) };
    for (const codec of [
      OrchestrationV2RuntimeRequestJson,
      Schema.toCodecJson(OrchestrationV2RuntimeRequest),
    ]) {
      const decode = Schema.decodeUnknownSync(codec);
      const encode = Schema.encodeSync(codec);
      expect(encode(decode(request))).toEqual(request);
      for (const [status, resolvedBy] of [
        ["reviewing", "parent_agent"],
        ["escalated", "user"],
      ]) {
        const resolved = {
          ...request,
          status: "resolved",
          resolvedAt: DateTime.formatIso(now),
          parentReview: {
            ...review,
            status,
            ...(status === "escalated" ? { escalatedReason: "Needs input" } : {}),
          },
          resolvedBy,
          resolutionReason: "Allowed",
        };
        const decoded = decode(resolved);
        expect(decoded.parentReview?.updatedAt).toEqual(now);
        expect(encode(decoded)).toEqual(resolved);
      }
      expect(() => decode({ ...request, resolvedBy: "system" })).toThrow();
      expect(() => decode({ ...request, parentReview: { ...review, status: "done" } })).toThrow();
    }
  });

  it("allows a user takeover but rejects parent actions on the public RPC", () => {
    const decode = Schema.decodeUnknownSync(OrchestrationV2RpcSchemas.dispatchCommand.input);
    const takeover = {
      type: "runtime-request.parent-review.takeover",
      commandId: CommandId.make("takeover"),
      threadId: ThreadId.make("child"),
      requestId: RuntimeRequestId.make("request"),
    };
    expect(decode(takeover)).toEqual(takeover);
    const parent = { ...takeover, parentThreadId: ThreadId.make("parent") };
    const actions = [
      {
        ...parent,
        type: "runtime-request.parent-review.set",
        status: "escalated",
        escalatedReason: "Needs input",
      },
      { ...parent, type: "runtime-request.parent-respond", action: "approve", reason: "Allowed" },
    ] satisfies Array<OrchestrationV2InternalCommand>;
    for (const action of actions) {
      expect(() => decode(action)).toThrow();
    }
  });

  it("preserves optional approval delegation from MCP through task creation", () => {
    const decodeTask = Schema.decodeUnknownSync(OrchestratorMcpDelegateTaskInput);
    const decodeCommand = Schema.decodeUnknownSync(OrchestrationV2RpcSchemas.dispatchCommand.input);
    const task = { task: "Review changes" };
    const command = {
      type: "delegated_task.request",
      commandId: "request",
      createdBy: "agent",
      creationSource: "mcp",
      parentThreadId: "parent",
      parentRunId: "run",
      parentNodeId: "node",
      ...task,
      modelSelection: { instanceId: "codex", model: "gpt-5.4" },
      runtimeMode: "approval-required",
      interactionMode: "default",
    };
    expect(decodeTask(task)).not.toHaveProperty("approvalDelegation");
    expect(decodeCommand(command)).not.toHaveProperty("approvalDelegation");
    for (const approvalDelegation of ["user", "parent"]) {
      expect(decodeTask({ ...task, approvalDelegation }).approvalDelegation).toBe(
        approvalDelegation,
      );
      expect(decodeCommand({ ...command, approvalDelegation })).toMatchObject({
        approvalDelegation,
      });
    }
    expect(() => decodeTask({ ...task, approvalDelegation: "unknown" })).toThrow();
    expect(() => decodeCommand({ ...command, approvalDelegation: "unknown" })).toThrow();

    const local = decodeCommand({ ...command, approvalDelegation: "parent" });
    if (local.type !== "delegated_task.request") throw new Error("Expected a delegated task");
    const remote = {
      type: "delegated_task.remote.request",
      commandId: local.commandId,
      parentThreadId: local.parentThreadId,
      parentRunId: local.parentRunId,
      parentNodeId: local.parentNodeId,
      task: local.task,
      driver: ProviderDriverKind.make("codex"),
      modelSelection: local.modelSelection,
      approvalDelegation: local.approvalDelegation,
      remoteChild: {
        environmentId: EnvironmentId.make("remote"),
        threadId: ThreadId.make("child"),
        label: "Remote",
      },
    } satisfies OrchestrationV2InternalCommand;
    expect(() => decodeCommand(remote)).toThrow();
  });

  it("reads older app-owned subagents and round trips explicit delegation", () => {
    const task = {
      id: "task",
      threadId: "parent",
      runId: "run",
      parentNodeId: "node",
      origin: "app_owned",
      createdBy: "agent",
      driver: "codex",
      providerInstanceId: "codex",
      providerThreadId: null,
      childThreadId: "child",
      nativeTaskRef: null,
      prompt: "Review changes",
      title: null,
      model: null,
      status: "running",
      result: null,
      startedAt: now,
      completedAt: null,
      updatedAt: now,
    };
    expect(decodeOrchestrationV2Subagent(task)).not.toHaveProperty("approvalDelegation");
    const delegated = decodeOrchestrationV2Subagent({
      ...task,
      approvalDelegation: "parent",
      allowedPaths: ["apps/web", "new/file.txt"],
    });
    const json = encodeOrchestrationV2SubagentJson(delegated);
    expect(decodeOrchestrationV2SubagentJson(json).approvalDelegation).toBe("parent");
    expect(decodeOrchestrationV2SubagentJson(json).allowedPaths).toEqual(delegated.allowedPaths);
    expect(() => decodeOrchestrationV2Subagent({ ...task, allowedPaths: [" "] })).toThrow();
  });

  it("round trips failed plan steps", () => {
    const step = { id: "1", text: "Build", status: "failed" };
    const decoded = decodeOrchestrationV2PlanStep(step);
    expect(decoded).toEqual(step);
    expect(encodeOrchestrationV2PlanStep(decoded)).toEqual(step);
  });

  it("decodes thread event types from a newer server as skippable items", () => {
    const decodeWireItems = Schema.decodeUnknownSync(
      Schema.toCodecJson(Schema.Array(OrchestrationV2RpcSchemas.subscribeThread.output)),
    );
    const detached = (id: string, sequence: number) => ({
      kind: "event",
      sequence,
      event: {
        id,
        type: "provider-session.detached",
        threadId: "thread-1",
        occurredAt: DateTime.formatIso(now),
        payload: { providerSessionId: "provider-session-1", detachedAt: DateTime.formatIso(now) },
      },
    });

    const items = decodeWireItems([
      detached("event-1", 1),
      {
        kind: "event",
        sequence: 2,
        event: {
          id: "event-2",
          type: "run.from-a-future-server",
          threadId: "thread-1",
          occurredAt: DateTime.formatIso(now),
          payload: { runId: "run-1" },
        },
      },
      detached("event-3", 3),
    ]);

    expect(items.map((item) => item.kind)).toEqual(["event", "unknown-event", "event"]);
    expect(items[1]).toEqual({
      kind: "unknown-event",
      sequence: 2,
      eventType: "run.from-a-future-server",
    });
    expect(() =>
      decodeWireItems([
        { ...detached("event-4", 4), event: { ...detached("event-4", 4).event, payload: {} } },
      ]),
    ).toThrow();
  });

  it("skips turn item types from a newer server in snapshots and turn-item events", () => {
    const decodeWireItems = Schema.decodeUnknownSync(
      Schema.toCodecJson(Schema.Array(OrchestrationV2RpcSchemas.subscribeThread.output)),
    );
    const decodeHistoryPage = Schema.decodeUnknownSync(
      Schema.toCodecJson(OrchestrationV2ThreadHistoryPage),
    );
    const item = (id: string, type: string, extra: Record<string, unknown>) => ({
      id,
      type,
      threadId: "thread-1",
      runId: null,
      nodeId: null,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 1,
      status: "completed",
      title: null,
      startedAt: null,
      completedAt: null,
      updatedAt: DateTime.formatIso(now),
      ...extra,
    });
    const known = item("item-known", "system_notice", { message: "Hello" });
    const future = item("item-future", "hologram", { beam: "ref-1" });
    const projected = (position: number, turnItem: { readonly id: string }) => ({
      position,
      visibility: "local",
      sourceThreadId: "thread-1",
      sourceItemId: turnItem.id,
      item: turnItem,
    });
    const projection = {
      thread: {
        createdBy: "user",
        creationSource: "web",
        id: "thread-1",
        projectId: "project-1",
        title: "Thread",
        providerInstanceId: "codex",
        modelSelection: { instanceId: "codex", model: "gpt-5-codex" },
        runtimeMode: "full-access",
        interactionMode: "default",
        branch: null,
        worktreePath: null,
        activeProviderThreadId: null,
        lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "thread-1" },
        forkedFrom: null,
        createdAt: DateTime.formatIso(now),
        updatedAt: DateTime.formatIso(now),
        archivedAt: null,
        deletedAt: null,
      },
      runs: [],
      attempts: [],
      nodes: [],
      subagents: [],
      providerSessions: [],
      providerThreads: [],
      providerTurns: [],
      runtimeRequests: [],
      messages: [],
      plans: [],
      turnItems: [future, known],
      checkpointScopes: [],
      checkpoints: [],
      contextHandoffs: [],
      contextTransfers: [],
      visibleTurnItems: [projected(0, future), projected(1, known)],
      updatedAt: DateTime.formatIso(now),
    };
    const turnItemEvent = (sequence: number, payload: unknown) => ({
      kind: "event",
      sequence,
      event: {
        id: `event-${sequence}`,
        type: "turn-item.updated",
        threadId: "thread-1",
        occurredAt: DateTime.formatIso(now),
        payload,
      },
    });

    const [snapshot, futureEvent, knownEvent] = decodeWireItems([
      { kind: "snapshot", snapshotSequence: 1, projection },
      turnItemEvent(2, future),
      turnItemEvent(3, known),
    ]);

    expect(snapshot).toMatchObject({ kind: "snapshot" });
    if (snapshot?.kind !== "snapshot") throw new Error("expected a snapshot");
    expect(snapshot.projection.turnItems.map((turnItem) => turnItem.id)).toEqual(["item-known"]);
    expect(snapshot.projection.visibleTurnItems.map((row) => row.item.id)).toEqual(["item-known"]);
    // The same snapshot with an ID table: refs resolve before unknown items are skipped.
    const tabled = (turnItem: { readonly id: string }, ref: number) => ({ ...turnItem, id: ref });
    const [tabledSnapshot] = decodeWireItems([
      {
        kind: "snapshot",
        snapshotSequence: 1,
        projection: {
          ...projection,
          turnItems: [tabled(future, 0), tabled(known, 1)],
          visibleTurnItems: [
            { ...projected(0, future), sourceItemId: 0, item: tabled(future, 0) },
            { ...projected(1, known), sourceItemId: 1, item: tabled(known, 1) },
          ],
        },
        ids: ["item-future", "item-known"],
      },
    ]);
    expect(tabledSnapshot).toEqual(snapshot);
    expect(futureEvent).toEqual({
      kind: "unknown-event",
      sequence: 2,
      eventType: "turn-item.updated",
    });
    expect(knownEvent).toMatchObject({
      kind: "event",
      event: { type: "turn-item.updated", payload: { id: "item-known", type: "system_notice" } },
    });
    expect(
      decodeHistoryPage({
        snapshotSequence: 1,
        items: [projected(0, future), projected(1, known)],
        nextCursor: null,
        hasMoreHistory: false,
      }).items.map((row) => row.item.id),
    ).toEqual(["item-known"]);

    const broken = item("item-broken", "system_notice", {});
    expect(() => decodeWireItems([turnItemEvent(4, broken)])).toThrow();
    expect(() =>
      decodeWireItems([
        {
          kind: "snapshot",
          snapshotSequence: 1,
          projection: { ...projection, turnItems: [broken] },
        },
      ]),
    ).toThrow();
  });

  it("decodes persisted capability snapshots that predate runtimePolicy", () => {
    const legacyCapabilities = {
      sessions: {
        supportsMultipleProviderThreadsPerSession: false,
        supportsModelSwitchInSession: false,
        supportsProviderSwitchingViaHandoff: true,
        supportsRuntimeModeSwitchInSession: false,
        pendingRequestsSurviveRestart: false,
      },
      threads: {
        canCreateEmptyThread: true,
        canReadThreadSnapshot: false,
        canRollbackThread: true,
        canForkThread: false,
        canForkFromTurn: false,
        canForkFromSubagentThread: false,
        exposesNativeThreadId: true,
      },
      turns: {
        exposesNativeTurnId: false,
        emitsTurnStarted: true,
        emitsTurnCompleted: true,
        supportsInterrupt: true,
        supportsActiveSteering: false,
        supportsSteeringByInterruptRestart: true,
        supportsQueuedMessages: true,
        terminalStatusQuality: "strong",
      },
      streaming: {
        streamsAssistantText: true,
        streamsReasoning: true,
        streamsToolOutput: true,
        streamsPlanText: false,
        emitsMessageCompleted: true,
      },
      tools: {
        exposesToolItemIds: true,
        emitsToolStarted: true,
        emitsToolCompleted: true,
        emitsToolOutput: true,
        supportsMcpTools: false,
        supportsDynamicToolCallbacks: false,
      },
      approvals: {
        supportsCommandApproval: true,
        supportsFileReadApproval: true,
        supportsFileChangeApproval: true,
        supportsApplyPatchApproval: false,
        approvalsHaveNativeRequestIds: false,
        approvalCallbacksAreLiveOnly: true,
        approvalsCanOriginateFromSubagents: false,
      },
      planning: {
        emitsPlanUpdated: true,
        emitsTodoList: true,
        emitsProposedPlan: false,
        supportsStructuredQuestions: true,
        planDeltasHaveItemIds: false,
      },
      subagents: {
        supportsSubagents: false,
        exposesSubagentThreadIds: false,
        emitsSubagentLifecycle: false,
        canWaitForSubagents: false,
        canCloseSubagents: false,
        canForkSubagentThread: false,
      },
      context: {
        acceptsSystemContext: false,
        acceptsDeveloperContext: false,
        acceptsSyntheticUserContext: true,
        canGenerateSummaries: true,
        canConsumeHandoffSummaries: true,
        supportsDeltaHandoff: true,
        supportsFullThreadHandoff: true,
        maxRecommendedHandoffChars: null,
      },
      checkpointing: {
        appCanCheckpointFilesystem: true,
        supportsNestedCheckpointScopes: true,
        providerCanRollbackConversation: true,
        providerRollbackReturnsSnapshot: true,
        providerCanReadConversationSnapshot: false,
      },
      identity: {
        nativeThreadIds: "strong",
        nativeTurnIds: "weak",
        nativeItemIds: "weak",
        nativeRequestIds: "weak",
      },
    };

    const decoded = decodeOrchestrationV2ProviderCapabilities(legacyCapabilities);
    expect(decoded.runtimePolicy).toEqual({ enforcement: "client-boundary" });

    const explicit = decodeOrchestrationV2ProviderCapabilities({
      ...legacyCapabilities,
      runtimePolicy: { enforcement: "native" },
    });
    expect(explicit.runtimePolicy).toEqual({ enforcement: "native" });
  });

  it.each(["  indented prompt\n", "\n \t\n"])(
    "preserves workflow prompt and result %j in stored and wire JSON",
    (preview) => {
      const subagent = {
        ...decodeOrchestrationV2Subagent({
          id: "workflow-coordinator",
          threadId: "thread-1",
          runId: "run-1",
          parentNodeId: "node-root-1",
          origin: "provider_native",
          createdBy: "agent",
          driver: "claudeAgent",
          providerInstanceId: "claudeAgent",
          providerThreadId: null,
          childThreadId: null,
          nativeTaskRef: null,
          prompt: "Run workflow",
          title: null,
          model: null,
          status: "running",
          result: null,
          startedAt: now,
          completedAt: null,
          updatedAt: now,
        }),
        workflow: {
          phases: [],
          agents: [
            {
              index: 1,
              label: "Member",
              state: "completed" as const,
              model: "claude-opus-5[1m]",
              effort: "xhigh",
              speed: "standard",
              prompt: preview,
              result: preview,
            },
          ],
        },
      };
      const { workflow, ...coordinator } = subagent;
      const incoming = { ...encodeOrchestrationV2SubagentJson(coordinator), workflow };
      for (const codec of [
        OrchestrationV2SubagentJson,
        Schema.toCodecJson(OrchestrationV2Subagent),
      ]) {
        const encode = Schema.encodeSync(codec);
        const decode = Schema.decodeUnknownSync(codec);
        const json: unknown = JSON.parse(JSON.stringify(encode(subagent)));
        expect(json).toMatchObject({
          workflow: { agents: [{ prompt: preview, result: preview }] },
        });
        expect(decode(json).workflow?.agents[0]).toMatchObject({
          prompt: preview,
          result: preview,
          model: "claude-opus-5[1m]",
          effort: "xhigh",
          speed: "standard",
        });
        expect(decode(incoming).workflow?.agents[0]).toMatchObject({
          prompt: preview,
          result: preview,
          model: "claude-opus-5[1m]",
          effort: "xhigh",
          speed: "standard",
        });
      }
    },
  );

  it.each([" leading.ts", "src/trailing.ts "])(
    "decodes the checkpoint file path %j exactly",
    (path) => {
      expect(
        decodeCheckpointFileSummary({ path, kind: "added", additions: 1, deletions: 0 }).path,
      ).toBe(path);
    },
  );

  it("retains exact source and destination paths on a checkpoint rename", () => {
    const file = {
      path: " 新名 🦊.ts",
      oldPath: "src/original ",
      kind: "renamed",
      additions: 1,
      deletions: 0,
    };
    expect(decodeCheckpointFileSummary(file)).toEqual(file);
  });

  it("decodes historical provider-thread JSON without pendingBackgroundTasks as empty roster", () => {
    const providerThread = decodeOrchestrationV2ProviderThreadJson({
      id: "provider-thread-1",
      driver: "claude",
      providerInstanceId: "claudeAgent",
      providerSessionId: "provider-session-1",
      appThreadId: "thread-1",
      ownerNodeId: null,
      nativeThreadRef: {
        driver: "claude",
        nativeId: "native-session-1",
        strength: "strong",
      },
      nativeConversationHeadRef: null,
      status: "idle",
      firstRunOrdinal: 1,
      lastRunOrdinal: 1,
      handoffIds: [],
      forkedFrom: null,
      createdAt: "2026-04-20T00:00:00.000Z",
      updatedAt: "2026-04-20T00:00:00.000Z",
    });

    expect(providerThread.pendingBackgroundTasks).toEqual([]);
    expect(providerThread.contextUsage).toBeNull();
    expect(providerThread.nativeMetadata).toBeNull();

    const runtimeThread = decodeOrchestrationV2ProviderThread({
      id: "provider-thread-2",
      driver: "claude",
      providerInstanceId: "claudeAgent",
      providerSessionId: null,
      appThreadId: "thread-2",
      ownerNodeId: null,
      nativeThreadRef: null,
      nativeConversationHeadRef: null,
      status: "idle",
      firstRunOrdinal: null,
      lastRunOrdinal: null,
      handoffIds: [],
      forkedFrom: null,
      createdAt: now,
      updatedAt: now,
    });
    expect(runtimeThread.pendingBackgroundTasks).toEqual([]);
    expect(runtimeThread.contextUsage).toBeNull();
    expect(runtimeThread.nativeMetadata).toBeNull();
  });
});

describe("thread shell", () => {
  const shell = {
    id: "thread-test",
    projectId: "project-test",
    title: "Thread",
    providerInstanceId: "codex",
    modelSelection: { instanceId: "codex", model: "gpt-5.4" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    activeProviderThreadId: null,
    lineage: { rootThreadId: "thread-test", parentThreadId: null, relationshipToParent: null },
    forkedFrom: null,
    createdBy: "user",
    creationSource: "mobile",
    latestRunId: null,
    activeRunId: null,
    status: "idle",
    pendingRuntimeRequest: null,
    latestVisibleMessage: null,
    latestUserMessageAt: null,
    hasActionableProposedPlan: false,
    itemCount: 0,
    visibleItemCount: 0,
    createdAt: "2026-10-01T00:00:00.000Z",
    updatedAt: "2026-10-01T00:00:00.000Z",
    archivedAt: null,
    settledOverride: null,
    settledAt: null,
    deletedAt: null,
  };
  const decode = Schema.decodeUnknownSync(OrchestrationV2ThreadShellJson);

  it("keeps an idle subagent live only while a delegated wake is pending", () => {
    expect(isLiveSubagentShell(decode(shell))).toBe(false);
    expect(isLiveSubagentShell(decode({ ...shell, pendingDelegatedWake: false }))).toBe(false);
    expect(isLiveSubagentShell(decode({ ...shell, pendingDelegatedWake: true }))).toBe(true);
  });

  it("reads pending approvals with or without a parent review status", () => {
    const request = { id: "request", kind: "command", createdAt: shell.createdAt };
    expect(
      decode({ ...shell, pendingRuntimeRequest: request }).pendingRuntimeRequest,
    ).not.toHaveProperty("parentReviewStatus");
    for (const parentReviewStatus of ["reviewing", "escalated"]) {
      const pendingRuntimeRequest = { ...request, parentReviewStatus };
      expect(
        decode({ ...shell, pendingRuntimeRequest }).pendingRuntimeRequest?.parentReviewStatus,
      ).toBe(parentReviewStatus);
    }
  });

  it("reads a thread whose open stats this build cannot read, without them", () => {
    const opens = { openedAt: 1, score: 1, picks: [{ query: "upl", at: 1 }] };
    expect(decode({ ...shell, opens }).opens).toEqual(opens);
    expect(decode({ ...shell, opens: { openedAt: "2026-10-01", score: 1 } }).opens).toBeNull();
  });
});

describe("background work kinds from older or newer servers", () => {
  const storedNotification = (source: unknown) => ({
    id: "notification",
    threadId: "parent",
    runId: null,
    nodeId: null,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: 1,
    status: "completed",
    title: null,
    startedAt: null,
    completedAt: null,
    updatedAt: "2026-09-09T00:00:00.000Z",
    type: "notification",
    outcome: "completed",
    summary: "Background activity updated",
    source,
  });

  it("decodes notification sources stored before specific kinds existed", () => {
    const sourceOf = (source: unknown) => {
      const item = decodeOrchestrationV2TurnItemJson(storedNotification(source));
      return item.type === "notification" ? item.source : undefined;
    };
    expect(
      sourceOf({ kind: "background_task", nativeRef: { driver: "claude", nativeId: "task-1" } }),
    ).toEqual({ kind: "background_task" });
    expect(sourceOf({ kind: "background_command" })).toEqual({ kind: "command" });
    expect(sourceOf({ kind: "monitor" })).toEqual({ kind: "monitor" });
  });

  it("sends and stores sources that clients from before specific kinds still decode", () => {
    const PreSpecificKindsNotification = Schema.Struct({
      type: Schema.Literal("notification"),
      source: Schema.Union([
        Schema.Struct({ kind: Schema.Literal("delegated_task"), taskIds: Schema.Array(NodeId) }),
        Schema.Struct({
          kind: Schema.Literals(["background_task", "background_command", "monitor"]),
          nativeRef: Schema.optional(Schema.Unknown),
        }),
      ]),
      outcome: Schema.Literals(["completed", "failed", "cancelled", "updated", "unknown"]),
      summary: Schema.String,
      detail: Schema.optional(Schema.String),
    });
    const decodePreSpecificKinds = Schema.decodeUnknownSync(PreSpecificKindsNotification);
    const sendOverWire = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2TurnItem));
    const cases = [
      [{ kind: "subagent", childThreadId: "child" }, { kind: "background_task" }],
      [{ kind: "subagent" }, { kind: "background_task" }],
      [{ kind: "command" }, { kind: "background_command" }],
      [{ kind: "monitor" }, { kind: "monitor" }],
      [{ kind: "background_task" }, { kind: "background_task" }],
      [
        { kind: "delegated_task", taskIds: ["task-1"], childThreadId: "child" },
        { kind: "delegated_task", taskIds: ["task-1"] },
      ],
    ] as const;
    for (const [source, preSpecificKindsSource] of cases) {
      const item = decodeOrchestrationV2TurnItemJson(storedNotification(source));
      for (const encoded of [encodeOrchestrationV2TurnItemJson(item), sendOverWire(item)]) {
        expect(decodePreSpecificKinds(encoded).source).toEqual(preSpecificKindsSource);
        expect(decodeOrchestrationV2TurnItemJson(encoded)).toEqual(item);
      }
      expect(item).toMatchObject({ source });
    }
  });

  it("decodes a notification source kind from a newer server as generic background work", () => {
    const item = decodeOrchestrationV2TurnItemJson(
      storedNotification({ kind: "workflow", workflowId: "wf-1" }),
    );
    expect(item).toMatchObject({ type: "notification", source: { kind: "background_task" } });
  });

  it("decodes rosters stored before kinds existed, and kinds from a newer server, as generic tasks", () => {
    const providerThread = decodeOrchestrationV2ProviderThreadJson({
      id: "provider-thread-1",
      driver: "claude",
      providerInstanceId: "claudeAgent",
      providerSessionId: null,
      appThreadId: "thread-1",
      ownerNodeId: null,
      nativeThreadRef: null,
      nativeConversationHeadRef: null,
      status: "idle",
      firstRunOrdinal: 1,
      lastRunOrdinal: 1,
      handoffIds: [],
      forkedFrom: null,
      createdAt: "2026-04-20T00:00:00.000Z",
      updatedAt: "2026-04-20T00:00:00.000Z",
      pendingBackgroundTasks: [
        { taskId: "bg-1", description: "Background sleep", taskType: "local_bash" },
        { taskId: "bg-2" },
        { taskId: "bg-3", description: "Nightly", kind: "workflow", schedule: "0 3 * * *" },
        { taskId: "bg-4", description: "npm test", kind: "command" },
        { taskId: "bg-5", kind: "subagent", childThreadId: "thread-child" },
        { taskId: "bg-6", kind: "subagent", providerInstanceId: "claudeAgent" },
      ],
    });
    expect(providerThread.pendingBackgroundTasks).toEqual([
      { taskId: "bg-1", description: "Background sleep", kind: "background_task" },
      { taskId: "bg-2", kind: "background_task" },
      { taskId: "bg-3", description: "Nightly", kind: "background_task" },
      { taskId: "bg-4", description: "npm test", kind: "command" },
      { taskId: "bg-5", kind: "subagent", childThreadId: "thread-child" },
      { taskId: "bg-6", kind: "subagent", providerInstanceId: "claudeAgent" },
    ]);
    const encoded = encodeOrchestrationV2ProviderThreadJson(providerThread).pendingBackgroundTasks;
    expect(encoded).toEqual(providerThread.pendingBackgroundTasks);
    const decodePreKindsRoster = Schema.decodeUnknownSync(
      Schema.Array(
        Schema.Struct({
          taskId: TrimmedNonEmptyString,
          description: Schema.optional(TrimmedNonEmptyString),
          taskType: Schema.optional(TrimmedNonEmptyString),
        }),
      ),
    );
    expect(decodePreKindsRoster(encoded).map((task) => task.taskId)).toEqual([
      "bg-1",
      "bg-2",
      "bg-3",
      "bg-4",
      "bg-5",
      "bg-6",
    ]);
    expect(() =>
      decodeOrchestrationV2ProviderThreadJson({
        ...encodeOrchestrationV2ProviderThreadJson(providerThread),
        pendingBackgroundTasks: [{ taskId: "", kind: "command" }],
      }),
    ).toThrow();
  });
});

describe("latestProviderTurnForAttempt", () => {
  it("returns the attempt's highest-ordinal turn, as a Codex goal run spans several", () => {
    const turns = [
      { id: "first", runAttemptId: RunAttemptId.make("goal-attempt"), ordinal: 3 },
      { id: "other", runAttemptId: RunAttemptId.make("other-attempt"), ordinal: 9 },
      { id: "last", runAttemptId: RunAttemptId.make("goal-attempt"), ordinal: 5 },
      { id: "subagent", runAttemptId: null, ordinal: 7 },
    ];
    expect(latestProviderTurnForAttempt(turns, RunAttemptId.make("goal-attempt"))?.id).toBe("last");
    expect(latestProviderTurnForAttempt(turns, null)).toBeUndefined();
  });
});

describe("withMessageSenderNote", () => {
  const thread = {
    createdBy: "agent",
    creationSource: "mcp",
    senderThreadId: ThreadId.make("t"),
  } as const;
  it.each([
    [
      thread,
      "Hi",
      '[Co-op Code: the agent in Co-op Code thread "t" sent this message, not the user.]\n\nHi',
    ],
    [
      thread,
      "",
      '[Co-op Code: the agent in Co-op Code thread "t" sent this message, not the user.]',
    ],
    [thread, " /git/review staged", " /git/review staged"],
    [thread, "$deploy ship it", "$deploy ship it"],
    [
      thread,
      "$25 left",
      '[Co-op Code: the agent in Co-op Code thread "t" sent this message, not the user.]\n\n$25 left',
    ],
    [
      {
        createdBy: "agent",
        creationSource: "mcp",
        linkedSender: {
          environmentId: EnvironmentId.make("e"),
          threadId: ThreadId.make("r"),
          title: "x",
        },
      },
      "Hi",
      '[Co-op Code: the agent in Co-op Code thread "r" on linked environment "e" sent this message, not the user.]\n\nHi',
    ],
    [
      { createdBy: "user", creationSource: "web", scheduledTaskId: ScheduledTaskId.make("s") },
      "Hi",
      '[Co-op Code: scheduled task "s" sent this prompt, not the user typing in this chat.]\n\nHi',
    ],
    [
      { createdBy: "agent", creationSource: "mcp" },
      "Hi",
      "[Co-op Code: this message came through Co-op Code's tools, not from the user typing in this chat.]\n\nHi",
    ],
    [{ createdBy: "user", creationSource: "web" }, "Hi", "Hi"],
    [{ createdBy: "agent", creationSource: "server" }, "Hi", "Hi"],
  ] as const)("labels %j's message %j for the provider", (message, text, expected) => {
    expect(withMessageSenderNote(message, text)).toBe(expected);
  });
});
