import { presentThreadShell } from "./models.ts";
import { threadKey } from "./entities.ts";
import { buildPendingUserInputAnswers } from "./pendingUserInput.ts";
import {
  EnvironmentId,
  EventId,
  MessageId,
  ProviderInstanceId,
  RunId,
  ThreadId,
  type ScopedThreadRef,
  NodeId,
  ProviderSessionId,
  RuntimeRequestId,
  TurnItemId,
  type OrchestrationV2ExecutionNode,
  type OrchestrationV2Run,
  type OrchestrationV2ThreadProjection,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it, vi } from "vite-plus/test";
import { Atom, AtomRegistry, AsyncResult } from "effect/reactivity";
import * as Cause from "effect/Cause";
import {
  applyOrchestrationV2ProjectionEvent,
  getProjectionArrayReplacementIndex,
} from "./orchestrationV2Projection.ts";
import { v2Now, v2Projection, v2ThreadShell } from "./orchestrationV2TestFixtures.ts";
import {
  comparePendingRuntimeRequests,
  derivePendingRuntimeRequestSummary,
  selectPendingRuntimeRequest,
} from "./threadAttention.ts";
import {
  createQuestionHistoryProjector,
  createChildThreadApprovalsAtom,
  type PendingThreadRequests,
  derivePendingThreadRequests,
  deriveResolvedApprovalAudits,
  declinePendingApprovals,
  sendApprovalFeedback,
  makeThreadRequestsResolvedAnnouncer,
  onThreadRequestsResolved,
  pruneResolvedUserInputDrafts,
  resolvedQuestionDraftKeys,
  seedUserInputDraftAnswers,
  userInputDraftKey,
  type ApprovalResponder,
  type ThreadRequestsResolved,
  type ThreadPendingApproval,
} from "./threadRequests.ts";

const requestId = RuntimeRequestId.make("async-question");
const nodeId = NodeId.make("async-question-node");

describe("declining approvals before sending", () => {
  const approval: ThreadPendingApproval = {
    requestId,
    requestKind: "command",
    createdAt: "2026-10-19T00:00:00Z",
    responseCapability: "live",
  };
  const second: ThreadPendingApproval = {
    ...approval,
    requestId: RuntimeRequestId.make("second-approval"),
  };

  it("declines every pending approval before the send continues", async () => {
    let resolve!: (value: Awaited<ReturnType<ApprovalResponder>>) => void;
    const firstResponse = new Promise<Awaited<ReturnType<ApprovalResponder>>>((done) => {
      resolve = done;
    });
    const respond = vi.fn<ApprovalResponder>(async (id) =>
      id === requestId ? firstResponse : AsyncResult.success(undefined),
    );
    const send = vi.fn();
    const submission = (async () => {
      if (await declinePendingApprovals([approval, second], respond)) send();
    })();
    expect(respond).toHaveBeenCalledWith(requestId, "decline");
    expect(send).not.toHaveBeenCalled();
    resolve(AsyncResult.success(undefined));
    await submission;
    expect(respond).toHaveBeenCalledWith(second.requestId, "decline");
    expect(send).toHaveBeenCalledOnce();
  });

  it.each([AsyncResult.failure(Cause.fail("decline failed")), undefined])(
    "does not send when a decline is unsuccessful: %s",
    async (response) => {
      const send = vi.fn();
      if (await declinePendingApprovals([approval], async () => response)) send();
      expect(send).not.toHaveBeenCalled();
    },
  );

  it("skips approvals the provider can no longer answer", async () => {
    const respond = vi.fn(async () => AsyncResult.success(undefined));
    expect(
      await declinePendingApprovals(
        [{ ...approval, responseCapability: "not_resumable" }],
        respond,
      ),
    ).toBe(true);
    expect(respond).not.toHaveBeenCalled();
  });

  it("sends feedback only to the displayed request, leaving other approvals pending", async () => {
    const respond = vi.fn<ApprovalResponder>(async () => AsyncResult.success(undefined));
    const pending = derivePendingThreadRequests({
      runtimeRequests: [
        {
          ...projection.runtimeRequests[0]!,
          kind: "command",
          responseCapability: {
            type: "live",
            providerSessionId: ProviderSessionId.make("claude-session"),
            supportsFeedback: true,
          },
        },
        { ...projection.runtimeRequests[0]!, id: second.requestId, kind: "command" },
      ],
      turnItems: [],
    });
    expect(await sendApprovalFeedback(pending.approvals[0]!, "  Safer please.  ", respond)).toBe(
      true,
    );
    expect(respond.mock.calls).toEqual([[approval.requestId, "decline", "Safer please."]]);
  });

  it("keeps feedback unsent when unsupported, stale, empty or rejected", async () => {
    const respond = vi.fn<ApprovalResponder>(async () => AsyncResult.failure(Cause.fail("failed")));
    expect(await sendApprovalFeedback(approval, "Safer please.", respond)).toBe(false);
    expect(
      await sendApprovalFeedback(
        { ...approval, supportsFeedback: true, responseCapability: "not_resumable" },
        "Safer please.",
        respond,
      ),
    ).toBe(false);
    expect(await sendApprovalFeedback({ ...approval, supportsFeedback: true }, "  ", respond)).toBe(
      false,
    );
    expect(respond).not.toHaveBeenCalled();
    expect(
      await sendApprovalFeedback({ ...approval, supportsFeedback: true }, "Safer please.", respond),
    ).toBe(false);
  });

  it("lets the user answer a local expert edit approval with a safe once-only fallback", () => {
    const pending = derivePendingThreadRequests({
      runtimeRequests: [
        {
          ...projection.runtimeRequests[0]!,
          kind: "file-change",
          responseCapability: { type: "local_approval" },
        },
      ],
      turnItems: [],
    });
    expect(pending.approvals).toMatchObject([
      {
        requestId,
        requestKind: "file-change",
        responseCapability: "live",
        options: [
          { decision: "cancel", label: "Cancel" },
          { decision: "decline", label: "Decline" },
          { decision: "accept", label: "Allow once" },
        ],
      },
    ]);
    expect(pending.approvals[0]?.supportsFeedback).toBeUndefined();
  });

  it("preserves explicit options on local approvals and leaves live defaults unset", () => {
    const sessionOptions = [
      { decision: "cancel" as const, label: "Cancel" },
      { decision: "decline" as const, label: "Decline" },
      { decision: "acceptForSession" as const, label: "Always allow this session" },
      { decision: "accept" as const, label: "Allow once" },
    ];
    const pending = derivePendingThreadRequests({
      runtimeRequests: [
        {
          ...projection.runtimeRequests[0]!,
          kind: "permission",
          responseCapability: { type: "local_approval" },
        },
        {
          ...projection.runtimeRequests[0]!,
          id: second.requestId,
          kind: "command",
          responseCapability: {
            type: "live",
            providerSessionId: ProviderSessionId.make("live-session"),
          },
        },
      ],
      turnItems: [
        {
          id: TurnItemId.make("local-approval-item"),
          threadId: v2Projection.thread.id,
          runId: null,
          nodeId,
          providerThreadId: null,
          providerTurnId: null,
          nativeItemRef: null,
          parentItemId: null,
          ordinal: 0,
          status: "waiting",
          title: null,
          startedAt: v2Now,
          completedAt: null,
          updatedAt: v2Now,
          type: "approval_request",
          requestId,
          requestKind: "permission",
          prompt: "Allow edit",
          options: sessionOptions,
        },
      ],
    });
    expect(pending.approvals[0]?.options).toEqual(sessionOptions);
    expect(pending.approvals[1]?.options).toBeUndefined();
  });

  it("skips scanning turnItems when there are no actionable pending requests", () => {
    let reads = 0;
    const turnItems = new Proxy(projection.turnItems, {
      get(target, property, receiver) {
        if (typeof property === "string" && /^\d+$/.test(property)) reads++;
        return Reflect.get(target, property, receiver);
      },
    });
    const pending = derivePendingThreadRequests({
      runtimeRequests: [
        { ...projection.runtimeRequests[0]!, status: "resolved" },
        { ...projection.runtimeRequests[0]!, id: second.requestId, kind: "auth_refresh" },
      ],
      turnItems,
    });
    expect(pending).toEqual({ approvals: [], userInputs: [] });
    expect(reads).toBe(0);
  });

  it("resolves multiple pending requests in a single reverse pass with last-item precedence", () => {
    const approvalA = RuntimeRequestId.make("approval-a");
    const approvalB = RuntimeRequestId.make("approval-b");
    const questionId = RuntimeRequestId.make("question-c");
    const baseItem = {
      threadId: v2Projection.thread.id,
      runId: null,
      nodeId,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      status: "waiting" as const,
      title: null,
      startedAt: v2Now,
      completedAt: null,
      updatedAt: v2Now,
    };
    const rawTurnItems: OrchestrationV2ThreadProjection["turnItems"] = [
      {
        ...baseItem,
        id: TurnItemId.make("early-approval-a"),
        ordinal: 0,
        type: "approval_request",
        requestId: approvalA,
        requestKind: "command",
        prompt: "stale prompt",
      },
      {
        ...baseItem,
        id: TurnItemId.make("latest-approval-a"),
        ordinal: 1,
        type: "approval_request",
        requestId: approvalA,
        requestKind: "command",
        prompt: "latest prompt A",
      },
      {
        ...baseItem,
        id: TurnItemId.make("latest-approval-b"),
        ordinal: 2,
        type: "approval_request",
        requestId: approvalB,
        requestKind: "file-change",
        prompt: "latest prompt B",
      },
      {
        ...baseItem,
        id: TurnItemId.make("latest-question-c"),
        ordinal: 3,
        type: "user_input_request",
        requestId: questionId,
        responseMode: "message",
        questions: [
          {
            id: "next",
            header: "Next",
            question: "Proceed?",
            options: [{ label: "Yes", value: "yes", description: "" }],
          },
        ],
      },
    ];
    const readIndices: number[] = [];
    const turnItems = new Proxy(rawTurnItems, {
      get(target, property, receiver) {
        if (typeof property === "string" && /^\d+$/.test(property)) {
          readIndices.push(Number(property));
        }
        return Reflect.get(target, property, receiver);
      },
    });
    const pending = derivePendingThreadRequests({
      runtimeRequests: [
        { ...projection.runtimeRequests[0]!, id: approvalA, kind: "command" },
        { ...projection.runtimeRequests[0]!, id: approvalB, kind: "file-change" },
        { ...projection.runtimeRequests[0]!, id: questionId, kind: "user_input" },
      ],
      turnItems,
    });
    expect(pending.approvals.map((entry) => [entry.requestId, entry.detail])).toEqual([
      [approvalA, "latest prompt A"],
      [approvalB, "latest prompt B"],
    ]);
    expect(pending.userInputs.map((entry) => entry.requestId)).toEqual([questionId]);
    // Reverse single-pass stops as soon as all three latest items (indices 3, 2, 1) are found.
    expect(readIndices).toEqual([3, 2, 1]);
  });
});

describe("pruning resolved user input drafts", () => {
  const answered = userInputDraftKey("env", "thread", "answered");
  const pending = userInputDraftKey("env", "thread", "pending");
  const otherThread = userInputDraftKey("env", "thread-2", "answered");
  const otherEnvironment = userInputDraftKey("env-2", "thread", "answered");
  const drafts = {
    [answered]: 1,
    [pending]: 2,
    [otherThread]: 3,
    [otherEnvironment]: 4,
  };

  it("drops only the thread's requests that are no longer pending", () => {
    const bareThreadKey = JSON.stringify(["env", "thread"]);
    const nullRequestKey = userInputDraftKey("env", "thread", undefined);
    expect(
      pruneResolvedUserInputDrafts(
        { ...drafts, [bareThreadKey]: 5, [nullRequestKey]: 6 },
        "env",
        "thread",
        ["pending"],
      ),
    ).toEqual({
      [pending]: 2,
      [otherThread]: 3,
      [otherEnvironment]: 4,
      [bareThreadKey]: 5,
    });
  });

  it("returns the same record when nothing resolved", () => {
    expect(pruneResolvedUserInputDrafts(drafts, "env", "thread", ["answered", "pending"])).toBe(
      drafts,
    );
  });
});

describe("resolved question draft keys", () => {
  const prefix = "env:question-thread-";
  const key = (request: string, question: string) =>
    `${prefix}${encodeURIComponent(JSON.stringify([request, question]))}`;

  it("returns the thread's keys for requests that are no longer pending", () => {
    const siblingThreadKey = `env:question-thread-2-${encodeURIComponent(JSON.stringify(["answered", "first"]))}`;
    const malformedPrefixKey = `${prefix}not-json`;
    const keys = [
      key("pending", "first"),
      key("pending", "second"),
      key("pending-2", "first"),
      key("answered", "first"),
      siblingThreadKey,
      malformedPrefixKey,
      "env:question-other-thread-x",
    ];
    expect(resolvedQuestionDraftKeys(keys, prefix, [RuntimeRequestId.make("pending")])).toEqual([
      key("pending-2", "first"),
      key("answered", "first"),
    ]);
  });
});

describe("announcing resolved thread requests", () => {
  const environmentId = EnvironmentId.make("env");
  const threadId = v2Projection.thread.id;
  const first = RuntimeRequestId.make("first");
  const second = RuntimeRequestId.make("second");

  function record() {
    const events: ThreadRequestsResolved[] = [];
    const unsubscribe = onThreadRequestsResolved((event) => events.push(event));
    return { events, [Symbol.dispose]: unsubscribe };
  }

  it("announces the first projection, then only when a request leaves pending", () => {
    using recorder = record();
    const announce = makeThreadRequestsResolvedAnnouncer(environmentId, threadId);

    const pending = (id: RuntimeRequestId) => ({ id, status: "pending" as const });
    announce([pending(first)]);
    announce([pending(first), pending(second)]);
    announce([pending(first), pending(second)]);
    announce([{ id: first, status: "cancelled" }, pending(second)]);
    announce([
      { id: first, status: "cancelled" },
      { id: second, status: "resolved" },
    ]);

    expect(recorder.events).toEqual([
      { environmentId, threadId, pendingRequestIds: [first], unansweredRequestIds: [] },
      { environmentId, threadId, pendingRequestIds: [second], unansweredRequestIds: [first] },
      { environmentId, threadId, pendingRequestIds: [], unansweredRequestIds: [first] },
    ]);
  });
});

describe("initial user input drafts", () => {
  it("partitions multi-select defaults without discarding custom values or overwriting edits", () => {
    const question = {
      id: "multi",
      multiSelect: true,
      initialAnswers: ["a", "b", "other note", "a"],
      options: [
        { label: "Alpha", value: "a", description: "" },
        { label: "b", description: "" },
      ],
    };
    const seeded = seedUserInputDraftAnswers(
      [
        question,
        { ...question, id: "free", options: [], initialAnswers: ["one", "two"] },
        { ...question, id: "exclusive", allowCustomAnswerWithOptions: false },
      ],
      {},
    );
    expect(seeded).toEqual({
      multi: { selectedOptionValues: ["a", "b"], customAnswer: "other note" },
      free: { customAnswer: "one\ntwo" },
      exclusive: { selectedOptionValues: ["a", "b"] },
    });
    const edited = { multi: { selectedOptionValues: ["b"], customAnswer: "edited" } };
    expect(seedUserInputDraftAnswers([question], edited)).toBe(edited);
  });

  it("round-trips mixed array defaults including embedded newlines until edited", () => {
    const question = {
      id: "targets",
      options: [{ label: "Primary", value: "a", description: "" }],
      multiSelect: true,
      customValuesByLine: true,
      minSelections: 3,
      maxSelections: 3,
      initialAnswers: ["a", "one\nsection", "two"],
    };
    const drafts = seedUserInputDraftAnswers([question], {});
    expect(drafts.targets).toEqual({
      selectedOptionValues: ["a"],
      customAnswer: "one\nsection\ntwo",
    });
    expect(buildPendingUserInputAnswers([question], drafts)).toEqual({
      targets: question.initialAnswers,
    });
    expect(
      buildPendingUserInputAnswers([question], {
        targets: { selectedOptionValues: ["a"], customAnswer: "edited\nlast" },
      }),
    ).toEqual({ targets: ["a", "edited", "last"] });
  });

  it("never seeds a hidden Other sentinel into the editable text", () => {
    const options = [{ label: "Additional note", description: "", value: "other", isOther: true }];
    const seeded = seedUserInputDraftAnswers(
      [
        { id: "pair", multiSelect: true, options, initialAnswers: ["other", "explanation"] },
        { id: "single", options, initialAnswer: "other" },
        { id: "closed", options, initialAnswer: "other", allowCustomAnswer: false },
      ],
      {},
    );
    expect(seeded).toEqual({
      pair: { customAnswer: "explanation" },
      closed: { selectedOptionValues: ["other"] },
    });
  });

  const questions = [
    { id: "editor", initialAnswer: "  Proposed commit\n\n" },
    { id: "empty", initialAnswer: "" },
    { id: "ordinary" },
    { id: "choices", initialAnswer: "Ignore this", allowCustomAnswer: false },
  ];

  it("seeds editable answers and preserves edits and selections on later snapshots", () => {
    const seeded = seedUserInputDraftAnswers(questions, {});
    expect(seeded).toEqual({
      editor: { customAnswer: "  Proposed commit\n\n" },
      empty: { customAnswer: "" },
    });
    const edits = {
      ...seeded,
      editor: { customAnswer: "" },
      empty: { selectedOptionValues: ["empty"], customAnswer: "" },
    };
    expect(seedUserInputDraftAnswers(questions, edits)).toEqual(edits);
    expect(
      seedUserInputDraftAnswers(questions, { editor: { customAnswer: "Edited commit" } }).editor,
    ).toEqual({ customAnswer: "Edited commit" });
    expect(seedUserInputDraftAnswers(questions, {}).editor).toEqual({
      customAnswer: "  Proposed commit\n\n",
    });
  });

  it("seeds a question with the id __proto__ as its own draft", () => {
    const seeded = seedUserInputDraftAnswers(
      [
        { id: "__proto__", initialAnswer: "Proposed" },
        { id: "name", initialAnswer: "Control" },
      ],
      {},
    );

    expect(JSON.stringify(seeded)).toBe(
      '{"__proto__":{"customAnswer":"Proposed"},"name":{"customAnswer":"Control"}}',
    );
  });

  it("preselects real option values for initialAnswer and initialAnswers", () => {
    const choiceQuestions = [
      {
        id: "ready",
        allowCustomAnswer: false,
        initialAnswer: "false",
        options: [
          { label: "True", value: "true", description: "" },
          { label: "False", value: "false", description: "" },
        ],
      },
      {
        id: "exactValue",
        allowCustomAnswer: false,
        initialAnswer: " safe:A ",
        options: [{ label: "Option A", value: " safe:A ", description: "" }],
      },
      {
        id: "labelOnlyOption",
        allowCustomAnswer: false,
        initialAnswer: "Keep",
        options: [{ label: "Keep", description: "" }],
      },
      {
        id: "labelNotValue",
        allowCustomAnswer: false,
        initialAnswer: "Engineering",
        options: [{ label: "Engineering", value: "eng", description: "" }],
      },
      {
        id: "tags",
        multiSelect: true,
        allowCustomAnswer: false,
        initialAnswers: ["b", "Beta", "b", "missing"],
        options: [
          { label: "Alpha", value: "a", description: "" },
          { label: "Beta", value: "b", description: "" },
        ],
      },
      {
        id: "singleIgnoresArray",
        multiSelect: false,
        allowCustomAnswer: false,
        initialAnswers: ["a"],
        options: [{ label: "Alpha", value: "a", description: "" }],
      },
      {
        id: "comboFallback",
        initialAnswer: "Custom note",
        options: [{ label: "Alpha", value: "a", description: "" }],
      },
    ];
    const seeded = seedUserInputDraftAnswers(choiceQuestions, {});
    expect(seeded).toEqual({
      ready: { selectedOptionValues: ["false"] },
      exactValue: { selectedOptionValues: [" safe:A "] },
      labelOnlyOption: { selectedOptionValues: ["Keep"] },
      tags: { selectedOptionValues: ["b"] },
      comboFallback: { customAnswer: "Custom note" },
    });
    expect(
      seedUserInputDraftAnswers(choiceQuestions, { ready: { selectedOptionValues: ["true"] } })
        .ready,
    ).toEqual({ selectedOptionValues: ["true"] });
  });
});
const projection: OrchestrationV2ThreadProjection = {
  ...v2Projection,
  runtimeRequests: [
    {
      id: requestId,
      nodeId,
      providerTurnId: null,
      nativeRequestRef: null,
      kind: "user_input",
      status: "pending",
      responseCapability: { type: "message" },
      createdAt: v2Now,
      resolvedAt: null,
    },
  ],
  turnItems: [
    {
      id: TurnItemId.make("async-question-item"),
      threadId: v2Projection.thread.id,
      runId: null,
      nodeId,
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 0,
      status: "completed",
      title: null,
      startedAt: v2Now,
      completedAt: v2Now,
      updatedAt: v2Now,
      type: "user_input_request",
      requestId,
      responseMode: "message",
      questions: [
        {
          id: "next",
          header: "Next",
          question: "What should happen next?",
          required: true,
          allowCustomAnswer: false,
          options: [{ label: "Continue", value: "  continue  ", description: "Resume work" }],
        },
      ],
    },
  ],
};

it("projects a parent review and audits only resolved approvals", () => {
  const approval = {
    ...projection.runtimeRequests[0]!,
    id: RuntimeRequestId.make("approval"),
    kind: "command" as const,
    parentReview: {
      parentThreadId: ThreadId.make("parent"),
      status: "reviewing" as const,
      updatedAt: v2Now,
    },
  };
  const pending = { ...projection, runtimeRequests: [approval] };
  expect(derivePendingThreadRequests(pending).approvals[0]?.parentReview).toEqual(
    approval.parentReview,
  );
  const resolved = applyOrchestrationV2ProjectionEvent(pending, {
    id: EventId.make("resolved"),
    threadId: projection.thread.id,
    occurredAt: v2Now,
    type: "runtime-request.updated",
    payload: {
      ...approval,
      status: "resolved",
      decision: "decline",
      feedback: "Try again",
      resolvedBy: "parent_agent",
      resolutionReason: "Outside scope",
      resolvedAt: v2Now,
    },
  })!;
  expect(resolved.runtimeRequests[0]?.parentReview).toEqual(approval.parentReview);
  const audits = deriveResolvedApprovalAudits([
    ...resolved.runtimeRequests,
    { ...approval, id: RuntimeRequestId.make("pending") },
    { ...projection.runtimeRequests[0]!, status: "resolved" },
    { ...approval, id: RuntimeRequestId.make("expired"), status: "expired" },
  ]);
  expect([...audits]).toEqual([
    [
      approval.id,
      {
        decision: "decline",
        feedback: "Try again",
        resolvedBy: "parent_agent",
        resolutionReason: "Outside scope",
        resolvedAt: "2026-06-20T00:00:00.000Z",
      },
    ],
  ]);
});

describe("pending v2 questions", () => {
  it("keeps message responses available after the originating runtime exits", () => {
    expect(projection.providerSessions).toEqual([]);
    expect(derivePendingThreadRequests(projection).userInputs).toEqual([
      {
        requestId,
        createdAt: "2026-06-20T00:00:00.000Z",
        responseCapability: "message",
        responseMode: "message",
        dismissible: true,
        questions: [
          {
            id: "next",
            header: "Next",
            question: "What should happen next?",
            required: true,
            allowCustomAnswer: false,
            multiSelect: false,
            options: [{ label: "Continue", value: "  continue  ", description: "Resume work" }],
          },
        ],
      },
    ]);
  });

  it("marks message and live questions as dismissible, but not unresumable ones", () => {
    const live = {
      ...projection,
      runtimeRequests: projection.runtimeRequests.map((request) => ({
        ...request,
        responseCapability: {
          type: "live" as const,
          providerSessionId: ProviderSessionId.make("live-session"),
        },
      })),
      turnItems: projection.turnItems.map((item) =>
        item.type === "user_input_request" ? { ...item, responseMode: undefined } : item,
      ),
    };
    const [liveInput] = derivePendingThreadRequests(live).userInputs;
    expect(liveInput?.dismissible).toBe(true);
    expect(liveInput?.responseMode).toBeUndefined();

    const unresumable = {
      ...live,
      runtimeRequests: live.runtimeRequests.map((request) => ({
        ...request,
        responseCapability: { type: "not_resumable" as const, reason: "exited" },
      })),
    };
    expect(derivePendingThreadRequests(unresumable).userInputs[0]?.dismissible).toBe(false);
  });
});

it("restores old text answers without mutating history or replacing unchanged rows", () => {
  const project = createQuestionHistoryProjector();
  const item = projection.turnItems[0]!;
  const row = {
    item,
    position: 0,
    sourceItemId: item.id,
    sourceThreadId: item.threadId,
    visibility: "local" as const,
  };
  const rows = [row];
  const pending = { visibleTurnItems: rows, runtimeRequests: projection.runtimeRequests };
  expect(project(pending)).toBe(rows);
  const answered = {
    ...pending,
    runtimeRequests: [
      {
        ...projection.runtimeRequests[0]!,
        status: "resolved" as const,
        answers: { next: "Continue" },
      },
    ],
  };
  const result = project(answered);
  expect(result[0]?.item).toMatchObject({
    questionAnswer: {
      answers: { next: "Continue" },
      attachmentsByQuestionId: {},
      questionTextById: { next: "What should happen next?" },
    },
  });
  expect(row.item).not.toHaveProperty("questionAnswer");
  expect(project(answered)).toBe(result);
  expect(project({ ...answered, visibleTurnItems: [...rows] })[0]).toBe(result[0]);
});

type QuestionItem = Extract<
  OrchestrationV2ThreadProjection["turnItems"][number],
  { readonly type: "user_input_request" }
>;

describe("question history through exact row replacements", () => {
  const baseItem = {
    threadId: v2Projection.thread.id,
    runId: null,
    nodeId,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    status: "running" as const,
    title: null,
    startedAt: v2Now,
    completedAt: null,
    updatedAt: v2Now,
  };
  const assistantItem = (ordinal: number, text = "Hel") => ({
    ...baseItem,
    id: TurnItemId.make(`assistant-${ordinal}`),
    ordinal,
    type: "assistant_message" as const,
    messageId: MessageId.make(`message-${ordinal}`),
    text,
    streaming: true,
  });
  const localRow = (
    item: OrchestrationV2ThreadProjection["turnItems"][number],
    position: number,
  ) => ({
    item,
    position,
    sourceItemId: item.id,
    sourceThreadId: item.threadId,
    visibility: "local" as const,
  });
  const updated = (
    current: OrchestrationV2ThreadProjection,
    item: OrchestrationV2ThreadProjection["turnItems"][number],
  ) =>
    applyOrchestrationV2ProjectionEvent(current, {
      id: EventId.make(`event-${item.id}`),
      type: "turn-item.updated",
      threadId: current.thread.id,
      occurredAt: v2Now,
      payload: item,
    })!;

  it("reads only the replaced row and leaves the request index alone", () => {
    const size = 1_000;
    const counts = { items: 0, requestIds: 0 };
    const items = Array.from({ length: size }, (_, index) => assistantItem(index));
    const countedRows = items.map((item, index) => {
      const row = localRow(item, index);
      return Object.defineProperty(row, "item", {
        enumerable: true,
        get: () => {
          counts.items += 1;
          return item;
        },
      });
    });
    const countedRequests = Array.from({ length: 400 }, (_, index) => {
      const request = {
        ...projection.runtimeRequests[0]!,
        id: RuntimeRequestId.make(`request-${index}`),
      };
      return Object.defineProperty(request, "id", {
        enumerable: true,
        get: () => {
          counts.requestIds += 1;
          return RuntimeRequestId.make(`request-${index}`);
        },
      });
    });
    const initial: OrchestrationV2ThreadProjection = {
      ...v2Projection,
      turnItems: items,
      visibleTurnItems: countedRows,
      runtimeRequests: countedRequests,
    };
    const project = createQuestionHistoryProjector();
    const scan = (current: OrchestrationV2ThreadProjection) => {
      counts.items = 0;
      counts.requestIds = 0;
      const result = project(current);
      return { result, ...counts };
    };
    expect(scan(initial)).toMatchObject({ items: size, requestIds: 400 });

    const adjacent = updated(initial, assistantItem(size - 1, "Hello"));
    const hinted = scan(adjacent);
    expect(hinted.result).toBe(adjacent.visibleTurnItems);
    expect(hinted).toMatchObject({ items: 0, requestIds: 0 });

    // A skipped delta has no hint for this exact pair, so it scans again.
    const skipped = updated(
      updated(adjacent, assistantItem(size - 1, "Hello t")),
      assistantItem(size - 1, "Hello there"),
    );
    const fallback = scan(skipped);
    expect(fallback.result).toBe(skipped.visibleTurnItems);
    expect(fallback).toMatchObject({ items: size - 1, requestIds: 0 });

    const question = projection.turnItems[0]!;
    const answered = {
      ...initial,
      runtimeRequests: [
        { ...projection.runtimeRequests[0]!, status: "resolved" as const, answers: { next: "Go" } },
      ],
      turnItems: [question, ...items.slice(1)],
      visibleTurnItems: [localRow(question, 0), ...countedRows.slice(1)],
    };
    const overlaid = scan(answered).result;
    const next = updated(answered, assistantItem(size - 1, "More"));
    const streamed = scan(next);
    expect(streamed.items).toBe(0);
    expect(streamed.result[0]).toBe(overlaid[0]);
    expect(streamed.result.at(-1)).toBe(next.visibleTurnItems.at(-1));
    expect(getProjectionArrayReplacementIndex(overlaid, streamed.result)).toBe(size - 1);
    expect(scan(next).result).toBe(streamed.result);
    const skippedNext = updated(updated(next, assistantItem(1, "A")), assistantItem(2, "B"));
    expect(scan(skippedNext).result).toEqual(createQuestionHistoryProjector()(skippedNext));
  });

  it("matches a full projection through streamed rows, request changes and answers", () => {
    const question = projection.turnItems[0] as QuestionItem;
    const resolved = (answers: Record<string, string>) => ({
      ...projection.runtimeRequests[0]!,
      status: "resolved" as const,
      answers,
    });
    const explicitRequestId = RuntimeRequestId.make("explicit-question");
    const explicitAnswer = {
      requestId: explicitRequestId,
      answers: { next: "Explicit" },
      attachmentsByQuestionId: {},
      questionTextById: { next: "What should happen next?" },
    };
    const unanswered: QuestionItem = {
      ...question,
      id: TurnItemId.make("explicit-question-item"),
      ordinal: 1,
      requestId: explicitRequestId,
    };
    const explicit: QuestionItem = { ...unanswered, questionAnswer: explicitAnswer };
    const explicitRequest = {
      ...resolved({ next: "From request" }),
      id: explicitRequestId,
    };
    const stream = assistantItem(2);
    const inherited = {
      ...localRow({ ...question, id: TurnItemId.make("inherited-question-item") }, 3),
      visibility: "inherited" as const,
      sourceThreadId: ThreadId.make("parent-thread"),
    };
    const turnItems = [question, explicit, stream];
    let current: OrchestrationV2ThreadProjection = {
      ...v2Projection,
      turnItems,
      visibleTurnItems: [...turnItems.map(localRow), inherited],
      runtimeRequests: [projection.runtimeRequests[0]!, explicitRequest],
    };
    const project = createQuestionHistoryProjector();
    const step = (next: OrchestrationV2ThreadProjection) => {
      current = next;
      const result = project(next);
      expect(result).toEqual(createQuestionHistoryProjector()(next));
      return result;
    };
    const answerOf = (rows: ReadonlyArray<{ readonly item: unknown }>, index: number) =>
      (rows[index]!.item as { readonly questionAnswer?: { readonly answers: unknown } })
        .questionAnswer?.answers;

    expect(step(current)).toBe(current.visibleTurnItems);
    expect(step(updated(current, assistantItem(2, "Hello")))).toBe(current.visibleTurnItems);

    // The last duplicate request wins, and every row asking it gets the answer.
    const answered = step({
      ...current,
      runtimeRequests: [
        projection.runtimeRequests[0]!,
        resolved({ next: "Continue" }),
        explicitRequest,
      ],
    });
    expect(answerOf(answered, 0)).toEqual({ next: "Continue" });
    expect(answerOf(answered, 1)).toEqual({ next: "Explicit" });
    expect(answerOf(answered, 3)).toEqual({ next: "Continue" });

    const whileOverlaid = step(updated(current, assistantItem(2, "Hello there")));
    expect(whileOverlaid[0]).toBe(answered[0]);
    expect(whileOverlaid[3]).toBe(answered[3]);

    const changedAnswer = step({
      ...current,
      runtimeRequests: [resolved({ next: "Stop" }), explicitRequest],
    });
    expect(answerOf(changedAnswer, 0)).toEqual({ next: "Stop" });

    const reopened = step({
      ...current,
      runtimeRequests: [projection.runtimeRequests[0]!, explicitRequest],
    });
    expect(reopened).toBe(current.visibleTurnItems);

    // Dropping an explicit answer falls back to its resolved request.
    const restored = step(updated(current, unanswered));
    expect(answerOf(restored, 1)).toEqual({ next: "From request" });

    const retitled: QuestionItem = {
      ...unanswered,
      questions: [{ ...question.questions[0]!, question: "Now what?" }],
    };
    const retitledRows = step(updated(current, retitled));
    expect(retitledRows[1]!.item).toMatchObject({
      questionAnswer: { questionTextById: { next: "Now what?" } },
    });
    expect(step(updated(current, explicit))).toBe(current.visibleTurnItems);
    expect(step(updated(current, stream))).toBe(current.visibleTurnItems);
  });
});

it("loads only child approvals and retains their destination across environments", () => {
  const local = EnvironmentId.make("local");
  const remote = EnvironmentId.make("remote");
  const parent = { environmentId: local, threadId: ThreadId.make("parent") };
  const childId = ThreadId.make("child");
  const children = Atom.make(
    [local, remote].map((environmentId) => ({
      ...presentThreadShell(environmentId, v2ThreadShell),
      id: childId,
      title: environmentId,
      hasPendingApprovals: true,
    })),
  );
  const details = Atom.family((key: string) =>
    Atom.make<PendingThreadRequests | null>({
      approvals: [
        {
          requestId: RuntimeRequestId.make(key),
          requestKind: "command",
          createdAt: "2026-10-19T00:00:00Z",
          responseCapability: "live",
        },
      ],
      userInputs: [],
    }),
  );
  const readDetails = vi.fn((ref: ScopedThreadRef) => details(threadKey(ref)));
  const approvalsAtom = createChildThreadApprovalsAtom({
    childThreadInputsAtom: () => children,
    pendingRequestsAtom: readDetails,
  });
  const registry = AtomRegistry.make();
  const unmount = registry.mount(approvalsAtom(parent));
  const pending = registry.get(approvalsAtom(parent));
  expect(pending.map((entry) => entry.thread)).toEqual(
    [local, remote].map((environmentId) => ({ environmentId, threadId: childId })),
  );
  expect(pending.map((entry) => entry.title)).toEqual(["local", "remote"]);
  const remoteDetails = details(threadKey({ environmentId: remote, threadId: childId }));
  for (const status of ["reviewing", "escalated"] as const) {
    registry.set(remoteDetails, {
      approvals: [
        {
          ...pending[1]!.approval,
          parentReview: { parentThreadId: parent.threadId, status, updatedAt: v2Now },
        },
      ],
      userInputs: [],
    });
    expect(registry.get(approvalsAtom(parent))[1]?.approval.parentReview?.status).toBe(status);
  }
  registry.set(remoteDetails, {
    approvals: [],
    userInputs: [],
  });
  expect(registry.get(approvalsAtom(parent))).toEqual([pending[0]]);
  readDetails.mockClear();
  registry.set(
    children,
    registry
      .get(children)
      .map((child) => ({ ...child, hasPendingApprovals: false, hasPendingUserInput: true })),
  );
  expect(registry.get(approvalsAtom(parent))).toEqual([]);
  expect(readDetails).not.toHaveBeenCalled();
  unmount();
  registry.dispose();
});

describe("thread attention filtering, liveness, priority, and reverse clearing", () => {
  const makeRun = (
    id: string,
    status: OrchestrationV2Run["status"],
    ordinal = 1,
  ): OrchestrationV2Run => ({
    id: RunId.make(id),
    threadId: v2Projection.thread.id,
    ordinal,
    providerInstanceId: v2Projection.thread.providerInstanceId,
    modelSelection: v2Projection.thread.modelSelection,
    providerThreadId: null,
    userMessageId: MessageId.make(`msg-${id}`),
    rootNodeId: NodeId.make(`root-${id}`),
    activeAttemptId: null,
    status,
    requestedAt: v2Now,
    startedAt: v2Now,
    completedAt: null,
    checkpointId: null,
    contextHandoffId: null,
  });

  const makeNode = (
    id: string,
    runId: RunId | null,
    status: OrchestrationV2ExecutionNode["status"],
  ): OrchestrationV2ExecutionNode => ({
    id: NodeId.make(id),
    threadId: v2Projection.thread.id,
    runId,
    parentNodeId: null,
    rootNodeId: NodeId.make(id),
    kind: "approval_request",
    status,
    countsForRun: false,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    runtimeRequestId: null,
    checkpointScopeId: null,
    startedAt: v2Now,
    completedAt: null,
  });

  it("drops terminal live/local_approval requests, drops rolled_back messages, and ignores auth_refresh/dynamic_tool_call", () => {
    const activeRun = makeRun("run-active", "running", 1);
    const doneRun = makeRun("run-done", "completed", 2);
    const rolledBackRun = makeRun("run-rb", "rolled_back", 3);
    const nodes = [
      makeNode("node-active", activeRun.id, "waiting"),
      makeNode("node-done", doneRun.id, "completed"),
      makeNode("node-rb", rolledBackRun.id, "rolled_back"),
    ];
    const baseReq = projection.runtimeRequests[0]!;
    const reqs: OrchestrationV2ThreadProjection["runtimeRequests"] = [
      { ...baseReq, id: RuntimeRequestId.make("auth"), nodeId: nodes[0]!.id, kind: "auth_refresh" },
      {
        ...baseReq,
        id: RuntimeRequestId.make("dyn"),
        nodeId: nodes[0]!.id,
        kind: "dynamic_tool_call",
      },
      {
        ...baseReq,
        id: RuntimeRequestId.make("live-terminal"),
        nodeId: nodes[1]!.id,
        kind: "command",
        responseCapability: { type: "live", providerSessionId: ProviderSessionId.make("s1") },
      },
      {
        ...baseReq,
        id: RuntimeRequestId.make("local-terminal"),
        nodeId: nodes[1]!.id,
        kind: "file-change",
        responseCapability: { type: "local_approval" },
      },
      {
        ...baseReq,
        id: RuntimeRequestId.make("msg-rolled-back"),
        nodeId: nodes[2]!.id,
        kind: "user_input",
        responseCapability: { type: "message" },
      },
      {
        ...baseReq,
        id: RuntimeRequestId.make("msg-completed"),
        nodeId: nodes[1]!.id,
        kind: "user_input",
        responseCapability: { type: "message" },
      },
      {
        ...baseReq,
        id: RuntimeRequestId.make("local-live"),
        nodeId: nodes[0]!.id,
        kind: "command",
        responseCapability: { type: "local_approval" },
      },
    ];
    const userItem = projection.turnItems.find((item) => item.type === "user_input_request");
    expect(userItem).toBeDefined();
    const derived = derivePendingThreadRequests({
      ...projection,
      runs: [activeRun, doneRun, rolledBackRun],
      nodes,
      runtimeRequests: reqs,
      turnItems: [
        {
          ...userItem!,
          id: TurnItemId.make("u-rb"),
          requestId: RuntimeRequestId.make("msg-rolled-back"),
        },
        {
          ...userItem!,
          id: TurnItemId.make("u-ok"),
          requestId: RuntimeRequestId.make("msg-completed"),
        },
      ],
    });
    expect(derived.approvals.map((a) => a.requestId)).toEqual([
      RuntimeRequestId.make("local-live"),
    ]);
    expect(derived.userInputs.map((u) => u.requestId)).toEqual([
      RuntimeRequestId.make("msg-completed"),
    ]);

    // Direct runless local_approval on active gemini-direct stays live until terminal/archived.
    const directNode = makeNode("direct-node:abc", null, "waiting");
    const directReq = {
      ...baseReq,
      id: RuntimeRequestId.make("direct-approval:1"),
      nodeId: directNode.id,
      kind: "command" as const,
      responseCapability: { type: "local_approval" as const },
    };
    const directThread = {
      ...v2Projection.thread,
      modelSelection: {
        instanceId: ProviderInstanceId.make("antigravity"),
        model: "gemini-direct",
      },
    };
    expect(
      selectPendingRuntimeRequest({
        thread: directThread,
        runs: [],
        nodes: [directNode],
        runtimeRequests: [directReq],
      })?.id,
    ).toBe(directReq.id);
    expect(
      selectPendingRuntimeRequest({
        thread: directThread,
        runs: [],
        nodes: [{ ...directNode, status: "completed" }],
        runtimeRequests: [directReq],
      }),
    ).toBeNull();
  });

  it("ranks non-reviewing approvals > reviewing approvals > user_input, then createdAt desc and id desc, and clears in reverse", () => {
    const t1 = DateTime.makeUnsafe("2026-06-20T00:00:01.000Z");
    const t2 = DateTime.makeUnsafe("2026-06-20T00:00:02.000Z");
    const base = projection.runtimeRequests[0]!;
    const mk = (
      id: string,
      kind: OrchestrationV2ThreadProjection["runtimeRequests"][number]["kind"],
      createdAt: DateTime.Utc,
      review?: "reviewing" | "escalated",
    ): OrchestrationV2ThreadProjection["runtimeRequests"][number] => ({
      ...base,
      id: RuntimeRequestId.make(id),
      kind,
      createdAt,
      responseCapability: { type: "message" },
      ...(review !== undefined
        ? {
            parentReview: {
              parentThreadId: ThreadId.make("parent"),
              status: review,
              updatedAt: createdAt,
            },
          }
        : {}),
    });

    const inputOlder = mk("req-z", "user_input", t1);
    const inputNewerA = mk("req-a", "user_input", t2);
    const inputNewerB = mk("req-b", "user_input", t2);
    const reviewingNew = mk("req-rev", "command", t2, "reviewing");
    const escalatedOld = mk("req-esc", "command", t1, "escalated");
    const normalA = mk("req-norm-a", "command", t2);
    const normalB = mk("req-norm-b", "command", t2);

    const ordered = [
      inputOlder,
      reviewingNew,
      inputNewerA,
      escalatedOld,
      normalA,
      inputNewerB,
      normalB,
    ].toSorted(comparePendingRuntimeRequests);

    expect(ordered.map((r) => r.id)).toEqual([
      normalB.id,
      normalA.id,
      escalatedOld.id,
      reviewingNew.id,
      inputNewerB.id,
      inputNewerA.id,
      inputOlder.id,
    ]);

    // Reverse clearing: resolving higher-priority requests steps down cleanly to null.
    const active = [inputNewerB, reviewingNew, normalB];
    expect(derivePendingRuntimeRequestSummary({ runtimeRequests: active })?.id).toBe(normalB.id);
    expect(
      derivePendingRuntimeRequestSummary({
        runtimeRequests: [inputNewerB, reviewingNew, { ...normalB, status: "resolved" }],
      }),
    ).toMatchObject({ id: reviewingNew.id, parentReviewStatus: "reviewing" });
    expect(
      derivePendingRuntimeRequestSummary({
        runtimeRequests: [
          inputNewerB,
          { ...reviewingNew, status: "cancelled" },
          { ...normalB, status: "resolved" },
        ],
      }),
    ).toMatchObject({ id: inputNewerB.id, kind: "user_input", blocking: false });
    expect(
      derivePendingRuntimeRequestSummary({
        runtimeRequests: [
          { ...inputNewerB, status: "resolved" },
          { ...reviewingNew, status: "cancelled" },
          { ...normalB, status: "resolved" },
        ],
      }),
    ).toBeNull();
  });
});
