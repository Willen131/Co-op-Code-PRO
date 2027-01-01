import { createMemoryHistory } from "@tanstack/react-router";
import { scopeProjectRef, scopeThreadRef } from "@coop-code/client-runtime/environment";
import { ThreadId, WS_METHODS } from "@coop-code/contracts";
import { DEFAULT_CLIENT_SETTINGS } from "@coop-code/contracts/settings";
import {
  compileResolvedKeybindingsConfig,
  mergeWithDefaultKeybindings,
} from "@coop-code/shared/keybindings";
import type * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import { expect, it, vi } from "vite-plus/test";
import { cdp, page, userEvent } from "vite-plus/test/browser";

import { AppRoot } from "~/AppRoot";
// The route loads ChatView lazily, and its first transform (React Compiler over ~4k lines)
// takes 6-11s; importing it here keeps that out of the test's timeout.
import "~/components/ChatView";
import { attachTimelineViewport } from "~/components/chat/timelineViewport";
import { DraftId, useComposerDraftStore } from "~/composerDraftStore";
import { __setClientSettingsForTests } from "~/hooks/useSettings";
import stylesheet from "~/index.css?inline";
import { startWorkspaceFocus } from "~/lib/workspaceFocus";
import { useRightPanelStore } from "~/rightPanelStore";
import { getRouter } from "~/router";
import {
  ENVIRONMENT_ID,
  PROJECT_ID,
  answerRpc,
  dispatchedCommands,
  installFakeEnvironment,
  rejectPendingCommand,
  threadWithHistory,
  type FakeDriver,
} from "../../test/fakeEnvironment";
import { act, render } from "../../test/render";

const PNG = Uint8Array.from(
  atob(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=",
  ),
  (char) => char.charCodeAt(0),
);

/** Accepts every attachment upload without sending its bytes, until disposed. */
function acceptAttachmentUploads(): Disposable {
  const mint = answerRpc(WS_METHODS.attachmentsCreateUploadUrl, () =>
    Effect.succeed({ attachmentId: "upload-1", relativeUrl: "/upload", expiresAt: 0 }),
  );
  // Sending verifies each ready upload still exists on the server.
  const verify = answerRpc(WS_METHODS.assetsCreateUrl, () =>
    Effect.succeed({ relativeUrl: "/upload-1", expiresAt: 0 }),
  );
  const status = vi.spyOn(XMLHttpRequest.prototype, "status", "get").mockReturnValue(200);
  const send = vi.spyOn(XMLHttpRequest.prototype, "send").mockImplementation(function (
    this: XMLHttpRequest,
  ) {
    queueMicrotask(() => this.dispatchEvent(new ProgressEvent("load")));
  });
  return {
    [Symbol.dispose]: () => {
      send.mockRestore();
      status.mockRestore();
      mint[Symbol.dispose]();
      verify[Symbol.dispose]();
    },
  };
}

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

// One input event, where typing a key at a time takes seconds on a loaded CI runner.
const insertText = (text: string) => cdp().send("Input.insertText", { text });

it("a shortcut conditioned on rightPanelOpen sees the thread's open right panel", async () => {
  await page.viewport(1280, 800);
  const thread = threadWithHistory("thread-panel-shortcut", 1);
  using _environment = installFakeEnvironment([thread], {
    keybindings: mergeWithDefaultKeybindings(
      compileResolvedKeybindingsConfig([
        { key: "ctrl+t", command: "rightPanel.new", when: "rightPanelOpen && !terminalFocus" },
        { key: "ctrl+t", command: "rightPanel.toggle", when: "!rightPanelOpen" },
      ]),
    ),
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
  const composer = page.getByTestId("composer-editor");
  const toggle = page.getByRole("button", { name: "Toggle right panel", exact: true });
  await expect.element(toggle).toHaveAttribute("aria-pressed", "false");
  await toggle.click();
  await page.getByRole("button", { name: /^Files/ }).click();
  await composer.click();
  await userEvent.keyboard("{Control>}t{/Control}");
  await expect.element(page.getByRole("menuitem", { name: /Files/ })).toBeVisible();
  await expect.element(toggle).toHaveAttribute("aria-pressed", "true");
});

it("selecting a side-chat tab focuses that side chat's composer", async () => {
  const parent = threadWithHistory("focus-parent", 1);
  // The shell loaded by the file's first test stays; a family read serves side chats added later.
  const sideChat = (name: string) => ({
    ...threadWithHistory(name, 1),
    sideChatOf: parent.id,
    olderSettled: true as const,
  });
  const side = sideChat("focus-side");
  const otherSide = sideChat("focus-other-side");
  await page.viewport(1400, 900);
  using _environment = installFakeEnvironment([parent, side, otherSide]);
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
  });
  const parentRef = scopeThreadRef(ENVIRONMENT_ID, parent.id);
  useRightPanelStore.getState().openSideChat(parentRef, otherSide.id);
  useRightPanelStore.getState().openSideChat(parentRef, side.id);
  const router = getRouter(
    createMemoryHistory({ initialEntries: [`/${ENVIRONMENT_ID}/${parent.id}`] }),
  );
  await router.load();
  await using screen = await render(<AppRoot router={router} />, {
    // AppRoot brings its own router.
    router: false,
  });
  using _focus = { [Symbol.dispose]: startWorkspaceFocus(router) };
  const mainEditor = screen.getByRole("textbox", { name: `Message ${parent.title}`, exact: true });
  const sideEditor = screen.getByRole("textbox", { name: `Message ${side.title}`, exact: true });
  await expect.element(sideEditor).toBeVisible();
  await userEvent.click(mainEditor);
  await userEvent.keyboard("main draft");

  await userEvent.click(screen.getByRole("button", { name: otherSide.title, exact: true }));
  const otherEditor = screen.getByRole("textbox", {
    name: `Message ${otherSide.title}`,
    exact: true,
  });
  await expect.element(otherEditor).toHaveFocus();
  await userEvent.keyboard("other draft");
  await expect.element(otherEditor).toHaveTextContent("other draft");

  await userEvent.click(screen.getByRole("button", { name: side.title, exact: true }));
  await expect.element(sideEditor).toHaveFocus();
  await expect.element(mainEditor).toHaveTextContent("main draft");
});

it("/side sends the draft's attachments and context, and keeps them when it does not start", async () => {
  await page.viewport(1400, 900);
  const thread = threadWithHistory("side-attachments", 1);
  let holdFork = false;
  using _environment = installFakeEnvironment([thread], {
    acceptCommands: true,
    holdCommand: (command) => holdFork && command.type === "thread.fork",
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
  using _uploads = acceptAttachmentUploads();
  await expect.element(page.getByText(`Answer 0 for ${thread.id}.`)).toBeVisible();

  const editor = page.getByRole("textbox", { name: `Message ${thread.title}`, exact: true });
  const image = page.getByRole("img", { name: "shot.png" });
  const sendImageToSideChat = async () => {
    await userEvent.click(editor);
    const clipboardData = new DataTransfer();
    clipboardData.items.add(new File([PNG], "shot.png", { type: "image/png" }));
    editor
      .element()
      .dispatchEvent(
        new ClipboardEvent("paste", { clipboardData, bubbles: true, cancelable: true }),
      );
    await expect.element(image).toBeVisible();
    await insertText("/side what is this?");
    await userEvent.keyboard("{Enter}");
    await expect.element(image).not.toBeInTheDocument();
  };
  // The tab opens once the start finished; until then `/side` refuses another side chat.
  const sideChatTabs = page.getByRole("button", { name: "Side chat", exact: true });
  const sentMessage = async (fields: Record<string, unknown>, openTabs: number) => {
    await vi.waitFor(() =>
      expect(dispatchedCommands()).toContainEqual(
        expect.objectContaining({ type: "message.dispatch", ...fields }),
      ),
    );
    await expect.element(sideChatTabs).toHaveLength(openTabs);
  };

  await sendImageToSideChat();
  await sentMessage(
    {
      text: "what is this?",
      attachments: [expect.objectContaining({ type: "image", id: "upload-1" })],
      context: {
        version: 1,
        records: [expect.objectContaining({ kind: "image", attachmentId: "upload-1" })],
      },
    },
    1,
  );

  // A reply alone is enough to send.
  await page.getByRole("button", { name: "Reply to this response" }).first().click();
  await userEvent.click(editor);
  await insertText("/side ");
  await userEvent.keyboard("{Enter}");
  await sentMessage(
    {
      context: expect.objectContaining({
        records: [expect.objectContaining({ kind: "response" })],
      }),
    },
    2,
  );

  // A failed start puts the message back after the draft typed meanwhile.
  holdFork = true;
  await sendImageToSideChat();
  await insertText("next draft");
  await vi.waitFor(() =>
    expect(dispatchedCommands().filter((command) => command.type === "thread.fork")).toHaveLength(
      3,
    ),
  );
  await rejectPendingCommand("Side chats are paused.");
  await expect.element(image).toBeVisible();
  await vi.waitFor(() =>
    expect((editor.element() as HTMLElement).innerText.split("\n").filter(Boolean)).toEqual([
      "next draft",
      "/side what is this?",
    ]),
  );
});

it("aligns the timeline scrollbar beside the inline details panel without shifting content", async () => {
  const { innerWidth, innerHeight } = window;
  await page.viewport(1440, 900);
  await using _viewport = { [Symbol.asyncDispose]: () => page.viewport(innerWidth, innerHeight) };
  using _detailsWidth = {
    [Symbol.dispose]: () => localStorage.removeItem("coop.threadDetailsWidth"),
  };
  const style = document.createElement("style");
  style.textContent = stylesheet;
  document.head.append(style);
  using _style = { [Symbol.dispose]: () => style.remove() };
  const thread = threadWithHistory("inline-details-scrollbar", 30);
  using _environment = installFakeEnvironment([thread]);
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
  const lastAnswer = page.getByText("Answer 29 for inline-details-scrollbar.");
  await expect.element(lastAnswer).toBeVisible();

  const toggleDetails = page.getByRole("button", { name: "Toggle thread details panel" });
  await toggleDetails.click();
  const detailsLocator = page.getByLabelText("Thread details", { exact: true });
  await expect.element(detailsLocator).toBeVisible();

  const canvas = document.querySelector<HTMLElement>("[data-chat-canvas]")!;
  const messages = canvas.querySelector<HTMLElement>(".messages-timeline-scroll")!;
  const detailsPanel = canvas.querySelector<HTMLElement>('[data-thread-details-panel="inline"]')!;
  const composerStack = canvas.querySelector<HTMLElement>('[data-chat-composer-stack="true"]')!;
  const shield = canvas.querySelector<HTMLElement>(".composer-scroll-shield")!;

  const assertAligned = () => {
    const scrollRect = messages.getBoundingClientRect();
    const detailsRect = detailsPanel.getBoundingClientRect();
    const contentLane = messages.querySelector<HTMLElement>(".chat-content-lane")!;
    const contentRect = contentLane.getBoundingClientRect();
    const composerRect = composerStack.getBoundingClientRect();
    const shieldRect = shield.getBoundingClientRect();
    const scrollbarWidth = (messages.offsetWidth - messages.clientWidth) / 2;

    expect(canvas.dataset.timelineScrollbarInset).toBe("true");
    expect(scrollRect.right).toBeLessThanOrEqual(detailsRect.left - 4 + 0.5);
    expect(Math.abs(contentRect.left - composerRect.left)).toBeLessThanOrEqual(1);
    expect(Math.abs(contentRect.width - composerRect.width)).toBeLessThanOrEqual(1);
    expect(shieldRect.right).toBeLessThanOrEqual(scrollRect.right - scrollbarWidth + 0.5);
    expect(shieldRect.right).toBeLessThanOrEqual(detailsRect.left - 4 + 0.5);
  };

  await vi.waitFor(assertAligned);

  const navigations: Array<{ source: string; onScrollbar?: boolean }> = [];
  const viewport = attachTimelineViewport(messages);
  using _viewportListener = { [Symbol.dispose]: () => viewport.dispose() };
  viewport.subscribe((nav) => navigations.push(nav));
  const scrollRect = messages.getBoundingClientRect();
  messages.dispatchEvent(
    new PointerEvent("pointerdown", {
      bubbles: true,
      clientX: scrollRect.right - 2,
      clientY: scrollRect.top + 80,
    }),
  );
  expect(navigations.at(-1)).toEqual({ source: "pointer", onScrollbar: true });

  await userEvent.wheel(lastAnswer, { delta: { y: -500 } });
  const scrollToEndButton = page.getByRole("button", { name: "Scroll to end" });
  await expect.element(scrollToEndButton).toBeVisible();
  const scrollToEndRect = scrollToEndButton.element().getBoundingClientRect();
  const composerRect = composerStack.getBoundingClientRect();
  expect(
    Math.abs(
      scrollToEndRect.left +
        scrollToEndRect.width / 2 -
        (composerRect.left + composerRect.width / 2),
    ),
  ).toBeLessThanOrEqual(2);

  const minimap = canvas.querySelector<HTMLElement>('[data-testid="timeline-minimap"]');
  expect(minimap).not.toBeNull();
  expect(
    Math.abs(minimap!.getBoundingClientRect().left - canvas.getBoundingClientRect().left),
  ).toBeLessThanOrEqual(1);

  const resizeHandle = page.getByRole("separator", { name: "Resize thread details sidebar" });
  const handleRect = resizeHandle.element().getBoundingClientRect();
  const initialDetailsWidth = detailsPanel.getBoundingClientRect().width;
  const startX = handleRect.left + handleRect.width / 2;
  const startY = handleRect.top + handleRect.height / 2;
  await cdp().send("Input.dispatchMouseEvent", {
    type: "mousePressed",
    x: startX,
    y: startY,
    button: "left",
    buttons: 1,
    clickCount: 1,
  });
  await cdp().send("Input.dispatchMouseEvent", {
    type: "mouseMoved",
    x: startX - 80,
    y: startY,
    button: "left",
    buttons: 1,
  });
  await vi.waitFor(() => {
    expect(detailsPanel.getBoundingClientRect().width).toBeGreaterThan(initialDetailsWidth + 60);
    assertAligned();
  });
  await cdp().send("Input.dispatchMouseEvent", {
    type: "mouseReleased",
    x: startX - 80,
    y: startY,
    button: "left",
    buttons: 0,
    clickCount: 1,
  });
  await vi.waitFor(assertAligned);

  await page.viewport(1080, 900);
  await vi.waitFor(assertAligned);

  await toggleDetails.click();
  await expect.element(detailsLocator).not.toBeInTheDocument();
  await vi.waitFor(() => {
    expect(canvas.dataset.timelineScrollbarInset).toBeUndefined();
    expect(
      Math.abs(messages.getBoundingClientRect().right - canvas.getBoundingClientRect().right),
    ).toBeLessThanOrEqual(1);
  });
});

it("aligns the draft hero overlay scrollbar beside the inline details panel", async () => {
  const { innerWidth, innerHeight } = window;
  await page.viewport(1440, 900);
  await using _viewport = { [Symbol.asyncDispose]: () => page.viewport(innerWidth, innerHeight) };
  const style = document.createElement("style");
  style.textContent = stylesheet;
  document.head.append(style);
  using _style = { [Symbol.dispose]: () => style.remove() };
  using _environment = installFakeEnvironment([]);
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
  });
  const draftId = DraftId.make("draft-details-scrollbar");
  const draftThreadId = ThreadId.make("thread-draft-details-scrollbar");
  useComposerDraftStore
    .getState()
    .setProjectDraftThreadId(scopeProjectRef(ENVIRONMENT_ID, PROJECT_ID), draftId, {
      threadId: draftThreadId,
    });
  const router = getRouter(createMemoryHistory({ initialEntries: [`/draft/${draftId}`] }));
  await router.load();
  await using _app = await render(<AppRoot router={router} />, {
    // AppRoot brings its own router.
    router: false,
  });
  const draftOverlayLocator = page.getByTestId("composer-editor");
  await expect.element(draftOverlayLocator).toBeVisible();
  await act(() =>
    useRightPanelStore
      .getState()
      .setThreadPanelOpen(scopeThreadRef(ENVIRONMENT_ID, draftThreadId), "inline", true),
  );
  const canvas = document.querySelector<HTMLElement>("[data-chat-canvas]")!;
  const draftOverlay = canvas.querySelector<HTMLElement>('[data-draft-hero-overlay="true"]')!;
  const detailsPanel = canvas.querySelector<HTMLElement>('[data-thread-details-panel="inline"]')!;
  const composerStack = draftOverlay.querySelector<HTMLElement>(
    '[data-chat-composer-stack="true"]',
  )!;
  await vi.waitFor(() => {
    expect(canvas.dataset.timelineScrollbarInset).toBe("true");
    const overlayRect = draftOverlay.getBoundingClientRect();
    const detailsRect = detailsPanel.getBoundingClientRect();
    const stackRect = composerStack.getBoundingClientRect();
    expect(overlayRect.right).toBeLessThanOrEqual(detailsRect.left - 4 + 0.5);
    expect(stackRect.right).toBeLessThanOrEqual(detailsRect.left - 32 + 1);
    expect(stackRect.width).toBeGreaterThanOrEqual(700);
  });
});
