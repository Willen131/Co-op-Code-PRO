import {
  ContextHandoffId,
  MessageId,
  ProviderDriverKind,
  ProviderInstanceId,
  RunId,
  ScheduledTaskId,
  ThreadId,
  TurnItemId,
  type ModelSelection,
  type OrchestrationV2ConversationMessage,
  type OrchestrationV2Run,
  type OrchestrationV2RunStatus,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2TurnItem,
  type ServerProvider,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "vite-plus/test";
import {
  resolveHandoffEndpoints,
  resolveModelSwitchChange,
  resolvePendingHandoff,
  resolvePendingModelSwitch,
  type HandoffTimelineRun,
} from "./handoff.ts";

const from = ProviderInstanceId.make("codex_personal");
const to = ProviderInstanceId.make("claudeAgent");
const item = {
  runId: RunId.make("target"),
  fromProviderInstanceIds: [from],
  toProviderInstanceId: to,
};
const run = (
  id: string,
  ordinal: number,
  instanceId: ProviderInstanceId,
  model: string,
): HandoffTimelineRun => ({
  id: RunId.make(id),
  ordinal,
  providerInstanceId: instanceId,
  modelSelection: { instanceId, model },
});

describe("handoff endpoints shared by web and mobile", () => {
  it("preserves stamped models including several models from the same provider", () => {
    const fromModelSelections = [
      { instanceId: from, model: "source-a" },
      { instanceId: from, model: "source-b" },
    ];
    expect(
      resolveHandoffEndpoints({ ...item, fromModelSelections, toModel: "destination" }, [
        run("target", 2, to, "later-model"),
      ]),
    ).toEqual({
      from: fromModelSelections,
      to: { instanceId: to, model: "destination" },
    });
  });

  it("recovers legacy models from the handoff run and latest earlier source run", () => {
    const runs = [
      run("later", 4, from, "wrong-later-model"),
      run("old", 1, from, "old-model"),
      run("target", 3, to, "destination"),
      run("source", 2, from, "source-model"),
    ];
    expect(resolveHandoffEndpoints(item, runs)).toEqual({
      from: [{ instanceId: from, model: "source-model" }],
      to: { instanceId: to, model: "destination" },
    });
  });

  it("retains provider identities when historical runs are not loaded", () => {
    expect(resolveHandoffEndpoints(item, [])).toEqual({
      from: [{ instanceId: from, model: undefined }],
      to: { instanceId: to, model: undefined },
    });
  });

  it("does not borrow a target model from another provider", () => {
    expect(
      resolveHandoffEndpoints(item, [run("target", 2, from, "wrong-model")]).to.model,
    ).toBeUndefined();
  });
});

const projection = {
  runs: [
    {
      ...run("source", 1, from, "source"),
      status: "completed",
      contextHandoffId: null,
      startedAt: "2026-10-11T00:00:00Z",
    },
  ],
  visibleTurnItems: [
    { item: { type: "assistant_message", runId: RunId.make("source"), text: "reply" } },
  ],
} as unknown as OrchestrationV2ThreadProjection;

describe("pending context handoff", () => {
  it("removes the preview while the handoff starts", () => {
    const selection = { instanceId: to, model: "destination" };
    const providers = [{ instanceId: from }] as unknown as ServerProvider[];
    const starting = {
      ...projection,
      runs: [
        ...projection.runs,
        {
          ...projection.runs[0]!,
          ...run("target", 2, to, "destination"),
          status: "starting" as const,
          startedAt: null,
          contextHandoffId: ContextHandoffId.make("handoff"),
        },
      ],
    };

    expect(resolvePendingHandoff(projection, selection, providers)).not.toBeNull();
    expect(resolvePendingHandoff(starting, selection, providers)).toBeNull();
    const cancelled = {
      ...projection.runs[0]!,
      ...run("later", 3, to, "destination"),
      status: "cancelled" as const,
      startedAt: null,
    };
    expect(
      resolvePendingHandoff(
        { ...starting, runs: [...starting.runs, cancelled] },
        selection,
        providers,
      ),
    ).toBeNull();
    expect(
      resolvePendingHandoff(starting, { instanceId: from, model: "source" }, providers),
    ).toBeNull();
    expect(
      resolvePendingHandoff(
        {
          ...starting,
          turnItems: [{ ...starting.visibleTurnItems[0]!.item, runId: RunId.make("target") }],
        },
        { instanceId: from, model: "source" },
        providers,
      ),
    ).toEqual({
      from: [selection],
      to: { instanceId: from, model: "source" },
    });
  });

  it.each(["preparing", "queued", "failed", "cancelled", "rolled_back"] as const)(
    "keeps the preview when an unstarted handoff run is %s",
    (status) => {
      const selection = { instanceId: to, model: "destination" };
      const unstarted = {
        ...projection,
        runs: [
          ...projection.runs,
          {
            ...projection.runs[0]!,
            ...run("target", 2, to, "destination"),
            status,
            startedAt: null,
            contextHandoffId: ContextHandoffId.make("handoff"),
          },
        ],
      };

      expect(resolvePendingHandoff(unstarted, selection, [])).toEqual({
        from: [{ instanceId: from, model: "source" }],
        to: selection,
      });
    },
  );

  it("appears on selection, updates the destination, and disappears on returning", () => {
    expect(resolvePendingHandoff(projection, { instanceId: to, model: "first" }, [])).toEqual({
      from: [{ instanceId: from, model: "source" }],
      to: { instanceId: to, model: "first" },
    });
    expect(
      resolvePendingHandoff(projection, { instanceId: to, model: "second" }, [])?.to.model,
    ).toBe("second");
    expect(resolvePendingHandoff(projection, { instanceId: from, model: "source" }, [])).toBeNull();
    expect(resolvePendingHandoff(projection, { instanceId: from, model: "other" }, [])).toBeNull();
  });
  it("stays hidden while the thread's timeline is empty", () => {
    const empty = { ...projection, visibleTurnItems: [] };
    expect(resolvePendingHandoff(empty, { instanceId: to, model: "first" }, [])).toBeNull();
    // Paging can leave a window of only tool rows after the prompt.
    const toolRowsOnly = {
      ...projection,
      visibleTurnItems: [
        { item: { type: "command_execution", runId: RunId.make("source"), input: "pwd" } },
      ],
    } as unknown as OrchestrationV2ThreadProjection;
    expect(
      resolvePendingHandoff(toolRowsOnly, { instanceId: to, model: "first" }, [])?.to.model,
    ).toBe("first");
  });
  it("resumes compatible account overlays without showing a handoff", () => {
    const providers = [from, to].map((instanceId) => ({
      instanceId,
      driver: "codex",
      continuation: { groupKey: "shared" },
    })) as unknown as ServerProvider[];
    expect(
      resolvePendingHandoff(projection, { instanceId: to, model: "target" }, providers),
    ).toBeNull();
  });
});

describe("model switch change", () => {
  const selection = (model: string, options?: Record<string, string>) => ({
    instanceId: from,
    model,
    ...(options === undefined
      ? {}
      : { options: Object.entries(options).map(([id, value]) => ({ id, value })) }),
  });
  const providers = [
    {
      instanceId: from,
      models: ["gpt", "mini"].map((slug) => ({
        slug,
        capabilities: {
          optionDescriptors: [
            { id: "serviceTier", type: "select", options: [{ id: "fast", label: "Fast" }] },
            {
              id: "thought_level",
              type: "select",
              role: "reasoning",
              options: [
                { id: "medium", label: "Medium", isDefault: true },
                { id: "high", label: "High" },
              ],
            },
          ],
        },
      })),
    },
  ] as unknown as ServerProvider[];

  it("shows only what changed, reading an unset effort as the default", () => {
    expect(
      resolveModelSwitchChange(
        { from: selection("gpt"), to: selection("gpt", { thought_level: "high" }) },
        providers,
      ),
    ).toEqual({ modelChanged: false, effort: { from: "Medium", to: "High" } });
    expect(
      resolveModelSwitchChange({ from: selection("gpt"), to: selection("mini") }, providers),
    ).toEqual({ modelChanged: true, effort: null });
  });

  it("ignores changes the user cannot see", () => {
    expect(
      resolveModelSwitchChange(
        { from: selection("gpt"), to: selection("gpt", { thought_level: "medium" }) },
        providers,
      ),
    ).toBeNull();
    expect(
      resolveModelSwitchChange(
        { from: selection("gpt"), to: selection("gpt", { serviceTier: "fast" }) },
        providers,
      ),
    ).toBeNull();
    // A cataloged model without an effort control ignores stale effort options.
    expect(
      resolveModelSwitchChange(
        {
          from: selection("plain", { reasoningEffort: "low" }),
          to: selection("plain", { reasoningEffort: "high" }),
        },
        [{ instanceId: from, models: [{ slug: "plain" }] }] as unknown as ServerProvider[],
      ),
    ).toBeNull();
  });

  it("falls back to stated efforts without a catalog", () => {
    expect(
      resolveModelSwitchChange(
        {
          from: selection("gpt", { reasoningEffort: "low" }),
          to: selection("gpt", { reasoningEffort: "high" }),
        },
        [],
      ),
    ).toEqual({ modelChanged: false, effort: { from: "low", to: "high" } });
    expect(
      resolveModelSwitchChange(
        {
          from: selection("pi", { thinking: "low" }),
          to: selection("pi", { thinking: "high" }),
        },
        [],
      ),
    ).toEqual({ modelChanged: false, effort: { from: "low", to: "high" } });
    expect(
      resolveModelSwitchChange(
        { from: selection("gpt"), to: selection("gpt", { reasoningEffort: "high" }) },
        [],
      ),
    ).toBeNull();
  });
});

describe("pending same-provider model switch", () => {
  const THREAD_ID = ThreadId.make("thread-pending-model-switch");
  const AT = DateTime.makeUnsafe("2026-03-17T19:12:28.000Z");
  const CLAUDE = ProviderInstanceId.make("claudeAgent");
  const CODEX = ProviderInstanceId.make("codex");
  const CODEX_WORK = ProviderInstanceId.make("codex_work");

  const makeSelection = (
    instanceId: ProviderInstanceId,
    model: string,
    options?: Record<string, string>,
  ): ModelSelection => ({
    instanceId,
    model,
    ...(options === undefined
      ? {}
      : { options: Object.entries(options).map(([id, value]) => ({ id, value })) }),
  });

  const makeRun = (
    id: string,
    ordinal: number,
    modelSelection: ModelSelection,
    overrides: Partial<OrchestrationV2Run> = {},
  ): OrchestrationV2Run => ({
    id: RunId.make(id),
    threadId: THREAD_ID,
    ordinal,
    providerInstanceId: modelSelection.instanceId,
    modelSelection,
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
  });

  const makeUserItem = (
    runId: string,
    ordinal: number,
  ): Extract<OrchestrationV2TurnItem, { type: "user_message" }> => ({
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
    text: "prompt",
    attachments: [],
    inputIntent: "turn_start",
    createdBy: "user",
    creationSource: "web",
  });

  const makeReply = (runId: string, ordinal: number): OrchestrationV2TurnItem => ({
    ...makeUserItem(runId, ordinal),
    type: "assistant_message",
    messageId: MessageId.make(`reply-${runId}`),
    text: "answer",
    streaming: false,
  });

  const makeVisible = (items: ReadonlyArray<OrchestrationV2TurnItem>) =>
    items.map((turnItem, position) => ({
      position,
      visibility: "local" as const,
      sourceThreadId: THREAD_ID,
      sourceItemId: turnItem.id,
      item: turnItem,
    }));

  const modelCapabilities = {
    optionDescriptors: [
      { id: "serviceTier", type: "select", options: [{ id: "fast", label: "Fast" }] },
      {
        id: "reasoningEffort",
        type: "select",
        role: "reasoning",
        options: [
          { id: "medium", label: "Medium", isDefault: true },
          { id: "high", label: "High" },
        ],
      },
    ],
  };

  const providers = [
    {
      instanceId: CLAUDE,
      driver: ProviderDriverKind.make("claudeAgent"),
      models: [
        { slug: "claude-opus-4-6", capabilities: modelCapabilities },
        { slug: "claude-sonnet-4-6", capabilities: modelCapabilities },
      ],
    },
    {
      instanceId: CODEX,
      driver: ProviderDriverKind.make("codex"),
      models: [
        { slug: "gpt-5.4", capabilities: modelCapabilities },
        { slug: "gpt-5.5", capabilities: modelCapabilities },
      ],
    },
    {
      instanceId: CODEX_WORK,
      driver: ProviderDriverKind.make("codex"),
      models: [{ slug: "gpt-5.5", capabilities: modelCapabilities }],
    },
  ] as unknown as ReadonlyArray<ServerProvider>;

  it("tracks model and effort switches and clears when switching back or after sending", () => {
    const opus = makeSelection(CLAUDE, "claude-opus-4-6");
    const opusHigh = makeSelection(CLAUDE, "claude-opus-4-6", { reasoningEffort: "high" });
    const sonnet = makeSelection(CLAUDE, "claude-sonnet-4-6");
    const base = {
      runs: [makeRun("r1", 1, opus)],
      visibleTurnItems: makeVisible([makeReply("r1", 1)]),
    };

    expect(resolvePendingModelSwitch(base, sonnet, providers)).toEqual({
      modelSwitch: { from: opus, to: sonnet },
      change: { modelChanged: true, effort: null },
    });
    expect(resolvePendingModelSwitch(base, opusHigh, providers)).toEqual({
      modelSwitch: { from: opus, to: opusHigh },
      change: { modelChanged: false, effort: { from: "Medium", to: "High" } },
    });
    // Switching back to the prior model/effort or changing only hidden options clears the notice.
    expect(resolvePendingModelSwitch(base, opus, providers)).toBeNull();
    const sent: OrchestrationV2ConversationMessage = {
      id: MessageId.make("msg-r1"),
      threadId: THREAD_ID,
      runId: RunId.make("r1"),
      nodeId: null,
      role: "user",
      createdBy: "user",
      creationSource: "web",
      text: "run once",
      context: { version: 1, records: [], oneOffModelSelection: sonnet },
      attachments: [],
      streaming: false,
      createdAt: AT,
      updatedAt: AT,
    };
    const afterOneOff = { ...base, messages: [sent] };
    expect(resolvePendingModelSwitch(afterOneOff, opus, providers, { hasDraft: false })).toBeNull();
    expect(resolvePendingModelSwitch(afterOneOff, sonnet, providers)).toBeNull();
    expect(
      resolvePendingModelSwitch(afterOneOff, opus, providers, { hasDraft: true })?.modelSwitch,
    ).toEqual({ from: sonnet, to: opus });
    expect(
      resolvePendingModelSwitch(
        base,
        makeSelection(CLAUDE, "claude-opus-4-6", {
          reasoningEffort: "medium",
          serviceTier: "fast",
        }),
        providers,
      ),
    ).toBeNull();

    // Immediately after sending (`starting` / `running` / `completed`), the banner disappears.
    const starting = {
      ...base,
      runs: [...base.runs, makeRun("r2", 2, sonnet, { status: "starting", startedAt: null })],
    };
    expect(resolvePendingModelSwitch(starting, sonnet, providers)).toBeNull();
    expect(resolvePendingModelSwitch(starting, opus, providers)).toEqual({
      modelSwitch: { from: sonnet, to: opus },
      change: { modelChanged: true, effort: null },
    });

    const running = {
      ...base,
      runs: [...base.runs, makeRun("r2", 2, sonnet, { status: "running", startedAt: AT })],
    };
    expect(resolvePendingModelSwitch(running, sonnet, providers)).toBeNull();
  });

  it("stays hidden on empty threads, armed /clear, and cross-instance handoffs", () => {
    const opus = makeSelection(CLAUDE, "claude-opus-4-6");
    const sonnet = makeSelection(CLAUDE, "claude-sonnet-4-6");
    const gpt = makeSelection(CODEX, "gpt-5.4");
    const gptNext = makeSelection(CODEX_WORK, "gpt-5.5");

    expect(resolvePendingModelSwitch(null, sonnet, providers)).toBeNull();
    expect(
      resolvePendingModelSwitch(
        { runs: [makeRun("r1", 1, opus)], visibleTurnItems: [] },
        sonnet,
        providers,
      ),
    ).toBeNull();

    const started = {
      runs: [makeRun("r1", 1, opus)],
      visibleTurnItems: makeVisible([makeReply("r1", 1)]),
    };
    expect(
      resolvePendingModelSwitch(started, sonnet, providers, { freshContext: true }),
    ).toBeNull();
    expect(resolvePendingModelSwitch(started, gpt, providers)).toBeNull();

    // Different instances of the same driver without a shared continuation group need handoff.
    const codexStarted = {
      runs: [makeRun("r1", 1, gpt)],
      visibleTurnItems: makeVisible([makeReply("r1", 1)]),
    };
    expect(resolvePendingModelSwitch(codexStarted, gptNext, providers)).toBeNull();

    // Compatible account overlays sharing driver + continuation groupKey continue in-session.
    const sharedOverlayProviders = [
      {
        instanceId: CODEX,
        driver: ProviderDriverKind.make("codex"),
        continuation: { groupKey: "shared-acct" },
        models: [{ slug: "gpt-5.4", capabilities: modelCapabilities }],
      },
      {
        instanceId: CODEX_WORK,
        driver: ProviderDriverKind.make("codex"),
        continuation: { groupKey: "shared-acct" },
        models: [
          { slug: "gpt-5.4", capabilities: modelCapabilities },
          { slug: "gpt-5.5", capabilities: modelCapabilities },
        ],
      },
    ] as unknown as ReadonlyArray<ServerProvider>;
    expect(resolvePendingModelSwitch(codexStarted, gptNext, sharedOverlayProviders)).toEqual({
      modelSwitch: { from: gpt, to: gptNext },
      change: { modelChanged: true, effort: null },
    });
    expect(
      resolvePendingModelSwitch(
        codexStarted,
        makeSelection(CODEX_WORK, "gpt-5.4"),
        sharedOverlayProviders,
      ),
    ).toBeNull();
  });

  it.each(["failed", "cancelled", "preparing", "queued", "rolled_back"] as const)(
    "ignores unstarted %s runs when determining the prior model",
    (status: OrchestrationV2RunStatus) => {
      const opus = makeSelection(CLAUDE, "claude-opus-4-6");
      const sonnet = makeSelection(CLAUDE, "claude-sonnet-4-6");
      const withUnstarted = {
        runs: [makeRun("r1", 1, opus), makeRun("r2", 2, sonnet, { status, startedAt: null })],
        visibleTurnItems: makeVisible([makeReply("r1", 1)]),
      };
      expect(resolvePendingModelSwitch(withUnstarted, sonnet, providers)).toEqual({
        modelSwitch: { from: opus, to: sonnet },
        change: { modelChanged: true, effort: null },
      });
      expect(resolvePendingModelSwitch(withUnstarted, opus, providers)).toBeNull();
    },
  );

  it.each(["failed", "cancelled", "interrupted"] as const)(
    "uses the same evidence for a %s handoff and model switch",
    (status) => {
      const before = makeSelection(CLAUDE, "claude-opus-4-6");
      const after = makeSelection(CLAUDE, "claude-sonnet-4-6");
      const target = makeSelection(CODEX, "gpt-5.4");
      const prompt = makeUserItem("r2", 2);
      const submitted = {
        runs: [makeRun("r1", 1, before), makeRun("r2", 2, after, { status })],
        visibleTurnItems: makeVisible([
          makeReply("r1", 1),
          prompt,
          {
            ...prompt,
            type: "error",
            id: TurnItemId.make("failed-start"),
            failure: {
              class: "provider_error",
              message: "Turn failed to start",
              code: null,
              retryable: true,
            },
          },
        ]),
      };
      expect(resolvePendingHandoff(submitted, target, providers)?.from).toEqual([before]);
      expect(resolvePendingModelSwitch(submitted, after, providers)?.modelSwitch.from).toEqual(
        before,
      );
      const partial = { ...submitted, turnItems: [makeReply("r2", 3)] };
      expect(resolvePendingHandoff(partial, target, providers)?.from).toEqual([after]);
      expect(resolvePendingModelSwitch(partial, before, providers)?.modelSwitch.from).toEqual(
        after,
      );
    },
  );

  it("respects /clear context boundaries, zero-item runs, and paged history", () => {
    const opus = makeSelection(CLAUDE, "claude-opus-4-6");
    const sonnet = makeSelection(CLAUDE, "claude-sonnet-4-6");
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

    // Started failed fresh-context run with zero committed items creates a boundary without leaking r1.
    const clearedFailed = {
      runs: [
        makeRun("r1", 1, opus),
        makeRun("r2", 2, sonnet, { freshContext: true, status: "failed", startedAt: AT }),
      ],
      visibleTurnItems: makeVisible([makeReply("r1", 1), reasoningOnly]),
    };
    expect(resolvePendingModelSwitch(clearedFailed, sonnet, providers)).toBeNull();
    expect(resolvePendingModelSwitch(clearedFailed, opus, providers)).toBeNull();

    // Unstarted cancelled /clear and scheduled freshContext runs do not erase the active baseline.
    const scheduledMsg: OrchestrationV2ConversationMessage = {
      id: MessageId.make("msg-r4"),
      threadId: THREAD_ID,
      runId: RunId.make("r4"),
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
    const afterClear = {
      runs: [
        makeRun("r1", 1, opus),
        makeRun("r2", 2, sonnet, { freshContext: true }),
        makeRun("r3", 3, opus, { freshContext: true, status: "cancelled", startedAt: null }),
        makeRun("r4", 4, opus, { freshContext: true, status: "failed", startedAt: AT }),
      ],
      messages: [scheduledMsg],
      visibleTurnItems: makeVisible([makeReply("r1", 1), makeReply("r2", 2)]),
    };
    expect(resolvePendingModelSwitch(afterClear, opus, providers)).toEqual({
      modelSwitch: { from: sonnet, to: opus },
      change: { modelChanged: true, effort: null },
    });
    expect(resolvePendingModelSwitch(afterClear, sonnet, providers)).toBeNull();

    // An earlier completed run is eligible only if some output survives paging.
    const paged = {
      runs: [makeRun("r1", 1, opus), makeRun("r2", 2, sonnet, { status: "failed", startedAt: AT })],
      visibleTurnItems: makeVisible([reasoningOnly]),
      messages: [
        {
          ...scheduledMsg,
          id: MessageId.make("reply-r1"),
          runId: RunId.make("r1"),
          role: "assistant" as const,
          text: "earlier answer",
        },
      ],
    };
    expect(
      resolvePendingModelSwitch({ ...paged, messages: [] }, sonnet, providers, {
        hasMoreHistory: true,
      }),
    ).toBeNull();
    expect(resolvePendingModelSwitch(paged, sonnet, providers, { hasMoreHistory: true })).toEqual({
      modelSwitch: { from: opus, to: sonnet },
      change: { modelChanged: true, effort: null },
    });
  });
});
