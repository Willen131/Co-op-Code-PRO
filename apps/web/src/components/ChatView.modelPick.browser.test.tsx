import { createMemoryHistory } from "@tanstack/react-router";
import { ProviderInstanceId } from "@coop-code/contracts";
import { DEFAULT_CLIENT_SETTINGS } from "@coop-code/contracts/settings";
import type * as Context from "effect/Context";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { AppRoot } from "~/AppRoot";
// The route loads ChatView lazily, and its first transform (React Compiler over ~4k lines)
// takes 6-11s; importing it here keeps that out of the test's timeout.
import "~/components/ChatView";
import { __setClientSettingsForTests } from "~/hooks/useSettings";
import { getRouter } from "~/router";
import {
  CLAUDE_PROVIDER,
  CODEX_PROVIDER,
  ENVIRONMENT_ID,
  dispatchedCommands,
  installFakeEnvironment,
  threadWithHistory,
  type FakeDriver,
  type FakeThread,
} from "../../test/fakeEnvironment";
import { render } from "../../test/render";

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

// Its own file: the app's shell subscription outlives a test, and it must list this thread.
it("a model picked for an existing thread reaches the server before any message is sent", async () => {
  const stored = {
    instanceId: ProviderInstanceId.make("codex"),
    model: "gpt-5.4",
    options: [{ id: "reasoningEffort", value: "high" }],
  };
  const thread = { ...threadWithHistory("thread-model-pick", 1), modelSelection: stored };
  const aliasThread = {
    ...threadWithHistory("thread-model-alias", 1),
    modelSelection: { ...stored, model: "gpt-5-codex" },
  };
  const bodyThread = threadWithHistory("thread-model-reference", 1, stored);
  const history = threadWithHistory("thread-model-queue", 2, stored);
  const queued = history.runs[1]!;
  const queuedThread: FakeThread = {
    ...history,
    runs: [
      history.runs[0]!,
      { ...queued, status: "queued", queueHeld: true, startedAt: null, completedAt: null },
    ],
    items: history.items.slice(0, 2),
    messages: [
      {
        id: queued.userMessageId,
        threadId: history.id,
        runId: queued.id,
        nodeId: null,
        role: "user",
        createdBy: "user",
        creationSource: "web",
        text: "Ask model:claudeAgent/claude-opus-4-6 to review.",
        attachments: [],
        streaming: false,
        createdAt: queued.requestedAt,
        updatedAt: queued.requestedAt,
        context: {
          version: 1,
          records: [],
          oneOffModelSelection: {
            instanceId: ProviderInstanceId.make("claudeAgent"),
            model: "removed-model",
          },
        },
      },
    ],
  };
  using _environment = installFakeEnvironment([thread, aliasThread, bodyThread, queuedThread], {
    acceptCommands: true,
    providers: [CODEX_PROVIDER, CLAUDE_PROVIDER],
  });
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
  });
  const router = getRouter(
    createMemoryHistory({ initialEntries: [`/${ENVIRONMENT_ID}/${thread.id}`] }),
  );
  await router.load();
  await using _app = await render(<AppRoot router={router} />, {
    // AppRoot brings its own router.
    router: false,
  });
  await expect.element(page.getByText("Answer 0 for thread-model-pick.")).toBeVisible();

  const modelSets = () =>
    dispatchedCommands().filter((command) => command.type === "thread.model-selection.set");

  await page.getByRole("button", { name: "GPT-5.4", exact: true }).click();
  await page.getByRole("option", { name: /GPT-5\.5/ }).click();
  await vi.waitFor(() =>
    expect(modelSets()).toEqual([
      expect.objectContaining({
        threadId: thread.id,
        modelSelection: { instanceId: "codex", model: "gpt-5.5" },
      }),
    ]),
  );

  // A thread stored under an alias keeps its options when its canonical model is picked.
  await userEvent.keyboard("{Escape}");
  await router.navigate({ href: `/${ENVIRONMENT_ID}/${aliasThread.id}` });
  await expect.element(page.getByText("Answer 0 for thread-model-alias.")).toBeVisible();
  await page.getByRole("button", { name: "GPT-5.4", exact: true }).click();
  await page.getByRole("option", { name: /GPT-5\.4/ }).click();
  await vi.waitFor(() =>
    expect(modelSets().at(-1)).toEqual(
      expect.objectContaining({ threadId: aliasThread.id, modelSelection: stored }),
    ),
  );

  await userEvent.keyboard("{Escape}");
  const editor = page.getByTestId("composer-editor");
  await userEvent.click(editor);
  await userEvent.type(editor, "&");
  const models = page.getByRole("listbox", { name: "Delegation models" });
  await expect.element(models.getByRole("option", { name: /Claude Opus 4\.6/ })).toBeVisible();
  await userEvent.type(editor, "claude");
  await expect.element(models.getByRole("option", { name: /GPT-5\.5/ })).not.toBeInTheDocument();
  await userEvent.keyboard("{Enter}");
  const modelChip = editor.getByRole("button", { name: /Model Claude Opus 4\.6/ });
  await expect.element(modelChip).toBeVisible();
  await userEvent.type(editor, "Review the plan.");
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() =>
    expect(dispatchedCommands()).toContainEqual(
      expect.objectContaining({
        type: "message.dispatch",
        text: "Delegate the following task to model:claudeAgent/claude-opus-4-6 in a child session. Review the plan.",
        modelSelection: expect.objectContaining({
          instanceId: stored.instanceId,
          model: stored.model,
        }),
      }),
    ),
  );
  const sent = () => dispatchedCommands().filter((command) => command.type === "message.dispatch");
  expect(sent()[0]).not.toHaveProperty("context.oneOffModelSelection");

  await router.navigate({ href: `/${ENVIRONMENT_ID}/${bodyThread.id}` });
  await expect.element(page.getByText("Answer 0 for thread-model-reference.")).toBeVisible();
  const reference = "Compare model:claudeAgent/claude-opus-4-6 with this answer.";
  await userEvent.click(editor);
  const clipboardData = new DataTransfer();
  clipboardData.setData("text/plain", reference);
  editor
    .element()
    .dispatchEvent(new ClipboardEvent("paste", { clipboardData, bubbles: true, cancelable: true }));
  await expect.element(modelChip).toBeVisible();
  await userEvent.keyboard("{Enter}");
  await vi.waitFor(() =>
    expect(sent().at(-1)).toMatchObject({
      threadId: bodyThread.id,
      text: reference,
      modelSelection: { instanceId: stored.instanceId, model: stored.model },
    }),
  );
  expect(sent().at(-1)).not.toHaveProperty("context.oneOffModelSelection");

  await router.navigate({ href: `/${ENVIRONMENT_ID}/${queuedThread.id}` });
  await page.getByRole("button", { name: "Edit queued message" }).click();
  await expect.element(modelChip).toBeVisible();
  await userEvent.keyboard("{End}");
  await userEvent.type(editor, " Check tests.");
  await page.getByRole("button", { name: "Update queued message" }).click();
  await vi.waitFor(() =>
    expect(
      dispatchedCommands().find((command) => command.type === "queued-run.edit"),
    ).toMatchObject({
      runId: queued.id,
      text: "Ask model:claudeAgent/claude-opus-4-6 to review. Check tests.",
      context: { version: 1, records: [] },
    }),
  );
  const edit = dispatchedCommands().find((command) => command.type === "queued-run.edit");
  expect(edit).not.toHaveProperty("context.oneOffModelSelection");
  expect(modelSets()).toHaveLength(2);
});
