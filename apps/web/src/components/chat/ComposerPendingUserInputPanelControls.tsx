import { isPendingUserInputCustomAnswerValid } from "@coop-code/client-runtime/state/pending-user-input";
import type { ClientSettings } from "@coop-code/contracts/settings";
import { useGT } from "gt-react";
import { PencilIcon } from "lucide-react";
import { useEffect, type RefObject } from "react";
import { composerRequiresModifier } from "../../composer-logic";
import { isCommandPaletteOpen } from "../../commandPaletteBus";
import { getTerminalFocusOwner } from "../../lib/terminalFocus";
import { cn, isMacPlatform } from "../../lib/utils";
import type { PendingUserInput } from "../../session-logic";
import { Button } from "../ui/button";
import { Kbd } from "../ui/kbd";
import { TYPE_TO_FOCUS_FLOATING_LAYER_SELECTOR } from "./composerFocusRedirect";

type Question = PendingUserInput["questions"][number];

export function InlineAnswer({
  inputRef,
  disabled,
  autoFocus,
  highlighted,
  shortcut,
  question,
  value,
  sendShortcut,
  onChange,
  onFocus,
  onActivate,
  onAdvance,
  isComposing,
}: {
  inputRef: RefObject<HTMLTextAreaElement | null>;
  disabled: boolean;
  autoFocus: boolean;
  highlighted: boolean;
  shortcut: string | null;
  question: Question;
  value: string;
  sendShortcut: ClientSettings["sendShortcut"] | undefined;
  onChange: ((id: string, value: string) => void) | undefined;
  onFocus: () => void;
  onActivate: () => void;
  onAdvance: () => void;
  isComposing: (event: KeyboardEvent) => boolean;
}) {
  const gt = useGT();
  const requiresModifier = composerRequiresModifier(sendShortcut, value);
  const validAnswer = isPendingUserInputCustomAnswerValid(question, value);
  const label = gt("Type your own answer");
  const autoFocusQuestionId = autoFocus ? question.id : null;
  useEffect(() => {
    const input = inputRef.current;
    if (!autoFocusQuestionId || disabled || !input) return;
    const doc = input.ownerDocument;
    if (
      doc.hidden ||
      isCommandPaletteOpen() ||
      getTerminalFocusOwner() !== null ||
      doc.querySelector(TYPE_TO_FOCUS_FLOATING_LAYER_SELECTOR) !== null
    )
      return;
    input.focus({ preventScroll: true });
  }, [autoFocusQuestionId, disabled, inputRef]);

  return (
    <div
      className={cn(
        "flex min-h-10 w-full items-start gap-2 rounded-xl border text-sm transition-colors focus-within:ring-2 focus-within:ring-inset focus-within:ring-ring",
        highlighted
          ? "border-primary/45 bg-primary/10"
          : "border-border/70 bg-background/50 hover:bg-muted",
        disabled && "opacity-50",
      )}
    >
      <button
        type="button"
        aria-label={label}
        aria-pressed={highlighted}
        data-custom-answer-active={highlighted ? "true" : undefined}
        disabled={disabled}
        onClick={onActivate}
        className={cn(
          "flex min-h-10 items-center gap-2 rounded-xl px-3 py-2 text-start text-muted-foreground hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
          !onChange && "w-full",
          !disabled && "cursor-pointer",
        )}
      >
        <PencilIcon
          aria-hidden
          data-custom-answer-icon="true"
          className={cn("size-3.5 shrink-0 transition-colors", highlighted && "text-primary")}
        />
        {!onChange && <span className="flex-1 truncate">{label}</span>}
        {shortcut && <Kbd variant="outline">{shortcut}</Kbd>}
      </button>
      {onChange && (
        <textarea
          key={question.id}
          ref={inputRef}
          data-pending-user-input-custom
          aria-label={label}
          aria-invalid={!validAnswer || undefined}
          dir="auto"
          className="min-h-10 max-h-36 min-w-0 flex-1 resize-none bg-transparent py-2.5 pe-3 leading-5 outline-none placeholder:text-muted-foreground [field-sizing:content]"
          rows={1}
          value={value}
          disabled={disabled}
          placeholder={label}
          onFocus={onFocus}
          onChange={(event) => onChange(question.id, event.currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.stopPropagation();
              return;
            }
            if (event.key !== "Enter" || event.defaultPrevented) return;
            event.stopPropagation();
            if (isComposing(event.nativeEvent) || event.shiftKey || event.altKey) return;
            if (requiresModifier && !event.metaKey && !event.ctrlKey) return;
            event.preventDefault();
            if (!event.repeat) onAdvance();
          }}
        />
      )}
      {onChange && (
        <span className="hidden shrink-0 pe-3 pt-2.5 sm:inline-flex">
          <Kbd variant="outline">
            {requiresModifier
              ? isMacPlatform(navigator.platform)
                ? "⌘ Enter"
                : "Ctrl+Enter"
              : "Enter"}
          </Kbd>
        </span>
      )}
    </div>
  );
}

export function AnswerHints({ question }: { question: Question }) {
  const gt = useGT();
  const { minSelections: min, maxSelections: max, maxCustomLength: limit } = question;
  const hints: string[] = [];
  if (question.allowCustomAnswer === false) {
    hints.push(gt("Choose only from the listed options."));
  } else {
    if (question.multiSelect && (question.options.length === 0 || question.customValuesByLine)) {
      hints.push(gt("Enter one answer per line."));
    } else if (question.allowCustomAnswerWithOptions === false) {
      hints.push(gt("Choose from the list or write your own answer."));
    }
    if (question.requireOption) hints.push(gt("Select at least one listed option."));
    const { minCustomLength, customType, minimum, maximum } = question;
    if (minCustomLength !== undefined && minCustomLength > 0) {
      hints.push(gt("Minimum length {minCustomLength}", { minCustomLength }));
    }
    if (limit !== undefined) hints.push(gt("Character limit {limit}", { limit }));
    if (customType) {
      hints.push(customType === "integer" ? gt("Enter an integer.") : gt("Enter a number."));
      if (minimum !== undefined) hints.push(gt("Minimum value {minimum}", { minimum }));
      if (maximum !== undefined) hints.push(gt("Maximum value {maximum}", { maximum }));
    }
  }
  if (min !== undefined && max !== undefined) {
    hints.push(gt("Selection range {min}–{max}", { min, max }));
  } else if (min !== undefined) {
    hints.push(gt("Minimum selections {min}", { min }));
  } else if (max !== undefined) {
    hints.push(gt("Maximum selections {max}", { max }));
  }
  if (hints.length === 0) return null;
  return <p className="mt-2 text-xs text-muted-foreground">{hints.join(" · ")}</p>;
}

export function AnswerActions({
  optionsCount,
  shortcutPrefix,
  canAdvance,
  last,
  onPrevious,
  onAdvance,
  onDismiss,
}: {
  optionsCount: number;
  shortcutPrefix: string;
  canAdvance: boolean;
  last: boolean;
  onPrevious: (() => void) | undefined;
  onAdvance: (() => void) | undefined;
  onDismiss: (() => void) | undefined;
}) {
  const gt = useGT();
  return (
    <footer className="mt-2.5 flex min-h-7 flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
      {optionsCount > 0 && (
        <span className="inline-flex items-center gap-1">
          <Kbd variant="outline">{shortcutPrefix}1</Kbd>
          {optionsCount > 1 && (
            <>
              <span aria-hidden>–</span>
              <Kbd variant="outline">{Math.min(9, optionsCount)}</Kbd>
            </>
          )}
          {gt("Select an option")}
        </span>
      )}
      <div className="ms-auto flex flex-wrap items-center gap-2">
        {onDismiss && (
          <Button
            size="xs"
            variant="ghost-muted"
            data-pending-user-input-dismiss
            onClick={onDismiss}
          >
            {!shortcutPrefix && (
              <Kbd aria-hidden variant="outline">
                Esc
              </Kbd>
            )}
            {gt("Skip question")}
          </Button>
        )}
        {onPrevious && (
          <Button
            size="compact"
            variant="outline"
            data-pending-user-input-previous
            onClick={onPrevious}
          >
            {gt("Previous")}
          </Button>
        )}
        {onAdvance && (
          <Button
            size="compact"
            data-pending-user-input-advance
            disabled={!canAdvance}
            onClick={onAdvance}
          >
            {last ? gt("Submit") : gt("Next")}
          </Button>
        )}
      </div>
    </footer>
  );
}
