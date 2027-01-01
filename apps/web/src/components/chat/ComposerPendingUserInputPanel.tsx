import { type RuntimeRequestId, type ScopedThreadRef } from "@coop-code/contracts";
import type { ClientSettings } from "@coop-code/contracts/settings";
import { userInputDraftKey } from "@coop-code/client-runtime/state/thread-requests";
import { markdownProseDirection, textDirection } from "~/textDirection";
import { useGT } from "gt-react";
import {
  memo,
  use,
  useEffect,
  useEffectEvent,
  useRef,
  useState,
  useSyncExternalStore,
  type RefObject,
} from "react";
import { flushSync } from "react-dom";
import { BackgroundThreadContext } from "./backgroundThread";
import { CircleHelpIcon } from "lucide-react";
import { type PendingUserInput } from "../../session-logic";
import {
  canCombinePendingUserInputAnswers,
  type PendingUserInputDraftAnswer,
} from "@coop-code/client-runtime/state/pending-user-input";
import {
  derivePendingUserInputProgress,
  visiblePendingUserInputOptions,
} from "../../pendingUserInput";
import {
  usePendingUserInputAnswers,
  usePendingUserInputQuestionIndex,
} from "../../questionAttachments";
import { isCommandPaletteOpen } from "../../commandPaletteBus";
import { getTerminalFocusOwner } from "../../lib/terminalFocus";
import { useOwnerWindow } from "../../lib/ownerWindow";
import { CheckboxMark } from "../ui/checkbox";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import { Kbd as Keycap } from "../ui/kbd";
import { Button } from "../ui/button";
import { cn, isMacPlatform } from "~/lib/utils";
import { isInSideChatPane } from "~/lib/sideChatPane";
import { InlineAnswer, AnswerActions, AnswerHints } from "./ComposerPendingUserInputPanelControls";
import { ComposerBanner } from "./ComposerBanner";
import { TYPE_TO_FOCUS_FLOATING_LAYER_SELECTOR } from "./composerFocusRedirect";
import ChatMarkdown from "../ChatMarkdown";

const SINGLE_SELECT_AUTO_ADVANCE_MS = 200;

function cancelAutoAdvance(owner: Window, timer: RefObject<number | null>) {
  if (timer.current === null) return;
  owner.clearTimeout(timer.current);
  timer.current = null;
}

const Kbd = memo(Keycap);
const EXCLUDED_SHORTCUT_TARGET_SELECTOR =
  'select, [role="dialog"], [role="alertdialog"], [aria-modal="true"], [role="menu"], [role="listbox"], [role="combobox"], [data-slot$="popup"]';
const EXCLUDED_ESCAPE_TARGET_SELECTOR =
  'input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="textbox"], [role="dialog"], [role="alertdialog"], [aria-modal="true"], [role="menu"], [role="listbox"], [role="combobox"], [data-slot$="popup"]';

function isEditableInputTarget(target: EventTarget | null): boolean {
  if (target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement) return true;
  return (
    target instanceof HTMLElement &&
    target.closest('[contenteditable]:not([contenteditable="false"]), [role="textbox"]') !== null
  );
}

function altShortcutDigit(event: globalThis.KeyboardEvent): number {
  if (!event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return Number.NaN;
  const codeMatch = /^Digit([1-9])$/.exec(event.code);
  if (codeMatch) return Number.parseInt(codeMatch[1]!, 10);
  const keyMatch = /^([1-9])$/.exec(event.key);
  return keyMatch ? Number.parseInt(keyMatch[1]!, 10) : Number.NaN;
}

function isImeKeyEvent(
  event: { readonly isComposing?: boolean; readonly keyCode?: number; readonly key?: string },
  composing: boolean,
): boolean {
  return (
    composing || event.isComposing === true || event.keyCode === 229 || event.key === "Process"
  );
}

function subscribeToDocumentFocus(doc: Document, onChange: () => void): () => void {
  doc.addEventListener("focusin", onChange);
  doc.addEventListener("focusout", onChange);
  return () => {
    doc.removeEventListener("focusin", onChange);
    doc.removeEventListener("focusout", onChange);
  };
}

interface PendingUserInputPanelProps {
  pendingUserInputs: PendingUserInput[];
  cwd: string | undefined;
  threadRef: ScopedThreadRef;
  disabled?: boolean;
  respondingRequestIds: RuntimeRequestId[];
  answers: Record<string, PendingUserInputDraftAnswer>;
  questionIndex: number;
  onToggleOption: (questionId: string, optionValue: string) => void;
  onAdvance?: () => void;
  onFocusCustomAnswer?: () => void;
  onPrevious?: () => void;
  onChangeCustomAnswer?: (questionId: string, value: string) => void;
  sendShortcut?: ClientSettings["sendShortcut"];
  onDismiss: (requestId: RuntimeRequestId) => void;
}

export const ComposerPendingUserInputPanel = memo(function ComposerPendingUserInputPanel({
  pendingUserInputs,
  respondingRequestIds,
  ...props
}: PendingUserInputPanelProps) {
  const activePrompt = pendingUserInputs[0];
  if (!activePrompt) return null;
  return (
    <ComposerPendingUserInputCard
      key={activePrompt.requestId}
      prompt={activePrompt}
      isResponding={respondingRequestIds.includes(activePrompt.requestId)}
      {...props}
    />
  );
});

const ComposerPendingUserInputCard = memo(function ComposerPendingUserInputCard({
  prompt,
  cwd,
  threadRef,
  disabled = false,
  isResponding,
  answers,
  questionIndex,
  onToggleOption,
  onAdvance,
  onFocusCustomAnswer,
  onPrevious,
  onChangeCustomAnswer,
  sendShortcut,
  onDismiss,
}: Omit<PendingUserInputPanelProps, "pendingUserInputs" | "respondingRequestIds"> & {
  prompt: PendingUserInput;
  isResponding: boolean;
}) {
  const gt = useGT();
  const ownerWindow = useOwnerWindow();
  const ownerDocument = ownerWindow.document;
  // Message-mode requests remain answerable after their provider turn ends.
  const canRespond = prompt.responseCapability !== "not_resumable";
  const responseDisabled = disabled || isResponding || !canRespond;
  const [collapsedQuestionId, setCollapsedQuestionId] = useState<string | null>(null);
  const [optimisticSingleSelect, setOptimisticSingleSelect] = useState<{
    readonly questionId: string;
    readonly optionValue: string;
  } | null>(null);
  const [customAnswerMode, setCustomAnswerMode] = useState<{
    readonly questionId: string;
    readonly suppressedSingleSelect: string | null;
  } | null>(null);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const optionsRef = useRef<HTMLDivElement | null>(null);
  const autoAdvanceTimerRef = useRef<number | null>(null);
  const composingRef = useRef(false);
  // Keep question identity stable for its shortcut listener.
  const progress = derivePendingUserInputProgress(prompt.questions, answers, questionIndex);
  const activeQuestion = progress.activeQuestion;
  const customAnswerActive = progress.usingCustomAnswer;
  const hasNextQuestion = questionIndex < prompt.questions.length - 1;
  const canAutoAdvance =
    !responseDisabled && hasNextQuestion && !!activeQuestion && !activeQuestion.multiSelect;
  if (
    optimisticSingleSelect !== null &&
    (!canAutoAdvance ||
      optimisticSingleSelect.questionId !== activeQuestion?.id ||
      customAnswerActive ||
      progress.selectedOptionValues.includes(optimisticSingleSelect.optionValue))
  ) {
    setOptimisticSingleSelect(null);
  }
  const suppressedSingleSelectStillMatches =
    customAnswerMode !== null &&
    customAnswerMode.questionId === activeQuestion?.id &&
    !activeQuestion?.multiSelect &&
    customAnswerMode.suppressedSingleSelect !== null &&
    progress.selectedOptionValues.length === 1 &&
    progress.selectedOptionValues[0] === customAnswerMode.suppressedSingleSelect;
  if (
    customAnswerMode !== null &&
    (customAnswerMode.questionId !== activeQuestion?.id ||
      (!customAnswerActive &&
        !activeQuestion?.multiSelect &&
        progress.selectedOptionValues.length > 0 &&
        !suppressedSingleSelectStillMatches))
  ) {
    setCustomAnswerMode(null);
  } else if (
    customAnswerMode !== null &&
    customAnswerMode.questionId === activeQuestion?.id &&
    customAnswerMode.suppressedSingleSelect !== null &&
    progress.selectedOptionValues.length === 0
  ) {
    setCustomAnswerMode({
      questionId: customAnswerMode.questionId,
      suppressedSingleSelect: null,
    });
  }
  const isCollapsed = collapsedQuestionId !== null && collapsedQuestionId === activeQuestion?.id;
  const hasCustomEditor = Boolean(onChangeCustomAnswer || onFocusCustomAnswer);
  const canTypeAnswer = activeQuestion?.allowCustomAnswer !== false && hasCustomEditor;
  const canAdvance =
    !responseDisabled && progress.canAdvance && (hasNextQuestion || progress.isComplete);
  const canSkip = prompt.dismissible && !responseDisabled;
  const hasOptimisticSingleSelect =
    !activeQuestion?.multiSelect &&
    !customAnswerActive &&
    optimisticSingleSelect !== null &&
    optimisticSingleSelect.questionId === activeQuestion?.id;
  const effectiveSelectedOptionValues: ReadonlyArray<string> =
    customAnswerActive && activeQuestion && !canCombinePendingUserInputAnswers(activeQuestion)
      ? []
      : hasOptimisticSingleSelect
        ? [optimisticSingleSelect.optionValue]
        : suppressedSingleSelectStillMatches
          ? []
          : progress.selectedOptionValues;
  const visibleOptions = visiblePendingUserInputOptions(
    activeQuestion,
    effectiveSelectedOptionValues,
    { canTypeCustomAnswer: canTypeAnswer },
  );
  // Read before later hooks to preserve the question's compiler cache.
  const draftSelectedOptions = visibleOptions.map((option) => {
    const normalizedValue = option.value ?? option.label.trim();
    return effectiveSelectedOptionValues.includes(normalizedValue);
  });
  const customAnswerHighlighted =
    canTypeAnswer &&
    (customAnswerActive ||
      (customAnswerMode !== null && customAnswerMode.questionId === activeQuestion?.id));

  useEffect(() => {
    const onCompositionStart = () => {
      composingRef.current = true;
    };
    const onCompositionEnd = () => {
      composingRef.current = false;
    };
    ownerDocument.addEventListener("compositionstart", onCompositionStart, true);
    ownerDocument.addEventListener("compositionend", onCompositionEnd, true);
    ownerWindow.addEventListener("blur", onCompositionEnd);
    return () => {
      composingRef.current = false;
      ownerDocument.removeEventListener("compositionstart", onCompositionStart, true);
      ownerDocument.removeEventListener("compositionend", onCompositionEnd, true);
      ownerWindow.removeEventListener("blur", onCompositionEnd);
    };
  }, [ownerDocument, ownerWindow]);

  useEffect(
    () => () => cancelAutoAdvance(ownerWindow, autoAdvanceTimerRef),
    [activeQuestion?.id, ownerWindow],
  );

  const selectedValue = effectiveSelectedOptionValues[0];
  useEffect(() => {
    if (canAutoAdvance && selectedValue !== undefined && progress.customAnswer.length === 0) return;
    cancelAutoAdvance(ownerWindow, autoAdvanceTimerRef);
  }, [canAutoAdvance, progress.customAnswer, ownerWindow, selectedValue]);

  const clearAutoAdvance = () => cancelAutoAdvance(ownerWindow, autoAdvanceTimerRef);

  const advanceQuestion = () => {
    if (onAdvance) {
      onAdvance();
      return;
    }
    const requestKey = userInputDraftKey(
      threadRef.environmentId,
      threadRef.threadId,
      prompt.requestId,
    );
    const nextIndex = Math.min(prompt.questions.length - 1, questionIndex + 1);
    usePendingUserInputQuestionIndex.setState((existing) => ({
      ...existing,
      [requestKey]: nextIndex,
    }));
  };
  const advanceQuestionEvent = useEffectEvent(advanceQuestion);

  const handleOptionSelection = (
    questionId: string,
    optionValue: string,
    normalizedOptionValue = optionValue,
  ) => {
    if (responseDisabled) return;
    const alreadySelected = effectiveSelectedOptionValues.includes(normalizedOptionValue);
    clearAutoAdvance();
    if (alreadySelected) setOptimisticSingleSelect(null);
    setCustomAnswerMode(null);
    onToggleOption(questionId, optionValue);
    if (alreadySelected || !canAutoAdvance) return;
    setOptimisticSingleSelect({ questionId, optionValue: normalizedOptionValue });
    autoAdvanceTimerRef.current = ownerWindow.setTimeout(() => {
      autoAdvanceTimerRef.current = null;
      const hadFocus = optionsRef.current?.contains(ownerDocument.activeElement) ?? false;
      flushSync(advanceQuestionEvent);
      const options = optionsRef.current;
      if (!hadFocus || !options || options.contains(ownerDocument.activeElement)) return;
      (
        options.querySelector<HTMLElement>('[aria-pressed="true"]') ??
        options.querySelector<HTMLElement>("button")
      )?.focus();
    }, SINGLE_SELECT_AUTO_ADVANCE_MS);
  };

  const handleFocusCustomAnswer = () => {
    if (responseDisabled || !canTypeAnswer || !activeQuestion) return;
    clearAutoAdvance();
    setOptimisticSingleSelect(null);
    const previousSingleSelect = !activeQuestion.multiSelect
      ? hasOptimisticSingleSelect
        ? optimisticSingleSelect.optionValue
        : (progress.selectedOptionValues[0] ?? null)
      : null;
    if (!activeQuestion.multiSelect) {
      const requestKey = userInputDraftKey(
        threadRef.environmentId,
        threadRef.threadId,
        prompt.requestId,
      );
      usePendingUserInputAnswers.setState((existing) => {
        const requestDrafts = existing[requestKey];
        const currentDraft = requestDrafts?.[activeQuestion.id];
        const hasStoredSelection = (currentDraft?.selectedOptionValues?.length ?? 0) > 0;
        const hasSeededSelection =
          !hasStoredSelection &&
          progress.selectedOptionValues.length > 0 &&
          !(requestDrafts && Object.hasOwn(requestDrafts, activeQuestion.id));
        if (!hasStoredSelection && !hasSeededSelection) {
          return existing;
        }
        const nextDraft: PendingUserInputDraftAnswer =
          currentDraft?.customAnswer && currentDraft.customAnswer.length > 0
            ? { customAnswer: currentDraft.customAnswer }
            : {};
        return {
          ...existing,
          [requestKey]: {
            ...requestDrafts,
            [activeQuestion.id]: nextDraft,
          },
        };
      });
    }
    setCustomAnswerMode({
      questionId: activeQuestion.id,
      suppressedSingleSelect: previousSingleSelect,
    });
    onFocusCustomAnswer?.();
  };

  const focusCustomAnswer = () => {
    const input = inputRef.current;
    if (input && input !== ownerDocument.activeElement) input.focus();
    else handleFocusCustomAnswer();
  };

  const handleAdvance = () => {
    if (!canAdvance) return;
    clearAutoAdvance();
    advanceQuestion();
  };

  const handleDismiss = () => {
    if (!canSkip) return;
    clearAutoAdvance();
    setOptimisticSingleSelect(null);
    setCustomAnswerMode(null);
    onDismiss(prompt.requestId);
  };

  const handleShortcutDigit = useEffectEvent((digit: number, repeat: boolean): boolean => {
    if (!activeQuestion) return false;
    const optionIndex = digit - 1;
    if (optionIndex === visibleOptions.length && canTypeAnswer) {
      if (!repeat) focusCustomAnswer();
      return true;
    }
    const option = visibleOptions[optionIndex];
    if (!option) return false;
    if (!repeat) {
      handleOptionSelection(
        activeQuestion.id,
        option.value ?? option.label,
        option.value ?? option.label.trim(),
      );
    }
    return true;
  });
  const backgroundThread = use(BackgroundThreadContext);
  const editableFocused = useSyncExternalStore(
    (onChange) => subscribeToDocumentFocus(ownerDocument, onChange),
    () => isEditableInputTarget(ownerDocument.activeElement),
  );
  const shortcutBadgePrefix =
    !responseDisabled && !isCollapsed && !backgroundThread && editableFocused
      ? isMacPlatform(navigator.platform)
        ? "⌥"
        : "Alt+"
      : "";
  const digitShortcutCount = activeQuestion
    ? Math.min(9, visibleOptions.length + (canTypeAnswer ? 1 : 0))
    : 0;
  const activeShortcutDigits =
    !responseDisabled && !isCollapsed && !backgroundThread && digitShortcutCount > 0
      ? Array.from({ length: digitShortcutCount }, (_, index) => String(index + 1)).join("")
      : undefined;

  useEffect(() => {
    if (!activeQuestion || responseDisabled || isCollapsed || backgroundThread) return;
    const handler = (event: globalThis.KeyboardEvent) => {
      if (event.defaultPrevented || isImeKeyEvent(event, composingRef.current)) return;
      if (isCommandPaletteOpen() || getTerminalFocusOwner() !== null) return;
      if (ownerDocument.querySelector(TYPE_TO_FOCUS_FLOATING_LAYER_SELECTOR) !== null) return;
      const target = event.target;
      if (isInSideChatPane(target)) return;
      if (target instanceof HTMLElement && target.closest(EXCLUDED_SHORTCUT_TARGET_SELECTOR)) {
        return;
      }
      let digit: number;
      if (isEditableInputTarget(target)) {
        digit = altShortcutDigit(event);
      } else if (event.altKey) {
        digit = altShortcutDigit(event);
      } else {
        if (event.metaKey || event.ctrlKey) return;
        digit = Number.parseInt(event.key, 10);
      }
      if (Number.isNaN(digit) || digit < 1 || digit > 9) return;
      if (handleShortcutDigit(digit, event.repeat)) {
        event.preventDefault();
      }
    };
    ownerDocument.addEventListener("keydown", handler);
    return () => ownerDocument.removeEventListener("keydown", handler);
  }, [activeQuestion, backgroundThread, isCollapsed, ownerDocument, responseDisabled]);

  if (!activeQuestion) {
    return null;
  }

  const promptDirection = markdownProseDirection(
    prompt.questions
      .flatMap((question) => {
        const questionSelected =
          question.id === activeQuestion.id
            ? effectiveSelectedOptionValues
            : (answers[question.id]?.selectedOptionValues ?? []);
        const questionVisibleOptions = visiblePendingUserInputOptions(question, questionSelected, {
          canTypeCustomAnswer: question.allowCustomAnswer !== false && hasCustomEditor,
        });
        return [
          question.header,
          question.question,
          ...questionVisibleOptions.flatMap((option) => [option.label, option.description ?? ""]),
        ];
      })
      .join(" "),
  );
  const questionTextAlign = promptDirection === "rtl" ? "text-right" : "text-left";

  return (
    <Collapsible
      dir={promptDirection}
      open={!isCollapsed}
      data-pending-user-input-panel="true"
      data-pending-user-input-shortcut-digits={activeShortcutDigits}
      data-pending-user-input-dismissible={
        canSkip && !isCollapsed && !backgroundThread ? "true" : undefined
      }
      onOpenChange={(open) => {
        if (!open) clearAutoAdvance();
        setCollapsedQuestionId(open ? null : activeQuestion.id);
      }}
      onKeyDown={(event) => {
        if (
          !canSkip ||
          isCollapsed ||
          backgroundThread ||
          event.key !== "Escape" ||
          event.defaultPrevented ||
          isImeKeyEvent(
            {
              isComposing: event.nativeEvent.isComposing,
              keyCode: event.nativeEvent.keyCode,
              key: event.key,
            },
            composingRef.current,
          ) ||
          event.repeat ||
          event.altKey ||
          event.ctrlKey ||
          event.metaKey ||
          event.shiftKey ||
          isCommandPaletteOpen() ||
          getTerminalFocusOwner() !== null ||
          ownerDocument.querySelector(TYPE_TO_FOCUS_FLOATING_LAYER_SELECTOR) !== null ||
          !(event.target instanceof Element) ||
          !event.currentTarget.contains(event.target) ||
          event.target.closest(EXCLUDED_ESCAPE_TARGET_SELECTOR) !== null
        )
          return;
        event.preventDefault();
        event.stopPropagation();
        handleDismiss();
      }}
    >
      <header className="flex items-start gap-2.5 px-3 py-2 sm:px-4">
        <span className="grid size-7 shrink-0 place-items-center rounded-lg bg-muted text-muted-foreground">
          <CircleHelpIcon aria-hidden className="size-4" />
        </span>
        <div className="grid min-w-0 flex-1 gap-0.5 pt-0.5">
          {activeQuestion.header !== activeQuestion.question && (
            <span className="sr-only" dir={textDirection(activeQuestion.header)}>
              {activeQuestion.header}
            </span>
          )}
          {isCollapsed ? (
            <p
              className="truncate text-sm font-semibold"
              dir={markdownProseDirection(activeQuestion.question)}
            >
              {activeQuestion.question}
            </p>
          ) : (
            <ChatMarkdown
              text={activeQuestion.question}
              cwd={cwd}
              threadRef={threadRef}
              lineBreaks
              className={cn(
                "text-sm font-semibold leading-relaxed text-foreground",
                questionTextAlign,
              )}
            />
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {canRespond && (
            <span className="hidden items-center gap-1.5 text-muted-foreground sm:inline-flex">
              <span aria-hidden className="size-1.5 rounded-full bg-current opacity-60" />
              {gt("Waiting for an answer")}
            </span>
          )}
          {prompt.questions.length > 1 && (
            <ComposerBanner.Count>
              {questionIndex + 1}/{prompt.questions.length}
            </ComposerBanner.Count>
          )}
          <CollapsibleTrigger
            render={<Button type="button" variant="ghost-muted" size="icon-xs" />}
            aria-label={
              isCollapsed
                ? gt("Show the question and its options")
                : gt("Hide the question and its options")
            }
            title={
              isCollapsed
                ? gt("Show the question and its options")
                : gt("Hide the question and its options")
            }
            data-pending-user-input-toggle={isCollapsed ? "collapsed" : "expanded"}
          >
            <ComposerBanner.ToggleIcon expanded={!isCollapsed} />
          </CollapsibleTrigger>
        </div>
      </header>
      <CollapsiblePanel>
        <ComposerBanner.Scroll>
          <ComposerBanner.Body className="ps-3 pe-3 pb-2 wrap-anywhere sm:ps-13 sm:pe-4">
            <div ref={optionsRef} className="space-y-1.5">
              {visibleOptions.map((option, index) => {
                const optionValue = option.value ?? option.label;
                const normalizedOptionValue = option.value ?? option.label.trim();
                const isSelected = draftSelectedOptions[index] === true;
                const className = cn(
                  questionTextAlign,
                  "flex min-w-0 w-full items-center gap-2.5 rounded-xl border px-3 py-2.5 outline-none transition-colors focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
                  isSelected
                    ? "border-primary/45 bg-primary/10 text-foreground [&_svg]:text-primary"
                    : "border-border/70 bg-background/50 text-foreground hover:bg-muted",
                  (disabled || isResponding) && "opacity-50 cursor-not-allowed",
                  !disabled && !isResponding && "cursor-pointer",
                );
                const content = (
                  <>
                    <div className="min-w-0 flex-1 flex flex-col gap-0.5 wrap-anywhere">
                      <span className="text-sm font-medium" dir={textDirection(option.label)}>
                        {option.label}
                      </span>
                      {option.description && option.description !== option.label ? (
                        <span
                          className="text-muted-foreground text-xs"
                          dir={textDirection(option.description)}
                        >
                          {option.description}
                        </span>
                      ) : null}
                    </div>
                    <span className="pointer-events-none flex shrink-0 items-center gap-2">
                      {activeQuestion.multiSelect && (
                        <CheckboxMark checked={isSelected} variant="contrast" />
                      )}
                      {index < 9 && (
                        <Kbd variant="outline">{`${shortcutBadgePrefix}${index + 1}`}</Kbd>
                      )}
                    </span>
                  </>
                );
                // Previews may contain links, so they sit outside the option button.
                return (
                  <div key={JSON.stringify([activeQuestion.id, optionValue, option.label])}>
                    <button
                      type="button"
                      aria-pressed={isSelected}
                      disabled={responseDisabled}
                      onClick={() => {
                        handleOptionSelection(
                          activeQuestion.id,
                          optionValue,
                          normalizedOptionValue,
                        );
                      }}
                      className={className}
                    >
                      {content}
                    </button>
                    {option.preview ? (
                      <ChatMarkdown
                        text={option.preview}
                        cwd={cwd}
                        threadRef={threadRef}
                        lineBreaks
                        className="px-3 py-1.5 text-xs text-foreground/70"
                      />
                    ) : null}
                  </div>
                );
              })}
              {canTypeAnswer && (
                <InlineAnswer
                  inputRef={inputRef}
                  disabled={responseDisabled}
                  autoFocus={!backgroundThread && !isCollapsed && visibleOptions.length === 0}
                  highlighted={customAnswerHighlighted}
                  shortcut={
                    visibleOptions.length < 9
                      ? `${shortcutBadgePrefix}${visibleOptions.length + 1}`
                      : null
                  }
                  question={activeQuestion}
                  value={progress.customAnswer}
                  sendShortcut={sendShortcut}
                  onChange={onChangeCustomAnswer}
                  onFocus={handleFocusCustomAnswer}
                  onActivate={focusCustomAnswer}
                  onAdvance={handleAdvance}
                  isComposing={(event) => isImeKeyEvent(event, composingRef.current)}
                />
              )}
            </div>
            <AnswerHints question={activeQuestion} />
            {!responseDisabled && (
              <AnswerActions
                optionsCount={visibleOptions.length}
                shortcutPrefix={shortcutBadgePrefix}
                canAdvance={canAdvance}
                last={progress.isLastQuestion}
                onPrevious={
                  questionIndex > 0 && onPrevious
                    ? () => {
                        clearAutoAdvance();
                        onPrevious();
                      }
                    : undefined
                }
                onAdvance={onAdvance ? handleAdvance : undefined}
                onDismiss={canSkip ? handleDismiss : undefined}
              />
            )}
          </ComposerBanner.Body>
        </ComposerBanner.Scroll>
      </CollapsiblePanel>
    </Collapsible>
  );
});
