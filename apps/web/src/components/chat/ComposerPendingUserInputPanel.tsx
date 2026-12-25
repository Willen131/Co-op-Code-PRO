import { type RuntimeRequestId, type ScopedThreadRef } from "@coop-code/contracts";
import { markdownProseDirection, textDirection } from "~/textDirection";
import { useGT } from "gt-react";
import { memo, use, useEffect, useEffectEvent, useState } from "react";
import { BackgroundThreadContext } from "./backgroundThread";
import { CircleHelpIcon } from "lucide-react";
import { type PendingUserInput } from "../../session-logic";
import type { PendingUserInputDraftAnswer } from "@coop-code/client-runtime/state/pending-user-input";
import { derivePendingUserInputProgress } from "../../pendingUserInput";
import { CheckboxMark } from "../ui/checkbox";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import { Kbd } from "../ui/kbd";
import { Button } from "../ui/button";
import { cn } from "~/lib/utils";
import { isInSideChatPane } from "~/lib/sideChatPane";
import { ComposerBanner } from "./ComposerBanner";
import ChatMarkdown from "../ChatMarkdown";

interface PendingUserInputPanelProps {
  pendingUserInputs: PendingUserInput[];
  cwd: string | undefined;
  threadRef: ScopedThreadRef;
  disabled?: boolean;
  respondingRequestIds: RuntimeRequestId[];
  answers: Record<string, PendingUserInputDraftAnswer>;
  questionIndex: number;
  onToggleOption: (questionId: string, optionValue: string) => void;
  onFocusCustomAnswer?: () => void;
  customAnswerShortcut?: string;
  onDismiss: (requestId: RuntimeRequestId) => void;
}

export const ComposerPendingUserInputPanel = memo(function ComposerPendingUserInputPanel({
  pendingUserInputs,
  cwd,
  threadRef,
  disabled = false,
  respondingRequestIds,
  answers,
  questionIndex,
  onToggleOption,
  onFocusCustomAnswer,
  customAnswerShortcut,
  onDismiss,
}: PendingUserInputPanelProps) {
  if (pendingUserInputs.length === 0) return null;
  const activePrompt = pendingUserInputs[0];
  if (!activePrompt) return null;

  return (
    <ComposerPendingUserInputCard
      key={activePrompt.requestId}
      prompt={activePrompt}
      cwd={cwd}
      threadRef={threadRef}
      disabled={disabled}
      isResponding={respondingRequestIds.includes(activePrompt.requestId)}
      answers={answers}
      questionIndex={questionIndex}
      onToggleOption={onToggleOption}
      onFocusCustomAnswer={onFocusCustomAnswer}
      customAnswerShortcut={customAnswerShortcut}
      onDismiss={onDismiss}
    />
  );
});

const ComposerPendingUserInputCard = memo(function ComposerPendingUserInputCard({
  prompt,
  cwd,
  threadRef,
  disabled,
  isResponding,
  answers,
  questionIndex,
  onToggleOption,
  onFocusCustomAnswer,
  customAnswerShortcut,
  onDismiss,
}: {
  prompt: PendingUserInput;
  cwd: string | undefined;
  threadRef: ScopedThreadRef;
  disabled: boolean;
  isResponding: boolean;
  answers: Record<string, PendingUserInputDraftAnswer>;
  questionIndex: number;
  onToggleOption: (questionId: string, optionValue: string) => void;
  onFocusCustomAnswer: (() => void) | undefined;
  customAnswerShortcut: string | undefined;
  onDismiss: (requestId: RuntimeRequestId) => void;
}) {
  const gt = useGT();
  // Message-mode requests remain answerable after their provider turn ends.
  const canRespond = prompt.responseCapability !== "not_resumable";
  const responseDisabled = disabled || isResponding || !canRespond;
  const [collapsedQuestionId, setCollapsedQuestionId] = useState<string | null>(null);
  // Keep question identity stable for its shortcut listener.
  const progress = derivePendingUserInputProgress(prompt.questions, answers, questionIndex);
  const activeQuestion = progress.activeQuestion;
  const customAnswerActive = progress.customAnswer.trim().length > 0;
  // Read before later hooks to preserve the question's compiler cache.
  const draftSelectedOptions = activeQuestion?.options.map(
    (option) =>
      !customAnswerActive && progress.selectedOptionValues.includes(option.value ?? option.label),
  );
  const isCollapsed = collapsedQuestionId !== null && collapsedQuestionId === activeQuestion?.id;
  const canTypeAnswer = activeQuestion?.allowCustomAnswer !== false && !!onFocusCustomAnswer;
  const canSkip = prompt.dismissible && !responseDisabled;

  const handleOptionSelection = (questionId: string, optionValue: string) => {
    if (!responseDisabled) onToggleOption(questionId, optionValue);
  };

  const selectOptionFromShortcut = useEffectEvent(handleOptionSelection);
  const focusAnswerFromShortcut = useEffectEvent(() => onFocusCustomAnswer?.());
  const backgroundThread = use(BackgroundThreadContext);

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- subscribes a document keydown listener for digit shortcuts while a question is answerable
  useEffect(() => {
    if (!activeQuestion || responseDisabled || isCollapsed || backgroundThread) return;
    const handler = (event: globalThis.KeyboardEvent) => {
      if (
        event.defaultPrevented ||
        event.isComposing ||
        event.metaKey ||
        event.ctrlKey ||
        event.altKey
      )
        return;
      const target = event.target;
      if (isInSideChatPane(target)) return;
      if (target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement) {
        return;
      }
      if (
        target instanceof HTMLElement &&
        target.closest(
          'select, [contenteditable]:not([contenteditable="false"]), [role="dialog"], [aria-modal="true"], [role="menu"], [role="combobox"], [data-slot$="popup"]',
        )
      ) {
        return;
      }
      const digit = Number.parseInt(event.key, 10);
      if (Number.isNaN(digit) || digit < 1 || digit > 9) return;
      const optionIndex = digit - 1;
      if (optionIndex === activeQuestion.options.length && canTypeAnswer) {
        event.preventDefault();
        focusAnswerFromShortcut();
        return;
      }
      const option = activeQuestion.options[optionIndex];
      if (!option) return;
      event.preventDefault();
      selectOptionFromShortcut(activeQuestion.id, option.value ?? option.label);
    };
    document.addEventListener("keydown", handler);
    return () => document.removeEventListener("keydown", handler);
  }, [activeQuestion, backgroundThread, canTypeAnswer, isCollapsed, responseDisabled]);

  if (!activeQuestion) {
    return null;
  }

  const promptDirection = markdownProseDirection(
    prompt.questions
      .flatMap((question) => [
        question.header,
        question.question,
        ...question.options.flatMap((option) => [option.label, option.description ?? ""]),
      ])
      .join(" "),
  );
  const questionTextAlign = promptDirection === "rtl" ? "text-right" : "text-left";

  return (
    <Collapsible
      dir={promptDirection}
      open={!isCollapsed}
      onOpenChange={(open) => {
        setCollapsedQuestionId(open ? null : activeQuestion.id);
      }}
      onKeyDown={(event) => {
        if (
          !canSkip ||
          isCollapsed ||
          event.key !== "Escape" ||
          event.defaultPrevented ||
          event.nativeEvent.isComposing ||
          event.repeat ||
          event.altKey ||
          event.ctrlKey ||
          event.metaKey ||
          event.shiftKey ||
          (event.target instanceof Element &&
            (!event.currentTarget.contains(event.target) ||
              event.target.closest(
                'input, textarea, select, [contenteditable], [role="dialog"], [role="menu"]',
              )))
        )
          return;
        event.preventDefault();
        event.stopPropagation();
        onDismiss(prompt.requestId);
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
            <div className="space-y-1.5">
              {activeQuestion.options.map((option, index) => {
                const optionValue = option.value ?? option.label;
                const isSelected = draftSelectedOptions?.[index] === true;
                const className = cn(
                  questionTextAlign,
                  "flex w-full items-center gap-2.5 rounded-xl border px-3 py-2.5 outline-none transition-colors focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
                  isSelected
                    ? "border-primary/45 bg-primary/10 text-foreground"
                    : "border-border/70 bg-background/50 text-foreground hover:bg-muted",
                  (disabled || isResponding) && "opacity-50 cursor-not-allowed",
                  !disabled && !isResponding && "cursor-pointer",
                );
                const content = (
                  <>
                    <div className="min-w-0 flex-1 flex flex-col gap-0.5">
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
                      {index < 9 && <Kbd variant="outline">{index + 1}</Kbd>}
                    </span>
                  </>
                );
                // Previews may contain links, so they sit outside the option button.
                return (
                  <div key={`${activeQuestion.id}:${optionValue}`}>
                    <button
                      type="button"
                      aria-pressed={isSelected}
                      disabled={responseDisabled}
                      onClick={() => {
                        handleOptionSelection(activeQuestion.id, optionValue);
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
                <button
                  type="button"
                  disabled={responseDisabled}
                  onClick={onFocusCustomAnswer}
                  className="flex min-h-10 w-full items-center justify-between gap-2 rounded-xl border border-border/70 bg-background/50 px-3 py-2 text-start text-sm text-muted-foreground hover:bg-muted hover:text-foreground focus-visible:outline-ring disabled:opacity-50"
                >
                  {gt("Type your own answer")}
                  {customAnswerShortcut && (
                    <span className="ms-auto hidden items-center gap-1 text-xs sm:inline-flex">
                      <Kbd variant="outline">{customAnswerShortcut}</Kbd>
                      {gt("Submit")}
                    </span>
                  )}
                  {activeQuestion.options.length < 9 && (
                    <Kbd variant="outline">{activeQuestion.options.length + 1}</Kbd>
                  )}
                </button>
              )}
            </div>
            {!responseDisabled && (activeQuestion.options.length > 0 || canSkip) && (
              <footer className="mt-2.5 flex min-h-7 flex-wrap items-center justify-between gap-2 text-muted-foreground">
                <div className="flex flex-wrap items-center gap-2">
                  {activeQuestion.options.length > 0 && (
                    <span className="inline-flex items-center gap-1">
                      <Kbd variant="outline">1</Kbd>
                      {activeQuestion.options.length > 1 && (
                        <>
                          <span aria-hidden>–</span>
                          <Kbd variant="outline">{Math.min(9, activeQuestion.options.length)}</Kbd>
                        </>
                      )}
                      {gt("Select an option")}
                    </span>
                  )}
                  {canSkip && (
                    <span>
                      <Kbd variant="outline">Esc</Kbd> {gt("Skip question")}
                    </span>
                  )}
                </div>
                {canSkip && (
                  <Button
                    type="button"
                    size="xs"
                    variant="outline"
                    data-pending-user-input-dismiss
                    onClick={() => onDismiss(prompt.requestId)}
                  >
                    {gt("Skip question")}
                  </Button>
                )}
              </footer>
            )}
          </ComposerBanner.Body>
        </ComposerBanner.Scroll>
      </CollapsiblePanel>
    </Collapsible>
  );
});
