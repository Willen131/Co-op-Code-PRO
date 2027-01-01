import { EnvironmentId, RuntimeRequestId, ThreadId } from "@coop-code/contracts";
import { userInputDraftKey } from "@coop-code/client-runtime/state/thread-requests";
import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { act, fakeTimers, render } from "../../../test/render";
import { usePendingUserInputAnswers } from "../../questionAttachments";
import type { PendingUserInput } from "../../session-logic";
import { ComposerPendingUserInputPanel } from "./ComposerPendingUserInputPanel";

const EMPTY_ANSWERS: Record<
  string,
  { readonly selectedOptionValues?: ReadonlyArray<string>; readonly customAnswer?: string }
> = {};

const threadRef = {
  environmentId: EnvironmentId.make("env-dedupe"),
  threadId: ThreadId.make("thread-dedupe"),
};

it("syncs visibleOptions across rendering, digit shortcuts, custom index, footer, and selected/choice-only retention", async () => {
  const onToggleOption = vi.fn();
  const onFocusCustomAnswer = vi.fn();
  const dedupePrompt: PendingUserInput = {
    requestId: RuntimeRequestId.make("req-dedupe-sync"),
    createdAt: "2026-10-31T00:00:00.000Z",
    dismissible: true,
    responseCapability: "live",
    questions: [
      {
        id: "q-mixed",
        header: "Target",
        question: "Where should this deploy?",
        multiSelect: true,
        allowCustomAnswer: true,
        options: [
          { label: "Staging", value: "staging", description: "Deploy to staging" },
          { label: "Other — please specify", value: "other-en", description: "Type another env" },
          { label: "Custom domain", value: "custom-domain", description: "Keep business option" },
          { label: "其他（自己输入）", value: "other-zh", description: "手动输入" },
        ],
      },
      {
        id: "q-all-folded",
        header: "Notes",
        question: "Any additional notes?",
        multiSelect: false,
        allowCustomAnswer: true,
        options: [
          { label: "其他（自己输入）", value: "zh", description: "手动输入" },
          { label: "Other — please specify", value: "en", description: "Custom" },
        ],
      },
      {
        id: "q-choice-only",
        header: "Strict",
        question: "Pick a fixed choice",
        multiSelect: false,
        allowCustomAnswer: false,
        options: [
          { label: "Staging", value: "staging", description: "Deploy to staging" },
          { label: "Other — please specify", value: "other-en", description: "Custom" },
        ],
      },
    ],
  };

  await using screen = await render(
    <ComposerPendingUserInputPanel
      pendingUserInputs={[dedupePrompt]}
      cwd={undefined}
      threadRef={threadRef}
      respondingRequestIds={[]}
      answers={{}}
      questionIndex={0}
      onToggleOption={onToggleOption}
      onFocusCustomAnswer={onFocusCustomAnswer}
      onDismiss={vi.fn()}
    />,
  );

  const panel = screen.container.querySelector("[data-pending-user-input-panel]");
  expect(panel?.getAttribute("data-pending-user-input-shortcut-digits")).toBe("123");
  expect(screen.container.textContent).toContain("Staging");
  expect(screen.container.textContent).toContain("Custom domain");
  expect(screen.container.textContent).not.toContain("Other — please specify");
  expect(screen.container.textContent).not.toContain("其他（自己输入）");

  const customBtn = screen.getByRole("button", { name: /Type your own answer/ }).element();
  expect(customBtn.querySelector("kbd")?.textContent).toBe("3");
  expect(screen.container.querySelector("footer")?.textContent).toContain("1–2Select an option");

  await userEvent.keyboard("2");
  expect(onToggleOption).toHaveBeenCalledWith("q-mixed", "custom-domain");
  await userEvent.keyboard("3");
  expect(onFocusCustomAnswer).toHaveBeenCalledTimes(1);

  // Selected placeholder option remains visible and stays in shortcut order.
  await screen.rerender(
    <ComposerPendingUserInputPanel
      pendingUserInputs={[dedupePrompt]}
      cwd={undefined}
      threadRef={threadRef}
      respondingRequestIds={[]}
      answers={{ "q-mixed": { selectedOptionValues: ["other-en"] } }}
      questionIndex={0}
      onToggleOption={onToggleOption}
      onFocusCustomAnswer={onFocusCustomAnswer}
      onDismiss={vi.fn()}
    />,
  );
  expect(screen.container.textContent).toContain("Other — please specify");
  expect(screen.container.textContent).not.toContain("其他（自己输入）");
  expect(panel?.getAttribute("data-pending-user-input-shortcut-digits")).toBe("1234");
  expect(customBtn.querySelector("kbd")?.textContent).toBe("4");

  // All options folded -> custom answer becomes digit 1 and footer hides Select an option.
  await screen.rerender(
    <ComposerPendingUserInputPanel
      pendingUserInputs={[dedupePrompt]}
      cwd={undefined}
      threadRef={threadRef}
      respondingRequestIds={[]}
      answers={{}}
      questionIndex={1}
      onToggleOption={onToggleOption}
      onFocusCustomAnswer={onFocusCustomAnswer}
      onDismiss={vi.fn()}
    />,
  );
  expect(panel?.getAttribute("data-pending-user-input-shortcut-digits")).toBe("1");
  expect(customBtn.querySelector("kbd")?.textContent).toBe("1");
  expect(screen.container.querySelector("footer")?.textContent).not.toContain("Select an option");
  await userEvent.keyboard("1");
  expect(onFocusCustomAnswer).toHaveBeenCalledTimes(2);

  // Choice-only question keeps placeholder options visible.
  await screen.rerender(
    <ComposerPendingUserInputPanel
      pendingUserInputs={[dedupePrompt]}
      cwd={undefined}
      threadRef={threadRef}
      respondingRequestIds={[]}
      answers={{}}
      questionIndex={2}
      onToggleOption={onToggleOption}
      onFocusCustomAnswer={onFocusCustomAnswer}
      onDismiss={vi.fn()}
    />,
  );
  expect(screen.container.textContent).toContain("Other — please specify");
  expect(screen.container.textContent).not.toContain("Type your own answer");
});

it.each(["click", "digit"] as const)(
  "immediately clears 200ms auto-advance, optimistic highlight, and old single-select on %s custom answer",
  async (trigger) => {
    const requestId = RuntimeRequestId.make(`req-race-${trigger}`);
    const requestKey = userInputDraftKey(threadRef.environmentId, threadRef.threadId, requestId);
    usePendingUserInputAnswers.setState({}, true);
    const onAdvance = vi.fn();
    const onFocusCustomAnswer = vi.fn();
    const racePrompt: PendingUserInput = {
      requestId,
      createdAt: "2026-10-31T00:00:00.000Z",
      dismissible: true,
      responseCapability: "live",
      questions: [
        {
          id: "q1",
          header: "Step 1",
          question: "Choose rollout strategy",
          multiSelect: false,
          allowCustomAnswer: true,
          options: [
            { label: "Alpha", value: "alpha", description: "Fast" },
            { label: "Beta", value: "beta", description: "Gradual" },
            { label: "其他（自己输入）", value: "custom-placeholder", description: "手动输入" },
          ],
        },
        {
          id: "q2",
          header: "Step 2",
          question: "Confirm schedule",
          multiSelect: false,
          allowCustomAnswer: true,
          options: [{ label: "Now", value: "now", description: "Immediate" }],
        },
      ],
    };

    function ControlledHarness() {
      const answers = usePendingUserInputAnswers((state) => state[requestKey] ?? EMPTY_ANSWERS);
      return (
        <ComposerPendingUserInputPanel
          pendingUserInputs={[racePrompt]}
          cwd={undefined}
          threadRef={threadRef}
          respondingRequestIds={[]}
          answers={answers}
          questionIndex={0}
          onToggleOption={(questionId, optionValue) => {
            usePendingUserInputAnswers.setState((existing) => ({
              ...existing,
              [requestKey]: {
                ...existing[requestKey],
                [questionId]: { customAnswer: "", selectedOptionValues: [optionValue] },
              },
            }));
          }}
          onAdvance={onAdvance}
          onFocusCustomAnswer={onFocusCustomAnswer}
          onDismiss={vi.fn()}
        />
      );
    }

    await using screen = await render(<ControlledHarness />);
    using _timers = fakeTimers();

    const alphaBtn = screen.getByRole("button", { name: /Alpha/ }).element();
    const betaBtn = screen.getByRole("button", { name: /Beta/ }).element();
    const customBtn = screen.getByRole("button", { name: /Type your own answer/ }).element();
    const customIcon = customBtn.querySelector('[data-custom-answer-icon="true"]');
    expect(customIcon).not.toBeNull();
    expect(customBtn).toHaveAttribute("aria-pressed", "false");

    // Rapid switch Alpha -> Beta never leaves both highlighted simultaneously.
    await act(() => (alphaBtn as HTMLButtonElement).click());
    expect(alphaBtn).toHaveAttribute("aria-pressed", "true");
    await act(() => vi.advanceTimersByTime(60));
    await act(() => (betaBtn as HTMLButtonElement).click());
    expect(alphaBtn).toHaveAttribute("aria-pressed", "false");
    expect(betaBtn).toHaveAttribute("aria-pressed", "true");

    // Within 200ms, switch to custom answer via click or digit shortcut (digit 3).
    await act(() => vi.advanceTimersByTime(80));
    if (trigger === "click") {
      await act(() => (customBtn as HTMLButtonElement).click());
    } else {
      await act(() => {
        document.dispatchEvent(new KeyboardEvent("keydown", { key: "3", bubbles: true }));
      });
    }

    expect(onFocusCustomAnswer).toHaveBeenCalledTimes(1);
    expect(alphaBtn).toHaveAttribute("aria-pressed", "false");
    expect(betaBtn).toHaveAttribute("aria-pressed", "false");
    expect(customBtn).toHaveAttribute("aria-pressed", "true");
    expect(customBtn).toHaveAttribute("data-custom-answer-active", "true");
    expect(customIcon?.getAttribute("class")).toContain("text-primary");
    expect(
      usePendingUserInputAnswers.getState()[requestKey]?.q1?.selectedOptionValues,
    ).toBeUndefined();

    // Advance past 200ms: auto-advance must stay cancelled.
    await act(() => vi.advanceTimersByTime(400));
    expect(onAdvance).not.toHaveBeenCalled();
  },
);

it("guards option and custom-answer shortcuts during IME compositionstart/keyCode 229/Process", async () => {
  const onToggleOption = vi.fn();
  const onFocusCustomAnswer = vi.fn();
  const onDismiss = vi.fn();
  const imePrompt: PendingUserInput = {
    requestId: RuntimeRequestId.make("req-ime-guard"),
    createdAt: "2026-10-31T00:00:00.000Z",
    dismissible: true,
    responseCapability: "live",
    questions: [
      {
        id: "q-ime",
        header: "IME",
        question: "Pick one",
        multiSelect: false,
        allowCustomAnswer: true,
        options: [
          { label: "Alpha", value: "alpha", description: "First" },
          { label: "Other — please specify", value: "other", description: "Custom" },
        ],
      },
    ],
  };

  await using screen = await render(
    <ComposerPendingUserInputPanel
      pendingUserInputs={[imePrompt]}
      cwd={undefined}
      threadRef={threadRef}
      respondingRequestIds={[]}
      answers={{}}
      questionIndex={0}
      onToggleOption={onToggleOption}
      onFocusCustomAnswer={onFocusCustomAnswer}
      onDismiss={onDismiss}
    />,
  );

  const alphaBtn = screen.getByRole("button", { name: /Alpha/ }).element();
  alphaBtn.focus();

  // compositionstart blocks digit 1, custom digit 2, and Escape even if event.isComposing is false.
  alphaBtn.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
  alphaBtn.dispatchEvent(new KeyboardEvent("keydown", { key: "1", bubbles: true }));
  alphaBtn.dispatchEvent(new KeyboardEvent("keydown", { key: "2", bubbles: true }));
  alphaBtn.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  expect(onToggleOption).not.toHaveBeenCalled();
  expect(onFocusCustomAnswer).not.toHaveBeenCalled();
  expect(onDismiss).not.toHaveBeenCalled();

  alphaBtn.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "测" }));
  alphaBtn.dispatchEvent(
    new KeyboardEvent("keydown", { key: "Process", keyCode: 229, bubbles: true }),
  );
  expect(onToggleOption).not.toHaveBeenCalled();

  // Once composition ends, custom answer digit 2 works immediately.
  await userEvent.keyboard("2");
  expect(onFocusCustomAnswer).toHaveBeenCalledTimes(1);
});
