import { RegistryContext } from "@effect/atom-react";
import type { EnvironmentThreadState } from "@coop-code/client-runtime/state/threads";
import {
  CommandId,
  EnvironmentId,
  MessageId,
  OrchestrationV2DispatchCommandError,
  ThreadId,
} from "@coop-code/contracts";
import { serializeAssistantCitation } from "@coop-code/shared/assistantCitations";
import {
  formatComposerContextReference,
  toComposerContextId,
} from "@coop-code/shared/composerContextReferences";
import * as Cause from "effect/Cause";
import * as DateTime from "effect/DateTime";
import * as Option from "effect/Option";
import { AsyncResult, type Atom, AtomRegistry } from "effect/reactivity";
import { Profiler, useState, type ComponentProps } from "react";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

const state = vi.hoisted(() => ({
  threadState: null as unknown as Atom.Writable<AsyncResult.AsyncResult<EnvironmentThreadState>>,
  workflow: null as unknown,
  commandResult: undefined as unknown,
  onCommand: null as null | ((arg: unknown) => Promise<unknown>),
}));

vi.mock(import("@coop-code/client-runtime/state/thread-workflows"), async (importOriginal) => ({
  ...(await importOriginal()),
  deriveThreadQueueWorkflowState: (() => state.workflow) as never,
}));

vi.mock(import("../../state/entities"), async (importOriginal) => ({
  ...(await importOriginal()),
  // The linked environment is connected, but its thread is not in the loaded shell.
  useQuietThreadShell: ((target: { readonly environmentId: string } | null) =>
    target === null || target.environmentId === "environment:linked"
      ? null
      : { title: "Release lead" }) as never,
}));

vi.mock(import("../../state/environments"), async (importOriginal) => ({
  ...(await importOriginal()),
  useEnvironment: ((environmentId: string | null) =>
    environmentId === "environment:linked" ? { environmentId } : null) as never,
}));

vi.mock(import("../../state/query"), async (importOriginal) => ({
  ...(await importOriginal()),
  useEnvironmentQuery: (() => ({
    data: { tasks: [{ id: "task:webhook", title: "PR dispatcher" }] },
  })) as never,
}));

// The thread detail atoms are real, fed by one state atom the test writes.
vi.mock(import("../../state/threads"), async (importOriginal) => {
  const { createEnvironmentThreadDetailAtoms, EMPTY_ENVIRONMENT_THREAD_STATE } =
    await import("@coop-code/client-runtime/state/threads");
  const { AsyncResult, Atom } = await import("effect/reactivity");
  const Option = await import("effect/Option");
  const { makeThreadProjectionFixture } = await import("../../test-fixtures");
  state.threadState = Atom.make<AsyncResult.AsyncResult<EnvironmentThreadState>>(
    AsyncResult.success({
      ...EMPTY_ENVIRONMENT_THREAD_STATE,
      data: Option.some(makeThreadProjectionFixture()),
    }),
  ).pipe(Atom.keepAlive);
  return {
    ...(await importOriginal()),
    environmentThreadDetails: createEnvironmentThreadDetailAtoms(() => state.threadState),
  };
});

vi.mock(import("../../state/use-atom-command"), async (importOriginal) => ({
  ...(await importOriginal()),
  useAtomCommand: (() => async (arg: unknown) =>
    state.onCommand ? state.onCommand(arg) : state.commandResult) as never,
}));

vi.mock(import("../../assets/assetUrls"), async (importOriginal) => ({
  ...(await importOriginal()),
  useAssetUrls: ((_environmentId: never, resources: ReadonlyArray<{ attachmentId: string }>) =>
    resources.map((resource) => `https://assets.test/${resource.attachmentId}`)) as never,
}));

import "~/index.css";
import { EMPTY_ENVIRONMENT_THREAD_STATE } from "@coop-code/client-runtime/state/threads";

import { act, render as renderUi } from "../../../test/render";
import { makeStreamingTimelineFixture, makeThreadProjectionFixture } from "../../test-fixtures";
import { ToastProvider } from "../ui/toast";
import { QueuedRunsControl, type QueuedRunsControlHandle } from "./QueuedRunsControl";
import { ExpandedImageDialog } from "./ExpandedImageDialog";
import type { ExpandedImagePreview } from "./ExpandedImagePreview";

function queuedMessage(id: string, text: string) {
  return { id, text, role: "user", createdAt: DateTime.makeUnsafe("2026-07-01T10:00:00Z") };
}

function setup() {
  state.workflow = null;
  state.commandResult = undefined;
  state.onCommand = null;
}

const baseProps = {
  environmentId: "environment:test" as never,
  optimisticMessages: [],
  threadId: "thread:test" as never,
  editingRunId: null,
  editBlockedReason: null,
  onEditQueuedRun: () => undefined,
  onCancelEdit: () => undefined,
  timestampFormat: "locale",
  onOpenThread: () => undefined,
  onImageExpand: () => undefined,
} satisfies ComponentProps<typeof QueuedRunsControl>;

async function renderQueue(props: Partial<ComponentProps<typeof QueuedRunsControl>> = {}) {
  return renderUi(<QueuedRunsControl {...baseProps} {...props} />);
}

it("guards async answer removal and editing while keeping send and reorder available", async () => {
  setup();
  const id = "async-answer:req";
  const text = "Which color?\nBlue";
  state.workflow = {
    activeRun: { id: "active" },
    canPromoteToSteer: true,
    queuedRuns: [
      {
        run: { id: "normal", userMessageId: "ordinary" },
        message: queuedMessage("ordinary", "First"),
        text: "First",
        attachments: [],
      },
      {
        run: { id: "queued", userMessageId: id },
        message: queuedMessage(id, text),
        text,
        attachments: [
          { type: "file", id: "doc", name: "sample.txt", mimeType: "text/plain", sizeBytes: 42 },
        ],
      },
    ],
  };
  const command = vi.fn(async () => AsyncResult.success(undefined));
  state.onCommand = command;
  const ref = { current: null as QueuedRunsControlHandle | null };
  await using _screen = await renderQueue({ ref });
  await expect.element(page.getByText("Blue", { exact: true })).toBeVisible();
  await expect.element(page.getByText("sample.txt")).toBeVisible();
  await expect.element(page.getByText("Answer queued until the current turn ends")).toBeVisible();
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  expect(button("Edit queued message").elements()).toHaveLength(1);
  expect(ref.current?.editLatest(false)).toBe(false);
  await expect.element(button("Send now").last()).toBeEnabled();
  await expect.element(button("Move entry up").last()).toBeEnabled();
  await button("Show question").click();
  await expect.element(page.getByText("Which color?", { exact: true })).toBeVisible();
  await button("Hide question").click();
  await button("Remove queued message").last().click();
  await expect
    .element(page.getByText(/question card is already closed.*model will not receive/))
    .toBeVisible();
  await button("Keep answer").click();
  expect(command).not.toHaveBeenCalled();
  await button("Remove queued message").last().click();
  await button("Remove answer").click();
  expect(command).toHaveBeenCalledTimes(1);
  expect(command).toHaveBeenCalledWith({
    environmentId: baseProps.environmentId,
    input: { threadId: baseProps.threadId, runId: "queued" },
  });
});

it.each([false, true])(
  "opens queued images in the existing gallery, pending=%s",
  async (pending) => {
    setup();
    const attachments = ["first.png", "second.png"].map((name) => ({
      type: "image" as const,
      id: name,
      name,
      mimeType: "image/png",
      sizeBytes: 128,
    }));
    state.workflow = {
      activeRun: null,
      queuedRuns: pending
        ? []
        : [
            {
              run: { id: "run:queued", userMessageId: "message:queued" },
              message: queuedMessage("message:queued", "Later"),
              text: "Later",
              attachments,
            },
          ],
    };
    function QueueWithGallery() {
      const [preview, setPreview] = useState<ExpandedImagePreview | null>(null);
      return (
        <>
          <QueuedRunsControl
            {...baseProps}
            optimisticMessages={
              pending
                ? [
                    {
                      id: MessageId.make("message:pending"),
                      inputIntent: "queued_turn",
                      text: "Later",
                      attachments: attachments.map((attachment) => ({
                        ...attachment,
                        previewUrl: `https://assets.test/${attachment.id}`,
                      })),
                    },
                  ]
                : []
            }
            onImageExpand={setPreview}
          />
          {preview ? (
            <ExpandedImageDialog preview={preview} onClose={() => setPreview(null)} />
          ) : null}
        </>
      );
    }
    await using _screen = await renderUi(<QueueWithGallery />);

    await page.getByRole("button", { name: "Preview second.png", exact: true }).click();
    await expect.element(page.getByRole("dialog")).toBeVisible();
    await expect.element(page.getByText("second.png (2/2)", { exact: true })).toBeVisible();
    await page.getByRole("button", { name: "Previous media", exact: true }).click();
    await expect.element(page.getByText("first.png (1/2)", { exact: true })).toBeVisible();
    await page.getByRole("button", { name: "Back, close image preview", exact: true }).click();
    await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
    await expect.element(page.getByText("Later", { exact: true })).toBeVisible();
  },
);

it("previews assistant quotes as readable text and preserves the citation when editing", async () => {
  setup();
  const quotedText = "Cache the parsed config per worktree.";
  const quote = serializeAssistantCitation({
    version: 1,
    environmentId: EnvironmentId.make("environment:test"),
    threadId: ThreadId.make("thread:test"),
    messageId: MessageId.make("message:assistant"),
    text: quotedText,
    start: 0,
    end: quotedText.length,
    prefix: "",
    suffix: "",
  });
  const quoteAndText = `${quote}\n\nWhy per worktree?`;
  const inlineImage = formatComposerContextReference({
    kind: "image",
    contextId: toComposerContextId("header"),
    label: "header.png",
  });
  state.workflow = {
    activeRun: { id: "run:active" },
    canPromoteToSteer: true,
    queuedRuns: [
      {
        run: { id: "run:quote-only", userMessageId: "message:quote-only" },
        message: queuedMessage("message:quote-only", quote),
        text: quote,
        attachments: [],
      },
      {
        run: { id: "run:quote-and-text", userMessageId: "message:quote-and-text" },
        message: queuedMessage("message:quote-and-text", quoteAndText),
        text: quoteAndText,
        attachments: [],
      },
      {
        run: { id: "run:inline-image", userMessageId: "message:inline-image" },
        message: queuedMessage(
          "message:inline-image",
          `Make the header look like ${inlineImage} and keep the logo.`,
        ),
        text: `Make the header look like ${inlineImage} and keep the logo.`,
        attachments: [{ type: "image", id: "attachment:header", name: "header.png" }],
      },
    ],
  };
  const onEditQueuedRun = vi.fn();
  await using _screen = await renderQueue({ onEditQueuedRun });

  await expect.element(page.getByText(quotedText, { exact: true })).toBeVisible();
  await expect
    .element(page.getByText(`${quotedText} Why per worktree?`, { exact: true }))
    .toBeVisible();
  await expect
    .element(
      page.getByText("Make the header look like header.png and keep the logo.", { exact: true }),
    )
    .toBeVisible();

  await page.getByRole("button", { name: "Edit queued message", exact: true }).nth(1).click();
  expect(onEditQueuedRun).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ text: quoteAndText }),
  );
});

it("shows who sent a queued message and folds automation and agent prompts", async () => {
  setup();
  const message = (id: string, fields: Record<string, unknown>) => ({
    id,
    role: "user",
    createdAt: DateTime.makeUnsafe("2026-10-27T12:00:00.000Z"),
    ...fields,
  });
  state.workflow = {
    activeRun: { id: "run:active" },
    canPromoteToSteer: true,
    queuedRuns: [
      [
        "run:automation",
        "GitHub labeled a pull request.\nFollow the runbook.",
        {
          createdBy: "agent",
          scheduledTaskId: "task:webhook",
        },
      ],
      [
        "run:agent",
        "Review finished.",
        {
          createdBy: "agent",
          creationSource: "provider",
          senderThreadId: "thread:lead",
        },
      ],
      [
        "run:linked",
        "Linked review finished.",
        {
          createdBy: "agent",
          creationSource: "mcp",
          linkedSender: {
            environmentId: "environment:linked",
            threadId: "thread:linked-lead",
            title: "Title when sent",
          },
        },
      ],
      [
        "run:server",
        "Continue where you left off.",
        {
          createdBy: "agent",
          creationSource: "server",
        },
      ],
    ].map(([runId, text, fields]) => ({
      run: { id: runId, userMessageId: `${runId}:message` },
      text,
      attachments: [],
      message: message(`${runId}:message`, { text, ...(fields as object) }),
    })),
  };
  const onOpenThread = vi.fn();
  await using _screen = await renderQueue({ onOpenThread });
  // Four rows collapse the queue.
  await page.getByRole("button", { name: "Show all 4 queued" }).click();

  const automation = page.getByRole("button", { name: /PR dispatcher/ });
  await expect.element(automation).toHaveAttribute("aria-expanded", "false");
  await expect.element(page.getByText(/Follow the runbook/)).not.toBeInTheDocument();
  await automation.click();
  await expect.element(page.getByText(/Follow the runbook/)).toBeVisible();
  await expect.element(page.getByRole("link", { name: "Open automation" })).toBeInTheDocument();

  await expect.element(page.getByRole("button", { name: /Release lead/ })).toBeVisible();
  await page.getByRole("button", { name: "Open thread" }).nth(0).click({ force: true });
  expect(onOpenThread).toHaveBeenCalledExactlyOnceWith("thread:lead", "environment:test");
  // A sender in a connected linked environment keeps the title it sent and opens there.
  await expect.element(page.getByRole("button", { name: /Title when sent/ })).toBeVisible();
  await page.getByRole("button", { name: "Open thread" }).nth(1).click({ force: true });
  expect(onOpenThread).toHaveBeenLastCalledWith("thread:linked-lead", "environment:linked");

  await expect.element(page.getByText("Sent by Co-op Code")).toBeVisible();
  await expect.element(page.getByText("Continue where you left off.")).toBeVisible();
});

it("stays inside the timeline scroller instead of growing the chat column", async () => {
  setup();
  state.workflow = {
    activeRun: { id: "run:active" },
    canPromoteToSteer: true,
    queuedRuns: [
      {
        run: { id: "run:queued", userMessageId: "message:queued" },
        message: queuedMessage("message:queued", "Later"),
        text: "Later",
        attachments: [],
      },
    ],
  };
  // Mirrors ChatView: a scrollable column, a positioned wrapper, then a non-positioned scroller.
  await using screen = await renderUi(
    <div data-testid="column" style={{ height: 200, overflowY: "auto" }}>
      <div style={{ position: "relative", height: "100%" }}>
        <div style={{ height: "100%", overflowY: "auto" }}>
          <div style={{ height: 1000 }} />
          <QueuedRunsControl {...baseProps} />
        </div>
      </div>
    </div>,
  );
  await expect.element(page.getByText("Later", { exact: true })).toBeInTheDocument();
  const column = screen.getByTestId("column").element();
  expect(column.scrollHeight).toBe(column.clientHeight);
});

it("does not re-render while assistant text streams into the thread", async () => {
  setup();
  state.workflow = {
    activeRun: { id: "run:active" },
    canPromoteToSteer: true,
    canReorder: true,
    queuedRuns: [
      {
        run: { id: "run:queued", userMessageId: "message:queued" },
        message: queuedMessage("message:queued", "Run the tests next"),
        text: "Run the tests next",
        attachments: [],
      },
    ],
  };
  const base = makeThreadProjectionFixture();
  // Each delta replaces only the streaming reply; every other item keeps its identity.
  const timeline = makeStreamingTimelineFixture().visibleTurnItems;
  const thread = (text: string, done = false) => {
    const items = timeline.map((entry) =>
      entry.item.type === "assistant_message" && entry.item.streaming
        ? {
            ...entry,
            item: done
              ? { ...entry.item, text, streaming: false, status: "completed" as const }
              : { ...entry.item, text },
          }
        : entry,
    );
    return AsyncResult.success<EnvironmentThreadState>({
      ...EMPTY_ENVIRONMENT_THREAD_STATE,
      data: Option.some({
        ...base,
        turnItems: items.map(({ item }) => item),
        visibleTurnItems: items,
      }),
    });
  };
  const registry = AtomRegistry.make();
  await using stack = new AsyncDisposableStack();
  stack.defer(() => registry.dispose());
  registry.set(state.threadState, thread("Hel"));
  let renders = 0;
  await using _screen = await renderUi(
    <RegistryContext.Provider value={registry}>
      <Profiler id="queue" onRender={() => (renders += 1)}>
        <QueuedRunsControl {...baseProps} />
      </Profiler>
    </RegistryContext.Provider>,
  );
  await expect.element(page.getByText("Run the tests next", { exact: true })).toBeVisible();
  const settled = renders;

  await act(() => registry.set(state.threadState, thread("Hello")));
  await act(() => registry.set(state.threadState, thread("Hello there")));
  expect(renders).toBe(settled);

  await act(() => registry.set(state.threadState, thread("Hello there", true)));
  expect(renders).toBeGreaterThan(settled);
});

it("tells the user why Send now was rejected", async () => {
  setup();
  const reason = "Target run run:active is stopping and cannot be steered.";
  state.workflow = {
    activeRun: { id: "run:active" },
    canPromoteToSteer: true,
    queuedRuns: [
      {
        run: { id: "run:queued", userMessageId: "message:queued" },
        message: queuedMessage("message:queued", "Follow up"),
        text: "Follow up",
        attachments: [],
      },
    ],
  };
  state.commandResult = AsyncResult.failure(
    Cause.fail(
      new OrchestrationV2DispatchCommandError({
        commandId: CommandId.make("command:promote"),
        commandType: "queued-message.promote-to-steer",
        message: reason,
        detail: reason,
      }),
    ),
  );
  await using _screen = await renderUi(
    <ToastProvider timeout={0}>
      <QueuedRunsControl {...baseProps} />
    </ToastProvider>,
  );

  await page.getByRole("button", { name: "Send now" }).click();
  await vi.waitFor(() => expect(page.getByText(reason).element()).toBeVisible());
});

it("serializes queue commands across clicks and shortcuts and recovers if a command throws", async () => {
  setup();
  state.workflow = {
    activeRun: { id: "run:active" },
    canPromoteToSteer: true,
    queuedRuns: [
      {
        run: { id: "run:first", userMessageId: "message:first" },
        message: queuedMessage("message:first", "First queued"),
        text: "First queued",
        attachments: [],
      },
      {
        run: { id: "run:second", userMessageId: "message:second" },
        message: queuedMessage("message:second", "Second queued"),
        text: "Second queued",
        attachments: [],
      },
    ],
  };

  let resolveFirst!: (value: unknown) => void;
  let calls = 0;
  state.onCommand = () => {
    calls += 1;
    if (calls === 1) {
      return new Promise((resolve) => {
        resolveFirst = resolve;
      });
    }
    return Promise.resolve(AsyncResult.success(undefined));
  };

  const controlRef = { current: null as QueuedRunsControlHandle | null };
  const onEditQueuedRun = vi.fn();
  await using _screen = await renderQueue({ ref: controlRef, onEditQueuedRun });

  const moveDownButton = page.getByRole("button", { name: "Move entry down" }).first().element();
  const removeButton = page
    .getByRole("button", { name: "Remove queued message" })
    .first()
    .element();
  const sendNowButton = page.getByRole("button", { name: "Send now" }).first().element();

  // Fire multiple commands synchronously in the same tick before React commits disabled props.
  await act(async () => {
    (moveDownButton as HTMLButtonElement).click();
    (removeButton as HTMLButtonElement).click();
    (sendNowButton as HTMLButtonElement).click();
    controlRef.current?.steerNext(false);
    expect(controlRef.current?.editLatest(false)).toBe(false);
  });

  expect(calls).toBe(1);
  expect(onEditQueuedRun).not.toHaveBeenCalled();

  await act(async () => {
    resolveFirst(AsyncResult.success(undefined));
    await Promise.resolve();
  });

  // Next command should reject unexpectedly, and the lock must still release.
  state.onCommand = () => Promise.reject(new Error("boom"));
  await expect(
    act(async () => {
      (removeButton as HTMLButtonElement).click();
      await Promise.resolve();
    }),
  ).resolves.toBeUndefined();

  let recoveredCalls = 0;
  state.onCommand = () => {
    recoveredCalls += 1;
    return Promise.resolve(AsyncResult.success(undefined));
  };
  await page.getByRole("button", { name: "Remove queued message" }).first().click();
  expect(recoveredCalls).toBe(1);
});

it("tells the user why removing a queued message was rejected", async () => {
  setup();
  const reason = "automatic delivery cannot be changed";
  state.workflow = {
    activeRun: { id: "run:active" },
    canMutateQueue: true,
    queuedRuns: [
      {
        run: { id: "run:queued", userMessageId: "message:queued" },
        message: queuedMessage("message:queued", "Follow up"),
        text: "Follow up",
        attachments: [],
      },
    ],
  };
  state.commandResult = AsyncResult.failure(
    Cause.fail(
      new OrchestrationV2DispatchCommandError({
        commandId: CommandId.make("command:cancel"),
        commandType: "queued-run.cancel",
        message: reason,
        detail: reason,
      }),
    ),
  );
  await using _screen = await renderUi(
    <ToastProvider timeout={0}>
      <QueuedRunsControl {...baseProps} />
    </ToastProvider>,
  );

  await page.getByRole("button", { name: "Remove queued message" }).click();
  await vi.waitFor(() => expect(page.getByText(reason).element()).toBeVisible());
});

it("protects automatic deliveries, non-cancellable runs, and read-only queues from cancel, edit, and move", async () => {
  setup();
  let calls = 0;
  state.onCommand = () => {
    calls += 1;
    return Promise.resolve(AsyncResult.success(undefined));
  };
  state.workflow = {
    activeRun: { id: "run:active" },
    canMutateQueue: true,
    canPromoteToSteer: true,
    queuedRuns: [
      {
        run: { id: "run:auto", userMessageId: "message:auto" },
        text: "Delegated delivery",
        attachments: [],
        message: {
          id: "message:auto",
          text: "Delegated delivery",
          createdAt: DateTime.makeUnsafe("2026-07-01T10:00:00Z"),
          delegatedCompletion: { parentRunId: "run:parent", generation: 1, taskIds: ["task:1"] },
        },
      },
      {
        run: { id: "run:user", userMessageId: "message:user" },
        message: queuedMessage("message:user", "User queued"),
        text: "User queued",
        attachments: [],
      },
      {
        run: {
          id: "run:started",
          userMessageId: "message:started",
          activeAttemptId: "attempt:1",
        },
        message: queuedMessage("message:started", "Already starting"),
        text: "Already starting",
        attachments: [],
      },
    ],
  };

  const controlRef = { current: null as QueuedRunsControlHandle | null };
  const onEditQueuedRun = vi.fn();
  await using _screen = await renderQueue({ ref: controlRef, onEditQueuedRun });

  // Head is automatic; latest has activeAttemptId. Neither shortcut may mutate them.
  expect(controlRef.current?.steerNext(false)).toBe(true);
  expect(controlRef.current?.editLatest(false)).toBe(false);
  expect(calls).toBe(0);
  expect(onEditQueuedRun).not.toHaveBeenCalled();

  const editButtons = page.getByRole("button", { name: "Edit queued message" });
  const removeButtons = page.getByRole("button", { name: "Remove queued message" });
  const moveUpButtons = page.getByRole("button", { name: "Move entry up" });
  const moveDownButtons = page.getByRole("button", { name: "Move entry down" });

  await expect.element(editButtons.nth(0)).toBeDisabled();
  await expect.element(removeButtons.nth(0)).toBeDisabled();
  await expect.element(editButtons.nth(1)).toBeEnabled();
  await expect.element(removeButtons.nth(1)).toBeEnabled();
  // User entry is sandwiched between automatic and active-attempt entries so neither move is valid.
  await expect.element(moveUpButtons.nth(1)).toBeDisabled();
  await expect.element(moveDownButtons.nth(1)).toBeDisabled();
  await expect.element(editButtons.nth(2)).toBeDisabled();
  await expect.element(removeButtons.nth(2)).toBeDisabled();
});

it("disables all queue actions when the thread queue is not mutable", async () => {
  setup();
  let calls = 0;
  state.onCommand = () => {
    calls += 1;
    return Promise.resolve(AsyncResult.success(undefined));
  };
  state.workflow = {
    activeRun: null,
    canMutateQueue: false,
    canSendNow: true,
    queuedRuns: [
      {
        run: { id: "run:1", userMessageId: "m:1" },
        message: queuedMessage("m:1", "First"),
        text: "First",
        attachments: [],
      },
      {
        run: { id: "run:2", userMessageId: "m:2" },
        message: queuedMessage("m:2", "Second"),
        text: "Second",
        attachments: [],
      },
    ],
  };
  const controlRef = { current: null as QueuedRunsControlHandle | null };
  const onEditQueuedRun = vi.fn();
  await using _screen = await renderQueue({ ref: controlRef, onEditQueuedRun });

  expect(controlRef.current?.editLatest(false)).toBe(false);
  controlRef.current?.steerNext(false);
  expect(calls).toBe(0);
  expect(onEditQueuedRun).not.toHaveBeenCalled();
  await expect
    .element(page.getByRole("button", { name: "Edit queued message" }).first())
    .toBeDisabled();
  await expect
    .element(page.getByRole("button", { name: "Remove queued message" }).first())
    .toBeDisabled();
  await expect
    .element(page.getByRole("button", { name: "Move entry down" }).first())
    .toBeDisabled();
});

it("never edits, moves, sends, or cancels a queued placeholder before its message arrives", async () => {
  setup();
  const onEditQueuedRun = vi.fn();
  const onCommand = vi.fn(() => Promise.resolve(AsyncResult.success(undefined)));
  state.onCommand = onCommand;
  state.workflow = {
    activeRun: { id: "run:active" },
    canPromoteToSteer: true,
    canMutateQueue: true,
    queuedRuns: [
      {
        run: { id: "run:ready", userMessageId: "m:ready" },
        message: queuedMessage("m:ready", "Real message"),
        text: "Real message",
        attachments: [],
      },
      {
        run: { id: "run:gap", userMessageId: "m:gap" },
        text: "Queued message",
        attachments: [],
      },
    ],
  };
  const ref = { current: null as QueuedRunsControlHandle | null };
  await using _screen = await renderQueue({ ref, onEditQueuedRun });
  await expect.element(page.getByText("Queued message", { exact: true })).toBeVisible();
  await expect
    .element(page.getByRole("button", { name: "Edit queued message" }).first())
    .toBeEnabled();
  await expect
    .element(page.getByRole("button", { name: "Edit queued message" }).last())
    .toBeDisabled();
  await expect
    .element(page.getByRole("button", { name: "Remove queued message" }).last())
    .toBeDisabled();
  await expect.element(page.getByRole("button", { name: "Move entry up" }).last()).toBeDisabled();
  await expect
    .element(page.getByRole("button", { name: "Move entry down" }).first())
    .toBeDisabled();
  expect(page.getByRole("button", { name: "Send now" }).elements()).toHaveLength(1);
  expect(ref.current?.editLatest(false)).toBe(false);
  expect(onEditQueuedRun).not.toHaveBeenCalled();
  expect(onCommand).not.toHaveBeenCalled();
});
