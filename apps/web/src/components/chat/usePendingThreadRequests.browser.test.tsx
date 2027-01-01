import {
  AuthOrchestrationOperateScope,
  AuthOrchestrationReadScope,
  ORCHESTRATION_V2_WS_METHODS,
  OrchestrationV2DispatchCommandError,
  type OrchestrationV2Command,
  NodeId,
  ProviderSessionId,
  RuntimeRequestId,
  ThreadId,
  TurnItemId,
  type OrchestrationV2ThreadProjection,
  type OrchestrationV2UserInputQuestion,
} from "@coop-code/contracts";
import {
  makeThreadRequestsResolvedAnnouncer,
  userInputDraftKey,
} from "@coop-code/client-runtime/state/thread-requests";
import { threadContextRecord } from "@coop-code/shared/composerContextReferences";
import type * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import { useLayoutEffect, useRef } from "react";
import { expect, it, vi } from "vite-plus/test";

import {
  ENVIRONMENT_ID as envId,
  answerAssetUrls,
  answerRpc,
  hasPendingAssetUrl,
  installFakeEnvironment,
  type FakeDriver,
} from "../../../test/fakeEnvironment";
import { act, render, stubGlobal } from "../../../test/render";
import { readAttachmentUpload, useAttachmentUploadStore } from "../../lib/attachmentUploadQueue";
import { formatInlineContextReference } from "../../lib/composerContextReferences";
import { threadContextReference } from "../../lib/composerContextRecords";
import { appAtomRegistry, AppAtomRegistryProvider } from "../../rpc/atomRegistry";
import { resolveInitialServerAuthGateState } from "../../environments/primary/auth";
import { environmentSession, readEnvironmentScope } from "../../state/session";
import { useComposerDraftStore } from "../../composerDraftStore";
import {
  changeQuestionAttachmentPreparation,
  questionAttachmentDraftId,
  usePendingUserInputAnswers,
  usePendingUserInputQuestionIndex,
  useQuestionAttachmentPreparation,
} from "../../questionAttachments";
import { makeThreadProjectionFixture } from "../../test-fixtures";
import { usePendingThreadRequests, usePendingUserInputDraft } from "./usePendingThreadRequests";

// Replace only the socket driver. The real session, command scheduler and stores run in the browser.
vi.mock(
  "../../../../../packages/client-runtime/src/connection/driver.ts",
  async (importOriginal) => {
    const [actual, { fakeDriver }, Layer] = await Promise.all([
      importOriginal<{ readonly ConnectionDriver: Context.Key<unknown, FakeDriver> }>(),
      import("../../../test/fakeEnvironment"),
      import("effect/Layer"),
    ]);
    return { ...actual, layer: Layer.succeed(actual.ConnectionDriver, fakeDriver) };
  },
);

const threadId = ThreadId.make("thread-pending");

type Capability = OrchestrationV2ThreadProjection["runtimeRequests"][number]["responseCapability"];

const liveCapability: Capability = {
  type: "live",
  providerSessionId: ProviderSessionId.make("sess-1"),
};

function makeUserInputProjection(
  requests: ReadonlyArray<{
    readonly id: string;
    readonly capability?: Capability;
    readonly status?: "pending" | "resolved" | "cancelled";
    readonly questions: ReadonlyArray<OrchestrationV2UserInputQuestion>;
  }>,
): OrchestrationV2ThreadProjection {
  const base = makeThreadProjectionFixture();
  return {
    ...base,
    thread: { ...base.thread, id: threadId },
    runtimeRequests: requests.map((entry) => ({
      id: RuntimeRequestId.make(entry.id),
      nodeId: NodeId.make(entry.id),
      providerTurnId: null,
      nativeRequestRef: null,
      kind: "user_input" as const,
      status: entry.status ?? "pending",
      responseCapability: entry.capability ?? liveCapability,
      createdAt: base.updatedAt,
      resolvedAt: entry.status && entry.status !== "pending" ? base.updatedAt : null,
    })),
    turnItems: requests.map((entry, ordinal) => ({
      id: TurnItemId.make(entry.id),
      threadId,
      runId: null,
      nodeId: NodeId.make(entry.id),
      providerThreadId: null,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal,
      status: "completed" as const,
      title: null,
      startedAt: base.updatedAt,
      completedAt: base.updatedAt,
      updatedAt: base.updatedAt,
      type: "user_input_request" as const,
      requestId: RuntimeRequestId.make(entry.id),
      questions: entry.questions,
    })),
  };
}

function makeApprovalProjection(requestId: string): OrchestrationV2ThreadProjection {
  const base = makeThreadProjectionFixture();
  return {
    ...base,
    thread: { ...base.thread, id: threadId },
    runtimeRequests: [
      {
        id: RuntimeRequestId.make(requestId),
        nodeId: NodeId.make(requestId),
        providerTurnId: null,
        nativeRequestRef: null,
        kind: "command" as const,
        status: "pending" as const,
        responseCapability: liveCapability,
        createdAt: base.updatedAt,
        resolvedAt: null,
      },
    ],
    turnItems: [],
  };
}

const defaultQuestions: ReadonlyArray<OrchestrationV2UserInputQuestion> = [
  {
    id: "q1",
    header: "First",
    question: "First question",
    options: [
      { label: "Alpha", description: "First choice", value: "alpha" },
      { label: "Beta", description: "Second choice", value: "beta" },
    ],
  },
  {
    id: "q2",
    header: "Second",
    question: "Second question",
    options: [{ label: "Gamma", description: "Third choice", value: "gamma" }],
  },
];

let latest!: ReturnType<typeof useProbe>;
const setThreadError = vi.fn();

function useProbe(projection: OrchestrationV2ThreadProjection) {
  const promptRef = useRef("");
  const composerRef = useRef(null);
  const requests = usePendingThreadRequests({
    environmentId: envId,
    activeThreadId: threadId,
    serverProjection: projection,
    supportsQuestionAttachments: true,
    composerDraftTarget: { environmentId: envId, threadId },
    setComposerDraftPrompt: (target, value) =>
      useComposerDraftStore.getState().setPrompt(target, value),
    promptRef,
    composerRef,
    setThreadError,
  });
  const draft = usePendingUserInputDraft({
    environmentId: envId,
    activeThreadId: threadId,
    activePendingUserInput: requests.activePendingUserInput,
    supportsQuestionAttachments: true,
  });
  return { ...requests, ...draft, promptRef };
}

function Probe({ projection }: { projection: OrchestrationV2ThreadProjection }) {
  return (
    <AppAtomRegistryProvider>
      <RequestState projection={projection} />
    </AppAtomRegistryProvider>
  );
}

function RequestState({ projection }: { projection: OrchestrationV2ThreadProjection }) {
  const state = useProbe(projection);
  useLayoutEffect(() => {
    latest = state;
  });
  return null;
}

function readOnlySessionResponse() {
  const fetchFromEnvironment = globalThis.fetch;
  const readOnlySession: typeof fetch = async (input, init) => {
    const response = await fetchFromEnvironment(input, init);
    const url = new URL(input instanceof Request ? input.url : String(input), location.href);
    if (url.pathname !== "/api/auth/session") return response;
    return Response.json({ ...(await response.json()), scopes: [AuthOrchestrationReadScope] });
  };
  return stubGlobal("fetch", readOnlySession);
}

function clearDrafts() {
  useAttachmentUploadStore.setState({ uploadsByImageId: {} });
  setThreadError.mockReset();
  useComposerDraftStore.setState({ draftsByThreadKey: {}, draftThreadsByThreadKey: {} });
  usePendingUserInputAnswers.setState({}, true);
  usePendingUserInputQuestionIndex.setState({}, true);
  useQuestionAttachmentPreparation.setState({ counts: {} });
}

async function connect(readOnly = false) {
  using stack = new DisposableStack();
  stack.use(installFakeEnvironment([]));
  if (readOnly) stack.use(readOnlySessionResponse());
  const commands: OrchestrationV2Command[] = [];
  const replies: Array<"reject" | Promise<void>> = [];
  stack.use(
    answerRpc(ORCHESTRATION_V2_WS_METHODS.dispatchCommand, (command: OrchestrationV2Command) => {
      commands.push(command);
      const reply = replies.shift();
      if (reply === "reject") {
        return Effect.fail(
          new OrchestrationV2DispatchCommandError({
            commandId: command.commandId,
            commandType: command.type,
            message: "Temporary failure",
          }),
        );
      }
      const response = { sequence: commands.length + 1 };
      return reply
        ? Effect.promise(() => reply).pipe(Effect.as(response))
        : Effect.succeed(response);
    }),
  );
  appAtomRegistry.reset();
  stack.defer(() => appAtomRegistry.reset());
  clearDrafts();
  stack.defer(clearDrafts);
  expect(await resolveInitialServerAuthGateState()).toMatchObject({ status: "authenticated" });
  stack.defer(appAtomRegistry.mount(environmentSession.sessionStateAtom(envId)));
  await vi.waitFor(() => {
    expect(readEnvironmentScope(envId, AuthOrchestrationReadScope)).toBe(true);
    expect(readEnvironmentScope(envId, AuthOrchestrationOperateScope)).toBe(!readOnly);
  });
  const resources = stack.move();
  return {
    commands,
    rejectNextCommand() {
      replies.push("reject");
    },
    holdNextCommand() {
      const { promise, resolve } = Promise.withResolvers<void>();
      replies.push(promise);
      return resolve;
    },
    [Symbol.dispose]: () => resources.dispose(),
  };
}

it("dismisses a live user input idempotently and blocks duplicates until projection removes it", async () => {
  using session = await connect();
  const release = session.holdNextCommand();
  const reqId = RuntimeRequestId.make("live-req-1");
  const projection = makeUserInputProjection([{ id: reqId, questions: defaultQuestions }]);
  await using screen = await render(<Probe projection={projection} />);

  let firstCall!: Promise<unknown>;
  await act(async () => {
    firstCall = latest.onDismissUserInput(reqId);
    // Synchronous duplicate dismiss & conflicting edit/advance must be ignored while in-flight.
    void latest.onDismissUserInput(reqId);
    latest.onSelectActivePendingUserInputOption("q1", "alpha");
    latest.onChangeActivePendingUserInputCustomAnswer("q1", "blocked");
    latest.onAdvanceActivePendingUserInput();
  });

  await vi.waitFor(() => expect(session.commands).toHaveLength(1));
  expect(session.commands[0]).toMatchObject({
    type: "thread.user-input.dismiss",
    threadId,
    requestId: reqId,
  });
  expect(latest.activePendingIsResponding).toBe(true);
  expect(latest.activePendingDraftAnswers["q1"]?.customAnswer).toBeUndefined();

  await act(async () => {
    release();
    await firstCall;
  });

  // Still locked after Success while projection has not yet dropped the request.
  expect(latest.activePendingIsResponding).toBe(true);
  await act(async () => {
    await latest.onDismissUserInput(reqId);
    latest.onAdvanceActivePendingUserInput();
  });
  expect(session.commands).toHaveLength(1);

  await screen.rerender(
    <Probe
      projection={makeUserInputProjection([
        { id: reqId, status: "cancelled", questions: defaultQuestions },
      ])}
    />,
  );
  expect(latest.activePendingUserInput).toBeNull();
});

it("blocks dismissal when the authenticated session only grants read access", async () => {
  using session = await connect(true);
  const id = RuntimeRequestId.make("read-only");
  await using _screen = await render(
    <Probe projection={makeUserInputProjection([{ id, questions: defaultQuestions }])} />,
  );
  await act(() => latest.onDismissUserInput(id));
  expect(session.commands).toHaveLength(0);
  expect(latest.activePendingIsResponding).toBe(false);
  expect(setThreadError).not.toHaveBeenCalled();
});

it("blocks stale or unknown requests and allows retry on failure", async () => {
  using session = await connect();
  const notResumableId = RuntimeRequestId.make("stale-req");
  const liveId = RuntimeRequestId.make("live-retry");
  await using screen = await render(
    <Probe
      projection={makeUserInputProjection([
        {
          id: notResumableId,
          capability: { type: "not_resumable", reason: "Session ended" },
          questions: defaultQuestions,
        },
      ])}
    />,
  );
  await act(async () => {
    await latest.onDismissUserInput(notResumableId);
    await latest.onDismissUserInput(RuntimeRequestId.make("missing-req"));
  });
  expect(session.commands).toHaveLength(0);

  await screen.rerender(
    <Probe projection={makeUserInputProjection([{ id: liveId, questions: defaultQuestions }])} />,
  );
  await act(() => latest.onChangeActivePendingUserInputCustomAnswer("q1", "keep on error"));
  session.rejectNextCommand();
  await act(async () => {
    await latest.onDismissUserInput(liveId);
  });
  expect(setThreadError).toHaveBeenCalledTimes(1);
  expect(latest.activePendingIsResponding).toBe(false);
  expect(latest.activePendingDraftAnswers["q1"]?.customAnswer).toBe("keep on error");

  // Retry succeeds after failure.
  await act(async () => {
    await latest.onDismissUserInput(liveId);
  });
  expect(session.commands).toHaveLength(2);
  expect(latest.activePendingIsResponding).toBe(true);
});

it("cleans up question drafts, index, and attachments on dismiss without leaking into thread draft or sibling requests", async () => {
  using session = await connect();
  using revoke = vi.spyOn(URL, "revokeObjectURL");
  const req1 = RuntimeRequestId.make("req-cleanup-1");
  const req2 = RuntimeRequestId.make("req-cleanup-2");
  const store = useComposerDraftStore.getState();
  store.setPrompt({ environmentId: envId, threadId }, "Main thread draft");

  const q1Draft = questionAttachmentDraftId(envId, threadId, req1, "q1");
  const q2Draft = questionAttachmentDraftId(envId, threadId, req1, "q2");
  const siblingDraft = questionAttachmentDraftId(envId, threadId, req2, "q1");
  const imageFile = new File(["shot"], "shot.png", { type: "image/png" });
  const previewUrl = URL.createObjectURL(imageFile);
  using _preview = { [Symbol.dispose]: () => URL.revokeObjectURL(previewUrl) };
  const image = {
    type: "image" as const,
    id: "img-q1",
    name: "shot.png",
    mimeType: "image/png",
    sizeBytes: imageFile.size,
    previewUrl,
    file: imageFile,
  };
  const file = {
    type: "file" as const,
    id: "file-q2",
    name: "log.txt",
    mimeType: "text/plain",
    sizeBytes: 8,
    file: new File(["log"], "log.txt", { type: "text/plain" }),
  };
  store.setPrompt(siblingDraft, "Keep sibling");

  await using _screen = await render(
    <Probe
      projection={makeUserInputProjection([
        { id: req1, questions: defaultQuestions },
        { id: req2, questions: defaultQuestions },
      ])}
    />,
  );

  await act(() => latest.onChangeActivePendingUserInputCustomAnswer("q1", "discard me"));
  await act(() => latest.onAdvanceActivePendingUserInput());
  expect(latest.activePendingQuestionIndex).toBe(1);

  await act(() => {
    store.addImages(q1Draft, [image]);
    store.addFiles(q2Draft, [file]);
    changeQuestionAttachmentPreparation(q1Draft, 1);
    useAttachmentUploadStore.setState({
      uploadsByImageId: {
        [image.id]: { status: "uploading", environmentId: envId, progress: 0.5 },
        [file.id]: { status: "failed", environmentId: envId, reason: "Interrupted" },
      },
    });
  });

  await act(async () => {
    await latest.onDismissUserInput(req1);
  });

  expect(session.commands).toMatchObject([
    { type: "thread.user-input.dismiss", threadId, requestId: req1 },
  ]);
  const req1Key = userInputDraftKey(envId, threadId, req1);
  expect(usePendingUserInputAnswers.getState()[req1Key]).toBeUndefined();
  expect(usePendingUserInputQuestionIndex.getState()[req1Key]).toBeUndefined();
  expect(store.getComposerDraft(q1Draft)).toBeNull();
  expect(store.getComposerDraft(q2Draft)).toBeNull();
  expect(useQuestionAttachmentPreparation.getState().counts[q1Draft]).toBeUndefined();
  expect(readAttachmentUpload(image.id)).toBeUndefined();
  expect(readAttachmentUpload(file.id)).toBeUndefined();
  expect(revoke).toHaveBeenCalledWith(previewUrl);

  // Sibling request & main thread draft remain intact, even after projection announces cancellation.
  makeThreadRequestsResolvedAnnouncer(
    envId,
    threadId,
  )([
    { id: req1, status: "cancelled" },
    { id: req2, status: "pending" },
  ]);
  expect(store.getComposerDraft(siblingDraft)?.prompt).toBe("Keep sibling");
  expect(store.getComposerDraft({ environmentId: envId, threadId })?.prompt).toBe(
    "Main thread draft",
  );
  expect(store.getComposerDraft({ environmentId: envId, threadId })?.images).toEqual([]);
  expect(store.getComposerDraft({ environmentId: envId, threadId })?.files).toEqual([]);
});

it("enforces required, optional, multi-select option.value, allowCustomAnswer, and submit/dismiss idempotency", async () => {
  const reqId = RuntimeRequestId.make("req-boundaries");
  const boundaryQuestions: ReadonlyArray<OrchestrationV2UserInputQuestion> = [
    {
      id: "optional-notes",
      header: "Notes",
      question: "Optional notes",
      options: [],
      required: false,
    },
    {
      id: "required-name",
      header: "Name",
      question: "Required name",
      options: [],
      required: true,
    },
    {
      id: "multi-values",
      header: "Targets",
      question: "Choose targets",
      multiSelect: true,
      allowCustomAnswer: false,
      options: [
        { label: "Same", description: "First", value: " first\t" },
        { label: "Same", description: "Second", value: "second" },
      ],
    },
  ];
  using session = await connect();
  const release = session.holdNextCommand();

  await using _screen = await render(
    <Probe projection={makeUserInputProjection([{ id: reqId, questions: boundaryQuestions }])} />,
  );

  // Q0 is optional with no options -> advances with blank answer.
  await act(() => latest.onAdvanceActivePendingUserInput());
  expect(latest.activePendingQuestionIndex).toBe(1);

  // Q1 is required -> blank stays on Q1.
  await act(() => latest.onAdvanceActivePendingUserInput());
  expect(latest.activePendingQuestionIndex).toBe(1);

  await act(() => latest.onChangeActivePendingUserInputCustomAnswer("required-name", "Alice"));
  await act(() => latest.onAdvanceActivePendingUserInput());
  expect(latest.activePendingQuestionIndex).toBe(2);

  // Q2 disallows custom answers and requires at least one selected option.
  await act(() => latest.onChangeActivePendingUserInputCustomAnswer("multi-values", "Custom"));
  expect(latest.activePendingDraftAnswers["multi-values"]?.customAnswer).toBeUndefined();
  await act(() => latest.onAdvanceActivePendingUserInput());
  expect(session.commands).toHaveLength(0);

  // Select then deselect -> still blocked.
  await act(() => latest.onSelectActivePendingUserInputOption("multi-values", " first\t"));
  await act(() => latest.onSelectActivePendingUserInputOption("multi-values", " first\t"));
  await act(() => latest.onAdvanceActivePendingUserInput());
  expect(session.commands).toHaveLength(0);

  // Select both distinct values -> submits exact array and blocks racing dismiss / double submit.
  await act(() => latest.onSelectActivePendingUserInputOption("multi-values", " first\t"));
  await act(() => latest.onSelectActivePendingUserInputOption("multi-values", "second"));
  await act(async () => {
    latest.onAdvanceActivePendingUserInput();
    latest.onAdvanceActivePendingUserInput();
    await latest.onDismissUserInput(reqId);
  });

  await vi.waitFor(() => expect(session.commands).toHaveLength(1));
  expect(session.commands[0]).toMatchObject({
    type: "runtime-request.respond",
    threadId,
    requestId: reqId,
    answers: {
      "optional-notes": [],
      "required-name": "Alice",
      "multi-values": [" first\t", "second"],
    },
  });
  await act(async () => {
    release();
    await vi.waitFor(() => {
      expect(
        usePendingUserInputAnswers.getState()[userInputDraftKey(envId, threadId, reqId)],
      ).toBeUndefined();
    });
  });
  expect(session.commands).toHaveLength(1);
});

it("combines options with custom context across navigation, failed submission and retry", async () => {
  using session = await connect();
  const requestId = RuntimeRequestId.make("multi-context");
  const first = defaultQuestions[0]!;
  const questions = [
    { ...first, multiSelect: true, minSelections: 2, maxSelections: 3 },
    { id: "done", header: "Notes", question: "Final notes", options: [] },
  ];
  const store = useComposerDraftStore.getState();
  const target = { environmentId: envId, threadId };
  const questionTarget = questionAttachmentDraftId(envId, threadId, requestId, first.id);
  const context = threadContextRecord(
    { environmentId: envId, threadId: ThreadId.make("source") },
    "Source thread",
  );
  store.setPrompt(target, "Keep this draft");
  store.addThreadContexts(questionTarget, [context], { appendReference: false });
  const custom = `Check ${formatInlineContextReference(threadContextReference(context))}`;
  await using _screen = await render(
    <Probe projection={makeUserInputProjection([{ id: requestId, questions }])} />,
  );
  await act(() => {
    latest.onChangeActivePendingUserInputCustomAnswer(first.id, custom);
    latest.onAdvanceActivePendingUserInput();
  });
  expect(latest.activePendingQuestionIndex).toBe(0);
  expect(latest.activePendingProgress?.canAdvance).toBe(false);
  await act(() => {
    latest.onSelectActivePendingUserInputOption(first.id, "alpha");
    latest.onSelectActivePendingUserInputOption(first.id, "beta");
    latest.onSelectActivePendingUserInputOption(first.id, "not-offered");
  });
  expect(latest.promptRef.current).toBe(custom);
  expect(latest.activePendingProgress?.resolvedAnswer).toEqual(["alpha", "beta", custom]);
  expect(store.getComposerDraft(target)?.prompt).toBe("Keep this draft");
  expect(store.getComposerDraft(target)?.threadContexts).toEqual([]);
  await act(() => latest.onAdvanceActivePendingUserInput());
  expect(latest.activePendingQuestionIndex).toBe(1);
  await act(() => latest.onPreviousActivePendingUserInputQuestion());
  expect(latest.activePendingProgress?.resolvedAnswer).toEqual(["alpha", "beta", custom]);
  session.rejectNextCommand();
  await act(() => {
    latest.onAdvanceActivePendingUserInput();
    latest.onChangeActivePendingUserInputCustomAnswer("done", "Notes");
    latest.onAdvanceActivePendingUserInput();
  });
  await vi.waitFor(() => expect(setThreadError).toHaveBeenCalledTimes(1));
  expect(latest.activePendingResolvedAnswers?.[first.id]).toEqual(["alpha", "beta", custom]);
  await act(() => latest.onAdvanceActivePendingUserInput());
  await vi.waitFor(() => expect(session.commands).toHaveLength(2));
  for (const command of session.commands) {
    expect(command).toMatchObject({
      type: "runtime-request.respond",
      requestId,
      answers: {
        q1: ["alpha", "beta", `Check [Source thread](coop-thread://v2/${envId}/source)`],
        done: "Notes",
      },
    });
  }
  expect(store.getComposerDraft(target)?.prompt).toBe("Keep this draft");
});

it("preserves provider ids that shadow prototype properties through draft and dispatch", async () => {
  using session = await connect();
  const requestId = RuntimeRequestId.make("special-ids");
  const questions = [
    { ...defaultQuestions[0]!, id: "__proto__", multiSelect: true },
    { id: "constructor", header: "Name", question: "Name?", options: [] },
    { id: "toString", header: "Format", question: "Format?", options: [], initialAnswer: "plain" },
  ];
  await using _screen = await render(
    <Probe projection={makeUserInputProjection([{ id: requestId, questions }])} />,
  );
  expect(latest.activePendingProgress?.canAdvance).toBe(false);
  await act(() => {
    latest.onSelectActivePendingUserInputOption("__proto__", "beta");
    latest.onChangeActivePendingUserInputCustomAnswer("__proto__", "custom");
    latest.onAdvanceActivePendingUserInput();
  });
  expect(latest.activePendingQuestionIndex).toBe(1);
  expect(latest.activePendingProgress?.canAdvance).toBe(false);
  await act(() => {
    latest.onChangeActivePendingUserInputCustomAnswer("constructor", "Alice");
    latest.onAdvanceActivePendingUserInput();
  });
  expect(latest.activePendingProgress?.customAnswer).toBe("plain");
  await act(() => latest.onAdvanceActivePendingUserInput());
  await vi.waitFor(() => expect(session.commands).toHaveLength(1));
  const command = session.commands[0];
  if (command?.type !== "runtime-request.respond" || !command.answers) {
    throw new Error("Expected a question response");
  }
  expect(Object.entries(command.answers)).toEqual([
    ["__proto__", ["beta", "custom"]],
    ["constructor", "Alice"],
    ["toString", "plain"],
  ]);
});

it("revalidates an attachment-only answer and sends its upload exactly once", async () => {
  using session = await connect();
  const requestId = RuntimeRequestId.make("attachment-only");
  const questions = [{ id: "file", header: "File", question: "Attach a file", options: [] }];
  const target = questionAttachmentDraftId(envId, threadId, requestId, "file");
  const attachment = {
    type: "file" as const,
    id: "question-file",
    name: "notes.txt",
    mimeType: "text/plain",
    sizeBytes: 5,
    file: new File(["notes"], "notes.txt", { type: "text/plain" }),
  };
  useComposerDraftStore.getState().addFiles(target, [attachment]);
  await using _screen = await render(
    <Probe projection={makeUserInputProjection([{ id: requestId, questions }])} />,
  );
  expect(latest.activePendingProgress?.canAdvance).toBe(false);
  await act(() => {
    useAttachmentUploadStore.setState({
      uploadsByImageId: {
        [attachment.id]: { status: "ready", environmentId: envId, attachmentId: "uploaded" },
      },
    });
  });
  expect(latest.activePendingProgress?.canAdvance).toBe(true);
  await act(() => latest.onAdvanceActivePendingUserInput());
  await vi.waitFor(() => expect(hasPendingAssetUrl()).toBe(true));
  await act(() => latest.onAdvanceActivePendingUserInput());
  expect(session.commands).toHaveLength(0);
  await act(() => answerAssetUrls());
  await vi.waitFor(() => expect(session.commands).toHaveLength(1));
  expect(session.commands[0]).toMatchObject({
    type: "runtime-request.respond",
    requestId,
    answers: { file: [] },
    attachmentsByQuestionId: { file: [{ type: "file", id: "uploaded", name: "notes.txt" }] },
  });
});

it("deduplicates concurrent and post-success approval responses while allowing retry on failure", async () => {
  const approvalId = RuntimeRequestId.make("approval-1");
  using session = await connect();
  session.rejectNextCommand();
  const release = session.holdNextCommand();

  await using _screen = await render(<Probe projection={makeApprovalProjection(approvalId)} />);

  await act(async () => {
    await latest.onRespondToApproval(approvalId, "accept");
  });
  expect(setThreadError).toHaveBeenCalledTimes(1);
  expect(latest.respondingRequestIds).toEqual([]);

  let secondCall!: Promise<unknown>;
  await act(async () => {
    secondCall = latest.onRespondToApproval(approvalId, "accept");
    void latest.onRespondToApproval(approvalId, "accept");
  });
  await vi.waitFor(() => expect(session.commands).toHaveLength(2));
  expect(session.commands[1]).toMatchObject({
    type: "runtime-request.respond",
    threadId,
    requestId: approvalId,
    decision: "accept",
  });
  expect(latest.respondingRequestIds).toEqual([approvalId]);

  await act(async () => {
    release();
    await secondCall;
  });
  expect(latest.respondingRequestIds).toEqual([approvalId]);
  await act(async () => {
    await latest.onRespondToApproval(approvalId, "accept");
  });
  expect(session.commands).toHaveLength(2);
});
