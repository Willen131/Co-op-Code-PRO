import { createMemoryHistory } from "@tanstack/react-router";
import { scopedThreadKey, scopeThreadRef } from "@coop-code/client-runtime/environment";
import {
  ContextHandoffId,
  MessageId,
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderThreadId,
  RunId,
  TurnItemId,
  type ThreadId,
  type OrchestrationV2ProviderThread,
  type OrchestrationV2Run,
  type OrchestrationV2TurnItem,
} from "@coop-code/contracts";
import { DEFAULT_CLIENT_SETTINGS } from "@coop-code/contracts/settings";
import type * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent, type Locator } from "vite-plus/test/browser";

import { AppRoot } from "~/AppRoot";
// The route loads ChatView lazily, and its first transform (React Compiler over ~4k lines)
// takes 6-11s; importing it here keeps that out of the test's timeout.
import "~/components/ChatView";
import { draftFanoutSelectionsAtom } from "~/components/chat/chatViewSend";
import { __setClientSettingsForTests } from "~/hooks/useSettings";
import stylesheet from "~/index.css?inline";
import { getRouter } from "~/router";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import {
  CLAUDE_PROVIDER,
  CODEX_PROVIDER,
  ENVIRONMENT_ID,
  dispatchedCommands,
  installFakeEnvironment,
  threadWithHistory,
  type FakeDriver,
} from "../../test/fakeEnvironment";
import { act, render } from "../../test/render";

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

const CLAUDE = ProviderInstanceId.make("claudeAgent");
const CLAUDE_DRIVER = ProviderDriverKind.make("claudeAgent");
const CODEX = ProviderInstanceId.make("codex");
const claudeWithTwoModels = {
  ...CLAUDE_PROVIDER,
  models: [
    ...CLAUDE_PROVIDER.models,
    { slug: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", isCustom: false, capabilities: null },
  ],
};

async function checkFanoutPreview(threadId: ThreadId, banner: Locator) {
  const selections = draftFanoutSelectionsAtom(
    scopedThreadKey(scopeThreadRef(ENVIRONMENT_ID, threadId)),
  );
  const previous = appAtomRegistry.get(selections);
  await expect.element(banner).toBeVisible();
  try {
    await act(() =>
      appAtomRegistry.set(selections, [
        { instanceId: CLAUDE, model: "claude-opus-4-6" },
        { instanceId: CODEX, model: "gpt-5.4" },
      ]),
    );
    await expect.element(banner).not.toBeInTheDocument();
  } finally {
    await act(() => appAtomRegistry.set(selections, previous));
  }
  await expect.element(banner).toBeVisible();
}

/** A Claude thread whose 250k-token context went cold long ago, with its native thread kept for handoff. */
function coldClaudeThread(threadId = "thread-claude", turns = 3) {
  const thread = threadWithHistory(threadId, turns, {
    instanceId: CLAUDE,
    model: "claude-opus-4-6",
  });
  const at = DateTime.makeUnsafe("2026-03-17T19:12:28.000Z");
  const providerThread: OrchestrationV2ProviderThread = {
    id: ProviderThreadId.make("provider-thread-claude"),
    driver: CLAUDE_DRIVER,
    providerInstanceId: CLAUDE,
    providerSessionId: null,
    appThreadId: thread.id,
    ownerNodeId: null,
    nativeThreadRef: { driver: CLAUDE_DRIVER, nativeId: "native-claude", strength: "strong" },
    nativeConversationHeadRef: null,
    status: "idle",
    firstRunOrdinal: 1,
    lastRunOrdinal: turns,
    handoffIds: [],
    forkedFrom: null,
    pendingBackgroundTasks: [],
    contextUsage: { usedTokens: 250_000, maxTokens: 1_000_000 },
    nativeMetadata: null,
    goal: null,
    createdAt: at,
    updatedAt: at,
  };
  return { ...thread, providerThreads: [providerThread] };
}

it("sends a Codex follow-up on a cold Claude thread without compacting first", async () => {
  const thread = coldClaudeThread();
  using _environment = installFakeEnvironment([thread], {
    acceptCommands: true,
    providers: [claudeWithTwoModels, CODEX_PROVIDER],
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
  await expect.element(page.getByText(`Answer 2 for ${thread.id}.`)).toBeVisible();
  const compactAndSend = page.getByRole("button", { name: "Compact and send" });
  await expect.element(compactAndSend).toBeVisible();

  await page.getByRole("button", { name: "Claude Opus 4.6", exact: true }).click();
  // The picker lists only the active provider's models until you search.
  await userEvent.type(page.getByPlaceholder("Search models..."), "GPT-5.4");
  await page.getByRole("option", { name: "GPT-5.4", exact: false }).click();
  await expect.element(page.getByRole("button", { name: "GPT-5.4", exact: true })).toBeVisible();
  await expect.element(compactAndSend).not.toBeInTheDocument();
  // Picking a model leaves the composer's settings menu open.
  await userEvent.keyboard("{Escape}");

  const editor = page.getByTestId("composer-editor");
  await userEvent.click(editor);
  await userEvent.type(editor, "keep going");
  await userEvent.keyboard("{Enter}");

  const messages = () =>
    dispatchedCommands().flatMap((command) =>
      command.type === "message.dispatch"
        ? [{ text: command.text, instanceId: command.modelSelection?.instanceId }]
        : [],
    );
  const sent = { text: "keep going", instanceId: CODEX_PROVIDER.instanceId };
  await vi.waitFor(() => expect(messages()).toContainEqual(sent));
  expect(messages()).toEqual([sent]);
});

it("drops the compact offer on a cold Claude thread while /clear is armed", async () => {
  // At phone width, dismissing the fresh-session notice collapses the composer and hides the chip.
  const viewport = { width: window.innerWidth, height: window.innerHeight };
  await page.viewport(1280, 800);
  await using _viewport = {
    [Symbol.asyncDispose]: () => page.viewport(viewport.width, viewport.height),
  };
  // The first test's model pick stays on thread-claude's draft, so this one uses its own thread.
  const thread = coldClaudeThread("thread-claude-cleared");
  using _environment = installFakeEnvironment([thread], { providers: [claudeWithTwoModels] });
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
  await expect.element(page.getByText(`Answer 2 for ${thread.id}.`)).toBeVisible();
  const chip = page.getByRole("button", { name: "Compact 250k tokens of history before sending" });
  const compactAndSend = page.getByRole("button", { name: "Compact and send" });
  await expect.element(chip).toBeVisible();
  await expect.element(compactAndSend).toBeVisible();

  const editor = page.getByTestId("composer-editor");
  await userEvent.click(editor);
  await userEvent.type(editor, "/clear");
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByText("Your next message starts a fresh session")).toBeVisible();
  await expect.element(chip).not.toBeInTheDocument();
  await expect.element(compactAndSend).not.toBeInTheDocument();
  await expect.element(page.getByRole("button", { name: "Submit message" })).toBeVisible();

  await page.getByRole("button", { name: "Keep the current session" }).click();
  await expect.element(chip).toBeVisible();
  await expect.element(compactAndSend).toBeVisible();
});

it("shows pre-send handoff once in composerBannerItems when scrolled up and preserves historical handoff cards", async () => {
  const viewport = { width: window.innerWidth, height: window.innerHeight };
  await page.viewport(1280, 800);
  await using _viewport = {
    [Symbol.asyncDispose]: () => page.viewport(viewport.width, viewport.height),
  };
  const style = document.createElement("style");
  style.textContent = stylesheet;
  document.head.append(style);
  using _style = { [Symbol.dispose]: () => style.remove() };
  const baseThread = coldClaudeThread("thread-claude-banner", 20);
  const at = DateTime.makeUnsafe("2026-03-17T19:12:28.000Z");
  const historicalHandoffItem: OrchestrationV2TurnItem = {
    id: TurnItemId.make("item-historical-handoff"),
    threadId: baseThread.id,
    runId: baseThread.runs[0]!.id,
    nodeId: null,
    providerThreadId: ProviderThreadId.make("provider-thread-claude"),
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: 0,
    status: "completed",
    title: "Provider handoff",
    startedAt: at,
    completedAt: at,
    updatedAt: at,
    type: "handoff",
    contextHandoffId: ContextHandoffId.make("handoff:historical"),
    fromProviderThreadIds: [],
    toProviderThreadId: ProviderThreadId.make("provider-thread-claude"),
    fromProviderInstanceIds: [CODEX],
    toProviderInstanceId: CLAUDE,
    fromModelSelections: [{ instanceId: CODEX, model: "gpt-5.4" }],
    toModel: "claude-opus-4-6",
    strategy: "full_thread_summary",
  };
  const unstartedFailedCodexRun: OrchestrationV2Run = {
    id: RunId.make("run-failed-unstarted"),
    threadId: baseThread.id,
    ordinal: 21,
    providerInstanceId: CODEX,
    modelSelection: { instanceId: CODEX, model: "gpt-5.4" },
    providerThreadId: null,
    userMessageId: MessageId.make("msg-failed-unstarted"),
    rootNodeId: null,
    activeAttemptId: null,
    status: "failed",
    requestedAt: at,
    startedAt: null,
    completedAt: at,
    checkpointId: null,
    contextHandoffId: null,
  };
  const thread = {
    ...baseThread,
    runs: [...baseThread.runs, unstartedFailedCodexRun],
    items: [historicalHandoffItem, ...baseThread.items],
  };
  using _environment = installFakeEnvironment([thread], {
    acceptCommands: true,
    providers: [claudeWithTwoModels, CODEX_PROVIDER],
  });
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
  });
  const router = getRouter(
    createMemoryHistory({ initialEntries: [`/${ENVIRONMENT_ID}/${thread.id}`] }),
  );
  await router.load();
  await using _app = await render(<AppRoot router={router} />, { router: false });

  const lastAnswer = page.getByText(`Answer 19 for ${thread.id}.`);
  await expect.element(lastAnswer).toBeVisible();
  // Unstarted failed run must NOT trigger a pending handoff banner.
  await expect
    .element(page.getByText("Context handoff pending", { exact: true }))
    .not.toBeInTheDocument();

  // Wheel up to disengage stick-to-bottom, then scroll to top so the bottom of the timeline is off-screen.
  const messagesScroller = document.querySelector<HTMLElement>(".messages-timeline-scroll");
  expect(messagesScroller).not.toBeNull();
  await vi.waitFor(() =>
    expect(messagesScroller!.scrollHeight).toBeGreaterThan(messagesScroller!.clientHeight),
  );
  const bottomScrollTop = messagesScroller!.scrollTop;
  await userEvent.wheel(lastAnswer, { delta: { y: -400 } });
  await vi.waitFor(() => expect(messagesScroller!.scrollTop).toBeLessThan(bottomScrollTop));
  messagesScroller!.scrollTop = 0;
  messagesScroller!.dispatchEvent(new Event("scroll"));
  await expect.element(page.getByText("Context handoff", { exact: true })).toBeVisible();

  await page.getByRole("button", { name: "Claude Opus 4.6", exact: true }).click();
  await userEvent.type(page.getByPlaceholder("Search models..."), "GPT-5.4");
  await page.getByRole("option", { name: "GPT-5.4", exact: false }).click();
  await userEvent.keyboard("{Escape}");

  const pendingBanner = page.getByText("Context handoff pending", { exact: true });
  await expect.element(pendingBanner).toBeVisible();
  expect(pendingBanner.elements()).toHaveLength(1);
  expect(pendingBanner.element().closest("[data-composer-banner-stack='true']")).not.toBeNull();
  const bannerRect = pendingBanner.element().getBoundingClientRect();
  expect(bannerRect.top).toBeGreaterThanOrEqual(0);
  expect(bannerRect.bottom).toBeLessThanOrEqual(window.innerHeight);
  expect(messagesScroller!.scrollTop).toBeLessThan(bottomScrollTop);
  await expect.element(page.getByText("Context handoff", { exact: true })).toBeVisible();
  await checkFanoutPreview(thread.id, pendingBanner);
});

it("keeps compaction available for delegation text and previews only picker changes", async () => {
  const viewport = { width: window.innerWidth, height: window.innerHeight };
  await page.viewport(1280, 800);
  await using _viewport = {
    [Symbol.asyncDispose]: () => page.viewport(viewport.width, viewport.height),
  };
  const thread = coldClaudeThread("thread-claude-delegation");
  using _environment = installFakeEnvironment([thread], {
    acceptCommands: true,
    providers: [claudeWithTwoModels, CODEX_PROVIDER],
  });
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
  });
  const router = getRouter(
    createMemoryHistory({ initialEntries: [`/${ENVIRONMENT_ID}/${thread.id}`] }),
  );
  await router.load();
  await using _app = await render(<AppRoot router={router} />, { router: false });

  await expect.element(page.getByText(`Answer 2 for ${thread.id}.`)).toBeVisible();
  const pendingBanner = page.getByText("Context handoff pending", { exact: true });
  const compactAndSend = page.getByRole("button", { name: "Compact and send" });
  await expect.element(pendingBanner).not.toBeInTheDocument();
  await expect.element(compactAndSend).toBeVisible();

  const editor = page.getByTestId("composer-editor");
  await userEvent.click(editor);
  await userEvent.type(editor, "&GPT-5.4");
  await page.getByRole("option", { name: "GPT-5.4", exact: false }).click();
  await expect.element(editor.getByRole("button", { name: /Model GPT-5\.4/ })).toBeVisible();
  const switchBanner = page.getByText("Next turn · Model", { exact: true });
  await expect.element(pendingBanner).not.toBeInTheDocument();
  await expect.element(switchBanner).not.toBeInTheDocument();
  await expect.element(compactAndSend).toBeVisible();

  const replacePrompt = async (prompt: string) => {
    await userEvent.click(editor);
    await userEvent.keyboard("{Control>}a{/Control}{Backspace}");
    const clipboardData = new DataTransfer();
    clipboardData.setData("text/plain", prompt);
    editor
      .element()
      .dispatchEvent(
        new ClipboardEvent("paste", { clipboardData, bubbles: true, cancelable: true }),
      );
  };
  await replacePrompt("Ask model:claudeAgent/claude-sonnet-4-6 to summarize.");
  await expect.element(editor.getByRole("button", { name: /Model .*Sonnet 4\.6/ })).toBeVisible();
  await expect.element(pendingBanner).not.toBeInTheDocument();
  await expect.element(switchBanner).not.toBeInTheDocument();
  await expect.element(compactAndSend).toBeVisible();

  await replacePrompt("Ask model:codex/gpt-5.5 to review.");
  await expect.element(editor.getByRole("button", { name: /Model GPT-5\.5/ })).toBeVisible();
  await expect.element(pendingBanner).not.toBeInTheDocument();
  await expect.element(switchBanner).not.toBeInTheDocument();
  await expect.element(compactAndSend).toBeVisible();

  await page.getByRole("button", { name: "Claude Opus 4.6", exact: true }).click();
  await page.getByRole("option", { name: /Sonnet 4\.6/ }).click();
  await userEvent.keyboard("{Escape}");
  await checkFanoutPreview(thread.id, switchBanner);
  await expect.element(pendingBanner).not.toBeInTheDocument();
});
