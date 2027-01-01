import { createMemoryHistory } from "@tanstack/react-router";
import { ORCHESTRATION_V2_WS_METHODS, type OrchestrationV2Command } from "@coop-code/contracts";
import { DEFAULT_CLIENT_SETTINGS } from "@coop-code/contracts/settings";
import type * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { AppRoot } from "~/AppRoot";
import "~/components/ChatView";
import { __setClientSettingsForTests } from "~/hooks/useSettings";
import {
  usePendingUserInputAnswers,
  usePendingUserInputQuestionIndex,
} from "~/questionAttachments";
import { getRouter } from "~/router";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import {
  ENVIRONMENT_ID,
  answerRpc,
  installFakeEnvironment,
  threadWithQuestion,
  type FakeDriver,
} from "../../../test/fakeEnvironment";
import { act, fakeTimers, render } from "../../../test/render";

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

vi.mock(import("~/rpc/requestLatencyState"), async (original) => ({
  ...(await original()),
  trackRpcRequestSent: () => {},
}));

function buildTwoQuestionThread(name: string) {
  const baseThread = threadWithQuestion(name, "Unused");
  return {
    ...baseThread,
    items: baseThread.items.map((item) =>
      item.type === "user_input_request"
        ? {
            ...item,
            questions: [
              {
                id: "q1",
                header: "Rollout",
                question: "How should this deploy?",
                required: true,
                allowCustomAnswer: true,
                multiSelect: false,
                options: [
                  { label: "Alpha", value: "alpha", description: "Fast path" },
                  { label: "Other — please specify", value: "other-en", description: "Custom" },
                ],
              },
              {
                id: "q2",
                header: "Details",
                question: "Any extra details?",
                required: true,
                allowCustomAnswer: true,
                multiSelect: false,
                options: [
                  { label: "其他（自己输入）", value: "other-zh", description: "手动输入" },
                  { label: "Other — please specify", value: "other-en-2", description: "Custom" },
                ],
              },
            ],
          }
        : item,
    ),
  };
}

it("syncs composer placeholder with visibleOptions, blocks empty Enter after clearing single-select, and protects IME Enter", async () => {
  appAtomRegistry.reset();
  usePendingUserInputAnswers.setState({}, true);
  usePendingUserInputQuestionIndex.setState({}, true);
  const thread = buildTwoQuestionThread("pending-composer-sync");
  using _environment = installFakeEnvironment([thread]);
  const dispatched: OrchestrationV2Command[] = [];
  const userInputCommands = () => dispatched.filter((command) => command.type !== "thread.visit");
  using _dispatch = answerRpc(
    ORCHESTRATION_V2_WS_METHODS.dispatchCommand,
    (command: OrchestrationV2Command) => {
      dispatched.push(command);
      return Effect.succeed({ sequence: dispatched.length });
    },
  );
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
  });
  await page.viewport(1400, 900);
  const router = getRouter(
    createMemoryHistory({ initialEntries: [`/${ENVIRONMENT_ID}/${thread.id}`] }),
  );
  await router.load();
  await using _app = await render(<AppRoot router={router} />, { router: false });

  await expect.element(page.getByText("How should this deploy?")).toBeVisible();
  await expect.element(page.getByRole("button", { name: /Alpha/ })).toBeEnabled();
  const panel = document.querySelector("[data-pending-user-input-panel]");
  expect(panel?.textContent).not.toContain("Other — please specify");
  await vi.waitFor(() => {
    expect(panel?.getAttribute("data-pending-user-input-shortcut-digits")).toBe("12");
  });

  const editor = page.getByTestId("composer-editor").element();
  expect(editor.getAttribute("aria-placeholder")).toBe(
    "Type your own answer, or leave this blank to use the selected option",
  );

  // Select Alpha, then immediately switch to custom answer before 200ms auto-advance fires.
  const alphaBtn = page.getByRole("button", { name: /Alpha/ }).element() as HTMLButtonElement;
  const customBtn = page
    .getByRole("button", { name: /Type your own answer/ })
    .element() as HTMLButtonElement;
  {
    using _timers = fakeTimers();
    await act(() => alphaBtn.click());
    await act(() => vi.advanceTimersByTime(100));
    await act(() => customBtn.click());
    expect(alphaBtn).toHaveAttribute("aria-pressed", "false");
    expect(customBtn).toHaveAttribute("aria-pressed", "true");
    await act(() => vi.advanceTimersByTime(300));
  }
  await expect.element(page.getByText("How should this deploy?")).toBeVisible();

  // Empty Enter in composer must NOT advance or submit after old single-select was cleared.
  await userEvent.click(page.getByTestId("composer-editor"));
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByText("How should this deploy?")).toBeVisible();
  expect(userInputCommands()).toHaveLength(0);

  // Type a custom answer, then dispatch Enter while IME is composing: must NOT advance.
  await userEvent.keyboard("Custom rollout");
  const contentEditable = editor.querySelector('[contenteditable="true"]') ?? editor;
  await act(() => {
    contentEditable.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    contentEditable.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Enter",
        isComposing: true,
        keyCode: 229,
        bubbles: true,
        cancelable: true,
      }),
    );
  });
  await expect.element(page.getByText("How should this deploy?")).toBeVisible();

  // End IME composition, then Enter advances to Q2 where all options are folded.
  await act(() => {
    contentEditable.dispatchEvent(
      new CompositionEvent("compositionend", { bubbles: true, data: "" }),
    );
  });
  await userEvent.keyboard("{Enter}");
  await expect.element(page.getByText("Any extra details?")).toBeVisible();
  await vi.waitFor(() =>
    expect(document.activeElement).toBe(document.querySelector("[data-pending-user-input-custom]")),
  );

  // Q2 had only placeholder options -> folded to 0 visible options -> composer placeholder syncs.
  expect(panel?.textContent).not.toContain("其他（自己输入）");
  expect(panel?.textContent).not.toContain("Other — please specify");
  expect(panel?.getAttribute("data-pending-user-input-shortcut-digits")).toBe("1");
  await vi.waitFor(() => {
    expect(page.getByTestId("composer-editor").element().getAttribute("aria-placeholder")).toBe(
      "Type your answer",
    );
  });

  // Empty Enter on Q2 does NOT submit.
  await userEvent.click(page.getByTestId("composer-editor"));
  await userEvent.keyboard("{Enter}");
  expect(userInputCommands()).toHaveLength(0);

  // Real text + Enter submits both answers.
  await userEvent.keyboard("All done{Enter}");
  await vi.waitFor(() => {
    expect(userInputCommands()).toHaveLength(1);
  });
  expect(userInputCommands()[0]).toMatchObject({
    answers: {
      q1: "Custom rollout",
      q2: "All done",
    },
  });
});

it("keeps inline typing and shortcuts in the card until a valid mixed answer is submitted", async () => {
  appAtomRegistry.reset();
  usePendingUserInputAnswers.setState({}, true);
  usePendingUserInputQuestionIndex.setState({}, true);
  const thread = threadWithQuestion("pending-inline-combined", "Choose your targets");
  const questions = [
    {
      id: "targets",
      header: "Targets",
      question: "Choose your targets",
      multiSelect: true,
      minSelections: 3,
      maxSelections: 3,
      options: [
        { label: "Alpha", value: "alpha", description: "First" },
        { label: "Beta", value: "beta", description: "Second" },
        { label: "Other", isOther: true, description: "" },
      ],
    },
    { id: "notes", header: "Notes", question: "Add details", options: [] },
  ];
  using _environment = installFakeEnvironment([
    {
      ...thread,
      items: thread.items.map((item) =>
        item.type === "user_input_request" ? { ...item, questions } : item,
      ),
    },
  ]);
  const dispatched: OrchestrationV2Command[] = [];
  using _dispatch = answerRpc(
    ORCHESTRATION_V2_WS_METHODS.dispatchCommand,
    (command: OrchestrationV2Command) => {
      if (command.type !== "thread.visit") dispatched.push(command);
      return Effect.succeed({ sequence: dispatched.length + 1 });
    },
  );
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    sendShortcut: "mod-enter",
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
  });
  await page.viewport(1400, 900);
  const router = getRouter(
    createMemoryHistory({ initialEntries: [`/${ENVIRONMENT_ID}/${thread.id}`] }),
  );
  await router.load();
  await using _app = await render(<AppRoot router={router} />, { router: false });
  const field = page.getByRole("textbox", { name: "Type your own answer" });
  await expect.element(field).toBeVisible();
  await field.click();
  await userEvent.keyboard("42{Escape}{Alt>}1{/Alt}{Control>}{Enter}{/Control}");
  await expect.element(field).toHaveValue("42");
  await expect.element(page.getByText("Choose your targets")).toBeVisible();
  expect(dispatched).toHaveLength(0);
  await userEvent.keyboard("{Alt>}2{/Alt} special");
  await expect.element(field).toHaveValue("42 special");
  expect(document.activeElement).toBe(field.element());
  expect(document.body.textContent).not.toContain("Your typed text was set aside");
  await userEvent.keyboard("{Control>}{Enter}{/Control}");
  await expect.element(page.getByText("Add details")).toBeVisible();
  await vi.waitFor(() => expect(document.activeElement).toBe(field.element()));
  await userEvent.keyboard("line{Shift>}{Enter}{/Shift}two");
  await expect.element(field).toHaveValue("line\ntwo");
  expect(dispatched).toHaveLength(0);
  await userEvent.keyboard("{Control>}{Enter}{/Control}");
  await vi.waitFor(() => expect(dispatched).toHaveLength(1));
  expect(dispatched[0]).toMatchObject({
    type: "runtime-request.respond",
    answers: { targets: ["alpha", "beta", "42 special"], notes: "line\ntwo" },
  });
});
