import {
  togglePendingUserInputOptionSelection,
  type PendingUserInputDraftAnswer,
} from "@coop-code/client-runtime/state/pending-user-input";
import {
  EnvironmentId,
  RuntimeRequestId,
  ThreadId,
  type ResolvedKeybindingsConfig,
} from "@coop-code/contracts";
import type { ReactNode } from "react";
import { useState } from "react";
import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { act, fakeTimers, render } from "../../../test/render";
import type { PendingUserInput } from "../../session-logic";
import { Select, SelectTrigger } from "../ui/select";
import type { ChatComposerHandle } from "./ChatComposer";
import { ComposerPendingUserInputPanel } from "./ComposerPendingUserInputPanel";
import { useChatShortcuts } from "./useChatShortcuts";

const threadRef = { environmentId: EnvironmentId.make("env"), threadId: ThreadId.make("thread") };

const prompt: PendingUserInput = {
  requestId: RuntimeRequestId.make("question-shortcuts"),
  createdAt: "2026-10-31T00:00:00.000Z",
  dismissible: false,
  responseCapability: "live",
  questions: [
    {
      id: "question",
      header: "Rollout",
      question: "How should this ship?",
      options: [{ label: "Incremental", description: "One module at a time" }],
      multiSelect: true,
    },
  ],
};

it.each<{ focus: string; control: ReactNode; toggles: boolean }>([
  { focus: "a page button", control: <button type="button" aria-label="Focused" />, toggles: true },
  {
    focus: "a dialog",
    control: (
      <div role="dialog">
        <button type="button" aria-label="Focused" />
      </div>
    ),
    toggles: false,
  },
  {
    focus: "a popup",
    control: (
      <div data-slot="menu-popup">
        <button type="button" aria-label="Focused" />
      </div>
    ),
    toggles: false,
  },
  {
    focus: "a menu",
    control: (
      <div role="menu">
        <button type="button" role="menuitem" aria-label="Focused" />
      </div>
    ),
    toggles: false,
  },
  {
    focus: "a select",
    control: (
      <select aria-label="Focused">
        <option>One</option>
      </select>
    ),
    toggles: false,
  },
  {
    focus: "a closed select menu",
    control: (
      <Select>
        <SelectTrigger aria-label="Focused" />
      </Select>
    ),
    toggles: false,
  },
  {
    focus: "a device screen that takes the key",
    control: (
      <div
        role="application"
        aria-label="Focused"
        tabIndex={0}
        onKeyDown={(event) => event.preventDefault()}
      />
    ),
    toggles: false,
  },
])(
  "digit shortcut with focus in $focus toggles an option: $toggles",
  async ({ control, toggles }) => {
    const onToggleOption = vi.fn();
    await using screen = await render(
      <>
        {control}
        <ComposerPendingUserInputPanel
          pendingUserInputs={[prompt]}
          cwd={undefined}
          threadRef={threadRef}
          respondingRequestIds={[]}
          answers={{}}
          questionIndex={0}
          onToggleOption={onToggleOption}

          onDismiss={vi.fn()}
        />
      </>,
    );
    await expect.element(screen.getByText("Incremental")).toBeVisible();
    screen.getByLabelText("Focused").element().focus();

    await userEvent.keyboard("1");

    expect(onToggleOption.mock.calls).toEqual(toggles ? [["question", "Incremental"]] : []);
  },
);

it("opens the composer for a custom answer and only skips from inside the question", async () => {
  const onFocusCustomAnswer = vi.fn();
  const onDismiss = vi.fn();
  await using screen = await render(
    <>
      <button type="button">Outside</button>
      <ComposerPendingUserInputPanel
        pendingUserInputs={[{ ...prompt, dismissible: true }]}
        cwd={undefined}
        threadRef={threadRef}
        respondingRequestIds={[]}
        answers={{}}
        questionIndex={0}
        onToggleOption={vi.fn()}
        onFocusCustomAnswer={onFocusCustomAnswer}
        onDismiss={onDismiss}
      />
    </>,
  );
  screen.getByRole("button", { name: "Outside" }).element().focus();
  await userEvent.keyboard("{Escape}2");
  expect(onDismiss).not.toHaveBeenCalled();
  expect(onFocusCustomAnswer).toHaveBeenCalledTimes(1);
  await screen.getByRole("button", { name: /Type your own answer/ }).click();
  expect(onFocusCustomAnswer).toHaveBeenCalledTimes(2);
  await userEvent.keyboard("{Escape}");
  expect(onDismiss).toHaveBeenCalledExactlyOnceWith(prompt.requestId);
});

it("cancels auto-advance on a repeated single choice, deselection and request replacement", async () => {
  const first = {
    id: "rollout",
    header: "Rollout",
    question: "How should this ship?",
    options: [
      { label: "Incremental", description: "One module at a time", value: "incremental" },
      { label: "Together", description: "One release", value: "all" },
    ],
    multiSelect: false,
  };
  const second = { ...first, id: "follow-up", question: "Next step?" };
  function Questions({
    requestId,
    multiSelect = false,
  }: {
    requestId: string;
    multiSelect?: boolean;
  }) {
    const [answer, setAnswer] = useState<PendingUserInputDraftAnswer>({});
    const [index, setIndex] = useState(0);
    const current = { ...first, multiSelect };
    return (
      <>
        <button type="button" onClick={() => setAnswer({})}>
          Clear answer
        </button>
        <ComposerPendingUserInputPanel
          pendingUserInputs={[
            {
              ...prompt,
              requestId: RuntimeRequestId.make(requestId),
              questions: [current, second],
            },
          ]}
          cwd={undefined}
          threadRef={threadRef}
          respondingRequestIds={[]}
          answers={{ rollout: answer }}
          questionIndex={index}
          onToggleOption={(_, value) =>
            setAnswer((draft) => togglePendingUserInputOptionSelection(current, draft, value))
          }
          onAdvance={() => setIndex(1)}
          onDismiss={() => setAnswer({})}
        />
      </>
    );
  }

  await using screen = await render(<Questions requestId="rollout-1" />);
  using _timers = fakeTimers();
  const click = async (name: RegExp) => {
    const button = screen.getByRole("button", { name }).element();
    if (!(button instanceof HTMLButtonElement)) throw new Error("Expected a choice button");
    await act(() => button.click());
    return button;
  };
  const selected = await click(/Incremental/);
  await act(() => vi.advanceTimersByTime(199));
  await click(/Incremental/);
  await act(() => vi.advanceTimersByTime(201));
  expect(selected).toHaveAttribute("aria-pressed", "true");
  expect(screen.container.textContent).toContain(first.question);

  const alternative = await click(/Together/);
  await click(/Clear answer/);
  await act(() => vi.advanceTimersByTime(200));
  expect(alternative).toHaveAttribute("aria-pressed", "false");
  expect(screen.container.textContent).toContain(first.question);

  await click(/Incremental/);
  await screen.rerender(<Questions requestId="rollout-1" multiSelect />);
  await act(() => vi.advanceTimersByTime(200));
  expect(screen.container.textContent).toContain(first.question);
  const unchecked = await click(/Incremental/);
  expect(unchecked).toHaveAttribute("aria-pressed", "false");
  await screen.rerender(<Questions requestId="rollout-1" />);
  await click(/Incremental/);
  await screen.rerender(<Questions requestId="rollout-2" />);
  await act(() => vi.advanceTimersByTime(200));
  expect(screen.container.textContent).toContain(first.question);
  await click(/Together/);
  await act(() => vi.advanceTimersByTime(200));
  expect(screen.container.textContent).toContain(second.question);
});

it("cancels pending single-select auto-advance when dismissing a live question and locks while responding", async () => {
  const onToggleOption = vi.fn();
  const onAdvance = vi.fn();
  const onDismiss = vi.fn();
  const multiQuestionPrompt: PendingUserInput = {
    requestId: RuntimeRequestId.make("live-cancel-auto-advance"),
    createdAt: "2026-10-31T00:00:00.000Z",
    dismissible: true,
    responseCapability: "live",
    questions: [
      {
        id: "q1",
        header: "Step 1",
        question: "Pick first option",
        options: [{ label: "Alpha", description: "First" }],
        multiSelect: false,
      },
      {
        id: "q2",
        header: "Step 2",
        question: "Second step",
        options: [{ label: "Beta", description: "Second" }],
        multiSelect: false,
      },
    ],
  };

  await using screen = await render(
    <ComposerPendingUserInputPanel
      pendingUserInputs={[multiQuestionPrompt]}
      cwd={undefined}
      threadRef={threadRef}
      respondingRequestIds={[]}
      answers={{}}
      questionIndex={0}
      onToggleOption={onToggleOption}
      onAdvance={onAdvance}
      onDismiss={onDismiss}
    />,
  );

  // Keep both clicks on the same clock, independent of Playwright round-trip time.
  using _timers = fakeTimers();
  const option = screen.getByRole("button", { name: /Alpha/ }).element();
  const skip = screen.getByRole("button", { name: "Skip question" }).element();
  if (!(option instanceof HTMLButtonElement && skip instanceof HTMLButtonElement)) {
    throw new Error("Expected native option and skip buttons");
  }
  await act(() => option.click());
  await act(() => vi.advanceTimersByTime(199));
  expect(option).toHaveAttribute("aria-pressed", "true");
  expect(onAdvance).not.toHaveBeenCalled();
  await act(() => skip.click());
  await act(() => vi.advanceTimersByTime(300));

  expect(onToggleOption).toHaveBeenCalledExactlyOnceWith("q1", "Alpha");
  expect(onDismiss).toHaveBeenCalledExactlyOnceWith(multiQuestionPrompt.requestId);
  expect(onAdvance).not.toHaveBeenCalled();

  await screen.rerender(
    <ComposerPendingUserInputPanel
      pendingUserInputs={[multiQuestionPrompt]}
      cwd={undefined}
      threadRef={threadRef}
      respondingRequestIds={[multiQuestionPrompt.requestId]}
      answers={{}}
      questionIndex={0}
      onToggleOption={onToggleOption}
      onAdvance={onAdvance}
      onDismiss={onDismiss}
    />,
  );

  expect(screen.container.querySelector("[data-pending-user-input-dismiss]")).toBeNull();
  await userEvent.keyboard("1{Escape}");
  expect(onToggleOption).toHaveBeenCalledTimes(1);
  expect(onDismiss).toHaveBeenCalledTimes(1);
});

it("claims option digits and Escape ahead of useChatShortcuts while leaving other keys and collapsed state to the composer", async () => {
  const composerKeys: string[] = [];
  const stops: string[] = [];
  const onToggleOption = vi.fn();
  const onDismiss = vi.fn();
  const keybindings: ResolvedKeybindingsConfig = [
    {
      command: "thread.stop",
      shortcut: {
        key: "escape",
        metaKey: false,
        ctrlKey: false,
        shiftKey: false,
        altKey: false,
        modKey: false,
      },
    },
  ];
  const twoOptionPrompt: PendingUserInput = {
    ...prompt,
    dismissible: true,
    questions: [
      {
        id: "q-conflict",
        header: "Rollout",
        question: "Pick one",
        allowCustomAnswer: false,
        multiSelect: false,
        options: [
          { label: "First", description: "Option 1" },
          { label: "Second", description: "Option 2" },
        ],
      },
    ],
  };

  function Harness() {
    useChatShortcuts({
      enabled: true,
      keybindings,
      scriptKeybindings: [],
      getShortcutContext: () => ({
        terminalFocus: false,
        terminalOpen: false,
        previewFocus: false,
        previewOpen: false,
        isWeb: true,
        isDesktop: false,
        modelPickerOpen: false,
      }),
      threadFindActive: false,
      composerRef: {
        current: {
          insertTextAtEnd: (key: string) => {
            composerKeys.push(key);
            return true;
          },
        } as Partial<ChatComposerHandle> as ChatComposerHandle,
      },
      branchToolbarRef: { current: null },
      closeThreadFind: () => {},
      commands: { "thread.stop": () => void stops.push("stop") },
      fallback: () => undefined,
    });
    return (
      <>
        <div tabIndex={0} aria-label="Timeline">
          Timeline body
        </div>
        <ComposerPendingUserInputPanel
          pendingUserInputs={[twoOptionPrompt]}
          cwd={undefined}
          threadRef={threadRef}
          respondingRequestIds={[]}
          answers={{}}
          questionIndex={0}
          onToggleOption={onToggleOption}
          onDismiss={onDismiss}
        />
      </>
    );
  }

  await using screen = await render(<Harness />);
  screen.getByLabelText("Timeline").element().focus();

  await userEvent.keyboard("1a3");
  expect(onToggleOption.mock.calls).toEqual([["q-conflict", "First"]]);
  expect(composerKeys).toEqual(["a", "3"]);

  screen.getByRole("button", { name: /First/ }).element().focus();
  await userEvent.keyboard("{Escape}");
  expect(onDismiss).toHaveBeenCalledExactlyOnceWith(twoOptionPrompt.requestId);
  expect(stops).toEqual([]);

  await screen.getByTitle("Hide the question and its options").click();
  screen.getByLabelText("Timeline").element().focus();
  await userEvent.keyboard("1");
  expect(onToggleOption).toHaveBeenCalledTimes(1);
  expect(composerKeys).toEqual(["a", "3", "1"]);
});

it("blocks shortcuts during command palette, terminal focus, open popovers, and IME while allowing Alt+digit in textboxes", async () => {
  const onToggleOption = vi.fn();
  const onDismiss = vi.fn();
  const dismissiblePrompt: PendingUserInput = { ...prompt, dismissible: true };

  function Surface() {
    const [popoverOpen, setPopoverOpen] = useState(false);
    const [paletteOpen, setPaletteOpen] = useState(false);
    return (
      <>
        <textarea aria-label="Custom draft" />
        <div data-terminal-owner="drawer">
          <textarea aria-label="Terminal input" />
        </div>
        <button type="button" onClick={() => setPopoverOpen((value) => !value)}>
          Toggle popover
        </button>
        <button type="button" onClick={() => setPaletteOpen((value) => !value)}>
          Toggle palette
        </button>
        {popoverOpen && <div data-slot="popover-popup" data-open="" />}
        {paletteOpen && <div data-command-palette="" />}
        <ComposerPendingUserInputPanel
          pendingUserInputs={[dismissiblePrompt]}
          cwd={undefined}
          threadRef={threadRef}
          respondingRequestIds={[]}
          answers={{}}
          questionIndex={0}
          onToggleOption={onToggleOption}
          onDismiss={onDismiss}
        />
      </>
    );
  }

  await using screen = await render(<Surface />);
  const textarea = screen.getByLabelText("Custom draft").element();
  textarea.focus();
  await userEvent.keyboard("1");
  expect(onToggleOption).not.toHaveBeenCalled();

  await userEvent.keyboard("{Alt>}1{/Alt}");
  expect(onToggleOption).toHaveBeenCalledTimes(1);

  const optionButton = screen.getByRole("button", { name: /Incremental/ }).element();
  optionButton.focus();
  optionButton.dispatchEvent(
    new KeyboardEvent("keydown", { key: "Escape", isComposing: true, bubbles: true }),
  );
  optionButton.dispatchEvent(
    new KeyboardEvent("keydown", { key: "1", isComposing: true, bubbles: true }),
  );
  expect(onDismiss).not.toHaveBeenCalled();
  expect(onToggleOption).toHaveBeenCalledTimes(1);

  await screen.getByRole("button", { name: "Toggle popover" }).click();
  optionButton.focus();
  await userEvent.keyboard("1{Escape}");
  expect(onToggleOption).toHaveBeenCalledTimes(1);
  expect(onDismiss).not.toHaveBeenCalled();
  await screen.getByRole("button", { name: "Toggle popover" }).click();

  await screen.getByRole("button", { name: "Toggle palette" }).click();
  optionButton.focus();
  await userEvent.keyboard("1{Escape}");
  expect(onToggleOption).toHaveBeenCalledTimes(1);
  expect(onDismiss).not.toHaveBeenCalled();
  await screen.getByRole("button", { name: "Toggle palette" }).click();

  screen.getByLabelText("Terminal input").element().focus();
  await userEvent.keyboard("{Alt>}1{/Alt}");
  expect(onToggleOption).toHaveBeenCalledTimes(1);
});

it("handles 10+ long options, multi-select value preservation, choice-only and optional blank questions", async () => {
  const onToggleOption = vi.fn();
  const onFocusCustomAnswer = vi.fn();
  const longToken = "x".repeat(120);
  const elevenOptions = Array.from({ length: 11 }, (_, index) => ({
    label: index === 0 ? `Option ${longToken}` : `Option ${index + 1}`,
    description: index === 0 ? `Desc ${longToken}` : `Description ${index + 1}`,
    value: `val-${index + 1}`,
  }));

  const longPrompt: PendingUserInput = {
    requestId: RuntimeRequestId.make("long-options"),
    createdAt: "2026-10-31T00:00:00.000Z",
    dismissible: true,
    responseCapability: "live",
    questions: [
      {
        id: "many",
        header: "Many",
        question: "Pick from many options",
        options: elevenOptions,
        multiSelect: true,
        allowCustomAnswer: true,
      },
      {
        id: "choice-only",
        header: "Strict",
        question: "Pick exact values",
        allowCustomAnswer: false,
        multiSelect: true,
        options: [
          { label: "Same", description: "First", value: " first\t" },
          { label: "Same", description: "Second", value: "second" },
        ],
      },
      {
        id: "optional-text",
        header: "Notes",
        question: "Optional notes",
        options: [],
        multiSelect: false,
        required: false,
      },
    ],
  };

  await using screen = await render(
    <div style={{ width: "360px" }}>
      <ComposerPendingUserInputPanel
        pendingUserInputs={[longPrompt]}
        cwd={undefined}
        threadRef={threadRef}
        respondingRequestIds={[]}
        answers={{ many: { selectedOptionValues: ["val-1", "val-11"] } }}
        questionIndex={0}
        onToggleOption={onToggleOption}
        onFocusCustomAnswer={onFocusCustomAnswer}
        onDismiss={vi.fn()}
      />
    </div>,
  );

  const firstBtn = screen.getByRole("button", { name: new RegExp(longToken) }).element();
  const eleventhBtn = screen.getByRole("button", { name: /Option 11/ }).element();
  expect(firstBtn.getAttribute("aria-pressed")).toBe("true");
  expect(eleventhBtn.getAttribute("aria-pressed")).toBe("true");
  expect(firstBtn.scrollWidth).toBeLessThanOrEqual(firstBtn.clientWidth + 1);
  expect(eleventhBtn.querySelector("kbd")).toBeNull();
  expect(
    screen
      .getByRole("button", { name: /Type your own answer/ })
      .element()
      .querySelector("kbd"),
  ).toBeNull();

  await userEvent.keyboard("9");
  expect(onToggleOption).toHaveBeenCalledWith("many", "val-9");
  expect(onFocusCustomAnswer).not.toHaveBeenCalled();

  await screen.getByRole("button", { name: /Option 11/ }).click();
  expect(onToggleOption).toHaveBeenCalledWith("many", "val-11");

  await screen.rerender(
    <ComposerPendingUserInputPanel
      pendingUserInputs={[longPrompt]}
      cwd={undefined}
      threadRef={threadRef}
      respondingRequestIds={[]}
      answers={{ "choice-only": { selectedOptionValues: [" first\t"] } }}
      questionIndex={1}
      onToggleOption={onToggleOption}
      onFocusCustomAnswer={onFocusCustomAnswer}
      onDismiss={vi.fn()}
    />,
  );
  expect(screen.container.textContent).not.toContain("Type your own answer");
  const sameButtons = screen.getByRole("button", { name: /Same/ }).all();
  expect(sameButtons).toHaveLength(2);
  expect(sameButtons[0]!.element().getAttribute("aria-pressed")).toBe("true");
  expect(sameButtons[1]!.element().getAttribute("aria-pressed")).toBe("false");

  await screen.rerender(
    <ComposerPendingUserInputPanel
      pendingUserInputs={[longPrompt]}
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
  await expect.element(screen.getByRole("button", { name: "Skip question" })).toBeVisible();
  expect(screen.container.textContent).not.toContain("Select an option");
});
