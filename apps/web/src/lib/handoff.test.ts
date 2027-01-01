import {
  ContextHandoffId,
  MessageId,
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderThreadId,
  RunId,
  ScheduledTaskId,
  ThreadId,
  TurnItemId,
  type ModelSelection,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2ProviderThread,
  type OrchestrationV2Run,
  type OrchestrationV2RunStatus,
  type OrchestrationV2TurnItem,
  type ServerProvider,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "vite-plus/test";

import {
  collectHandoffSourceModels,
  resolveContextBoundaryOrdinal,
  resolveEffectiveHandoffSelection,
  resolvePendingHandoff,
  type PendingHandoffProjection,
} from "./handoff";

const THREAD_ID = ThreadId.make("thread-handoff");
const AT = DateTime.makeUnsafe("2026-03-17T19:12:28.000Z");
const CODEX = ProviderInstanceId.make("codex");
const CLAUDE = ProviderInstanceId.make("claudeAgent");
const OPENCODE = ProviderInstanceId.make("opencode");
const CURSOR = ProviderInstanceId.make("cursor");

function makeRun(
  id: string,
  ordinal: number,
  instanceId: ProviderInstanceId,
  model: string,
  overrides: Partial<OrchestrationV2Run> = {},
): OrchestrationV2Run {
  return {
    id: RunId.make(id),
    threadId: THREAD_ID,
    ordinal,
    providerInstanceId: instanceId,
    modelSelection: { instanceId, model },
    providerThreadId: null,
    userMessageId: MessageId.make(`msg-${id}`),
    rootNodeId: null,
    activeAttemptId: null,
    status: "completed",
    requestedAt: AT,
    startedAt: AT,
    completedAt: AT,
    checkpointId: null,
    contextHandoffId: null,
    ...overrides,
  };
}

function makeUserItem(
  runId: string,
  ordinal: number,
  text = "prompt",
): Extract<OrchestrationV2TurnItem, { type: "user_message" }> {
  return {
    id: TurnItemId.make(`item-${runId}-${ordinal}`),
    threadId: THREAD_ID,
    runId: RunId.make(runId),
    nodeId: null,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal,
    status: "completed",
    title: null,
    startedAt: AT,
    completedAt: AT,
    updatedAt: AT,
    type: "user_message",
    messageId: MessageId.make(`msg-${runId}`),
    text,
    attachments: [],
    inputIntent: "turn_start",
    createdBy: "user",
    creationSource: "web",
  };
}

function makeReply(
  runId: string,
  ordinal: number,
  text = "answer",
): Extract<OrchestrationV2TurnItem, { type: "assistant_message" }> {
  return {
    ...makeUserItem(runId, ordinal),
    type: "assistant_message",
    messageId: MessageId.make(`reply-${runId}`),
    text,
    streaming: false,
  };
}

function makeVisible(items: ReadonlyArray<OrchestrationV2TurnItem>) {
  return items.map((item, position) => ({
    position,
    visibility: "local" as const,
    sourceThreadId: THREAD_ID,
    sourceItemId: item.id,
    item,
  }));
}

function makeProvider(
  instanceId: ProviderInstanceId,
  driver: string,
  groupKey?: string,
): ServerProvider {
  return {
    instanceId,
    driver: ProviderDriverKind.make(driver),
    ...(groupKey === undefined ? {} : { continuation: { groupKey } }),
  } as unknown as ServerProvider;
}

describe("resolvePendingHandoff startedAt & zero-item parity", () => {
  it("keeps a committed fresh-context boundary when startup fails", () => {
    const runs = [
      makeRun("r1", 1, CODEX, "gpt"),
      makeRun("r2", 2, CODEX, "gpt", { freshContext: true, startedAt: null, status: "failed" }),
    ];
    expect(resolveContextBoundaryOrdinal(runs)).toBe(2);
    expect(
      resolvePendingHandoff(
        { runs, visibleTurnItems: makeVisible([makeReply("r1", 1)]) },
        { instanceId: CLAUDE, model: "opus" },
        [],
      ),
    ).toBeNull();
  });

  it("accounts for tool-only history without using arguments or page bodies", () => {
    const item = makeUserItem("r1", 1);
    const items: OrchestrationV2TurnItem[] = [
      { ...item, type: "dynamic_tool", toolName: "read_file", input: {} },
      { ...item, type: "web_search", patterns: ["search term"] },
    ];
    for (const entry of items) {
      expect(
        resolvePendingHandoff(
          { runs: [makeRun("r1", 1, CODEX, "gpt")], visibleTurnItems: makeVisible([entry]) },
          { instanceId: CLAUDE, model: "opus" },
          [],
        ),
      ).not.toBeNull();
    }
  });

  it.each(["failed", "cancelled", "preparing", "queued", "rolled_back"] as const)(
    "excludes unstarted %s runs from triggering handoff or polluting source models",
    (status: OrchestrationV2RunStatus) => {
      const onlyUnstarted: PendingHandoffProjection = {
        runs: [makeRun("r1", 1, CODEX, "gpt-5.4", { status, startedAt: null })],
        visibleTurnItems: makeVisible([makeUserItem("r1", 1)]),
      };
      expect(
        resolvePendingHandoff(onlyUnstarted, { instanceId: CLAUDE, model: "claude-opus-4-6" }, []),
      ).toBeNull();

      const afterValidRun: PendingHandoffProjection = {
        runs: [
          makeRun("r1", 1, CLAUDE, "claude-opus-4-6"),
          makeRun("r2", 2, CODEX, "gpt-5.4", { status, startedAt: null }),
        ],
        visibleTurnItems: makeVisible([makeReply("r1", 1)]),
      };
      // Active provider stays CLAUDE, so selecting CLAUDE must not trigger a bogus handoff.
      expect(
        resolvePendingHandoff(
          afterValidRun,
          { instanceId: CLAUDE, model: "claude-sonnet-4-6" },
          [],
        ),
      ).toBeNull();
      // Switching to OPENCODE must not include the unstarted CODEX run in `from`.
      expect(
        resolvePendingHandoff(afterValidRun, { instanceId: OPENCODE, model: "deepseek-r1" }, []),
      ).toEqual({
        from: [{ instanceId: CLAUDE, model: "claude-opus-4-6" }],
        to: { instanceId: OPENCODE, model: "deepseek-r1" },
      });
    },
  );
});

describe("resolvePendingHandoff zero-item, ascending ordinal & delta parity", () => {
  it.each(["failed", "interrupted", "cancelled"] as const)(
    "requires actual output before attributing a %s run, including on earlier pages",
    (status) => {
      const runs = [
        makeRun("old", 1, CURSOR, "unverified", { status }),
        makeRun("ok", 2, CODEX, "gpt"),
        makeRun("bad", 3, OPENCODE, "rejected", { status }),
        makeRun("partial", 4, CLAUDE, "opus", { status }),
      ];
      const user = makeUserItem("bad", 2);
      const error: OrchestrationV2TurnItem = {
        ...user,
        id: TurnItemId.make("error"),
        type: "error",
        failure: {
          class: "provider_error",
          message: "Turn failed to start",
          code: null,
          retryable: true,
        },
      };
      const target = { instanceId: CURSOR, model: "next" };
      for (const output of [
        makeReply("partial", 5),
        { ...makeUserItem("partial", 5), type: "command_execution" as const, input: "pwd" },
      ]) {
        const visibleTurnItems = makeVisible([
          makeReply("ok", 1),
          user,
          error,
          makeReply("bad", 4, "   "),
          output,
        ]);
        expect(
          resolvePendingHandoff({ runs, visibleTurnItems }, target, [], { hasMoreHistory: true }),
        ).toEqual({
          from: [runs[1]!.modelSelection, runs[3]!.modelSelection],
          to: target,
        });
      }
      expect(
        resolvePendingHandoff({ runs, visibleTurnItems: makeVisible([user, error]) }, target, []),
      ).toBeNull();
    },
  );

  it("excludes started failed/cancelled runs with zero committed context items", () => {
    const reasoningOnly: OrchestrationV2TurnItem = {
      id: TurnItemId.make("item-r2-reasoning"),
      threadId: THREAD_ID,
      runId: RunId.make("r2"),
      nodeId: null,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 2,
      status: "completed",
      title: null,
      startedAt: AT,
      completedAt: AT,
      updatedAt: AT,
      type: "reasoning",
      text: "thinking...",
      streaming: false,
    };
    const projection: PendingHandoffProjection = {
      runs: [
        makeRun("r1", 1, CLAUDE, "claude-opus-4-6"),
        makeRun("r2", 2, CODEX, "gpt-5.4", { status: "failed", startedAt: AT }),
        makeRun("r3", 3, CURSOR, "sonnet-4", { status: "cancelled", startedAt: AT }),
      ],
      visibleTurnItems: makeVisible([makeReply("r1", 1), reasoningOnly]),
    };

    expect(
      resolvePendingHandoff(projection, { instanceId: CLAUDE, model: "claude-opus-4-6" }, []),
    ).toBeNull();
    expect(
      resolvePendingHandoff(projection, { instanceId: OPENCODE, model: "deepseek-r1" }, []),
    ).toEqual({
      from: [{ instanceId: CLAUDE, model: "claude-opus-4-6" }],
      to: { instanceId: OPENCODE, model: "deepseek-r1" },
    });
  });

  it("collects source models in ascending ordinal order, preserving first appearance", () => {
    const runs = [
      makeRun("r4", 4, CLAUDE, "claude-opus-4-6"),
      makeRun("r1", 1, CODEX, "gpt-5.4"),
      makeRun("r3", 3, CODEX, "gpt-5.4"),
      makeRun("r2", 2, CLAUDE, "claude-sonnet-4-6"),
      makeRun("r5", 5, OPENCODE, "deepseek-r1", { status: "failed", startedAt: null }),
    ];
    const items = [makeReply("r1", 1), makeReply("r2", 2), makeReply("r3", 3), makeReply("r4", 4)];
    const projection: PendingHandoffProjection = {
      runs,
      visibleTurnItems: makeVisible(items),
    };

    expect(collectHandoffSourceModels(runs.slice(0, 4), 1, 4)).toEqual([
      { instanceId: CODEX, model: "gpt-5.4" },
      { instanceId: CLAUDE, model: "claude-sonnet-4-6" },
      { instanceId: CLAUDE, model: "claude-opus-4-6" },
    ]);
    expect(
      resolvePendingHandoff(projection, { instanceId: CURSOR, model: "sonnet-4" }, []),
    ).toEqual({
      from: [
        { instanceId: CODEX, model: "gpt-5.4" },
        { instanceId: CLAUDE, model: "claude-sonnet-4-6" },
        { instanceId: CLAUDE, model: "claude-opus-4-6" },
      ],
      to: { instanceId: CURSOR, model: "sonnet-4" },
    });
  });

  it("respects /clear context boundaries and strong reusable providerThread deltas", () => {
    const ptCodexId = ProviderThreadId.make("pt-codex");
    const ptCodex: OrchestrationV2ProviderThread = {
      id: ptCodexId,
      driver: ProviderDriverKind.make("codex"),
      providerInstanceId: CODEX,
      providerSessionId: null,
      appThreadId: THREAD_ID,
      ownerNodeId: null,
      nativeThreadRef: {
        driver: ProviderDriverKind.make("codex"),
        nativeId: "native-codex",
        strength: "strong",
      },
      nativeConversationHeadRef: null,
      status: "idle",
      firstRunOrdinal: 1,
      lastRunOrdinal: 2,
      handoffIds: [],
      forkedFrom: null,
      pendingBackgroundTasks: [],
      contextUsage: null,
      nativeMetadata: null,
      goal: null,
      createdAt: AT,
      updatedAt: AT,
    };
    const runs = [
      makeRun("r1", 1, CURSOR, "sonnet-4"),
      makeRun("r2", 2, CODEX, "gpt-5.4", { providerThreadId: ptCodexId, freshContext: true }),
      makeRun("r3", 3, CLAUDE, "claude-opus-4-6"),
      makeRun("r4", 4, OPENCODE, "deepseek-r1", {
        freshContext: true,
        status: "cancelled",
        startedAt: null,
      }),
    ];
    const scheduledMsg: OrchestrationV2ConversationMessage = {
      id: MessageId.make("msg-r5"),
      threadId: THREAD_ID,
      runId: RunId.make("r5"),
      nodeId: null,
      role: "user",
      createdBy: "system",
      creationSource: "server",
      text: "cron tick",
      streaming: false,
      attachments: [],
      createdAt: AT,
      updatedAt: AT,
      scheduledTaskId: ScheduledTaskId.make("sched-1"),
    };
    expect(
      resolveContextBoundaryOrdinal(
        [...runs, makeRun("r5", 5, CLAUDE, "claude-opus-4-6", { freshContext: true })],
        [scheduledMsg],
      ),
    ).toBe(2);

    const projection: PendingHandoffProjection = {
      runs,
      providerThreads: [ptCodex],
      visibleTurnItems: makeVisible([makeReply("r1", 1), makeReply("r2", 2), makeReply("r3", 3)]),
    };
    // Returning to CODEX with strong pt-codex last seen at ordinal 2 only hands off ordinal 3.
    expect(resolvePendingHandoff(projection, { instanceId: CODEX, model: "gpt-5.5" }, [])).toEqual({
      from: [{ instanceId: CLAUDE, model: "claude-opus-4-6" }],
      to: { instanceId: CODEX, model: "gpt-5.5" },
    });
    const temporary = { instanceId: OPENCODE, model: "one-off" };
    const afterMention = {
      ...projection,
      runs: [...runs, makeRun("r5", 5, CODEX, "gpt-5.4", { providerThreadId: ptCodexId })],
      messages: [
        {
          ...scheduledMsg,
          context: { version: 1 as const, records: [], oneOffModelSelection: temporary },
        },
      ],
      turnItems: [makeReply("r5", 5)],
    };
    expect(
      resolvePendingHandoff(afterMention, { instanceId: CODEX, model: "gpt-5.5" }, [])?.from,
    ).toEqual([runs[2]!.modelSelection, temporary]);
    // Armed /clear suppresses the pre-send handoff preview completely.
    expect(
      resolvePendingHandoff(projection, { instanceId: CODEX, model: "gpt-5.5" }, [], {
        freshContext: true,
      }),
    ).toBeNull();
  });
});

describe("resolvePendingHandoff startup, continuation groups & pagination", () => {
  it("suppresses duplicate preview while a committed handoff run is starting", () => {
    const projection: PendingHandoffProjection = {
      runs: [
        makeRun("r1", 1, CLAUDE, "claude-opus-4-6"),
        makeRun("r2", 2, CODEX, "gpt-5.4", {
          status: "starting",
          startedAt: null,
          contextHandoffId: ContextHandoffId.make("handoff:thread:1"),
        }),
      ],
      visibleTurnItems: makeVisible([makeReply("r1", 1)]),
    };
    expect(
      resolvePendingHandoff(projection, { instanceId: CODEX, model: "gpt-5.4" }, []),
    ).toBeNull();
    expect(
      resolvePendingHandoff(projection, { instanceId: OPENCODE, model: "deepseek-r1" }, [])?.from,
    ).toEqual([{ instanceId: CLAUDE, model: "claude-opus-4-6" }]);
    expect(
      resolvePendingHandoff(
        { ...projection, turnItems: [makeReply("r2", 2)] },
        { instanceId: OPENCODE, model: "deepseek-r1" },
        [],
      ),
    ).toEqual({
      from: [
        { instanceId: CLAUDE, model: "claude-opus-4-6" },
        { instanceId: CODEX, model: "gpt-5.4" },
      ],
      to: { instanceId: OPENCODE, model: "deepseek-r1" },
    });
  });

  it("skips handoff for compatible continuation groups and preserves paged history", () => {
    const codexWork = ProviderInstanceId.make("codex_work");
    const providers = [
      makeProvider(CODEX, "codex", "shared-acct"),
      makeProvider(codexWork, "codex", "shared-acct"),
    ];
    const projection: PendingHandoffProjection = {
      runs: [makeRun("r1", 1, CODEX, "gpt-5.4"), makeRun("r2", 2, CLAUDE, "claude-opus-4-6")],
      // The older message is retained even though its turn item is outside the page.
      messages: [
        {
          id: MessageId.make("reply-r1"),
          threadId: THREAD_ID,
          runId: RunId.make("r1"),
          nodeId: null,
          role: "assistant",
          createdBy: "agent",
          creationSource: "provider",
          text: "older answer",
          streaming: false,
          attachments: [],
          createdAt: AT,
          updatedAt: AT,
        },
      ],
      visibleTurnItems: makeVisible([makeReply("r2", 2)]),
    };
    expect(
      resolvePendingHandoff(projection, { instanceId: OPENCODE, model: "deepseek-r1" }, providers, {
        hasMoreHistory: true,
      }),
    ).toEqual({
      from: [
        { instanceId: CODEX, model: "gpt-5.4" },
        { instanceId: CLAUDE, model: "claude-opus-4-6" },
      ],
      to: { instanceId: OPENCODE, model: "deepseek-r1" },
    });

    const singleProvider: PendingHandoffProjection = {
      runs: [makeRun("r1", 1, CODEX, "gpt-5.4")],
      visibleTurnItems: makeVisible([makeReply("r1", 1)]),
    };
    expect(
      resolvePendingHandoff(singleProvider, { instanceId: codexWork, model: "gpt-5.5" }, providers),
    ).toBeNull();
  });
});

describe("resolveEffectiveHandoffSelection", () => {
  const entries = [
    { instanceId: CLAUDE, enabled: true, isAvailable: true },
    { instanceId: CODEX, enabled: true, isAvailable: true },
    { instanceId: OPENCODE, enabled: false, isAvailable: true },
  ];
  const claudeSel: ModelSelection = { instanceId: CLAUDE, model: "claude-opus-4-6" };
  const codexSel: ModelSelection = { instanceId: CODEX, model: "gpt-5.4" };

  const selection = {
    composerSelectedModelSelection: codexSel,
    composerModelSelectionApplies: true,
    threadModelSelection: claudeSel,
    providerInstanceEntries: entries,
  };

  it("uses the picker selection only when it applies to this thread", () => {
    expect(resolveEffectiveHandoffSelection(selection)).toEqual(codexSel);
    expect(
      resolveEffectiveHandoffSelection({ ...selection, composerModelSelectionApplies: false }),
    ).toEqual(claudeSel);
    expect(
      resolveEffectiveHandoffSelection({ ...selection, composerSelectedModelSelection: null }),
    ).toEqual(claudeSel);
  });

  it("skips previews for disabled or unavailable selections", () => {
    expect(
      resolveEffectiveHandoffSelection({
        ...selection,
        composerSelectedModelSelection: { instanceId: OPENCODE, model: "deepseek-r1" },
      }),
    ).toBeNull();
    expect(
      resolveEffectiveHandoffSelection({
        ...selection,
        providerInstanceEntries: [{ instanceId: CODEX, enabled: true, isAvailable: false }],
      }),
    ).toBeNull();
  });
});
