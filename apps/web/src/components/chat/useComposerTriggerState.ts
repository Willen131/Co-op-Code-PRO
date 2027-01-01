import { useRef, useState } from "react";

import {
  continueComposerTrigger,
  resolveActiveComposerTriggerFromCaret,
  type ComposerTrigger,
} from "../../composer-logic";

const isSameTrigger = (a: ComposerTrigger | null, b: ComposerTrigger | null) =>
  a !== null && b !== null && a.kind === b.kind && a.rangeStart === b.rangeStart;

/** Edits open suggestions unless Escape dismissed the trigger; caret moves only keep or close an active menu. */
export function useComposerTriggerState(initialTrigger: () => ComposerTrigger | null) {
  const [trigger, setActiveTrigger] = useState(initialTrigger);
  // Key handlers read this before React commits the state.
  const activeTriggerRef = useRef(trigger);
  const dismissedTriggerRef = useRef<ComposerTrigger | null>(null);
  const lastCaretRef = useRef<{ readonly text: string; readonly cursor: number } | null>(null);

  const activate = (next: ComposerTrigger | null) => {
    activeTriggerRef.current = next;
    setActiveTrigger(next);
  };

  const resolveCandidate = (candidate: ComposerTrigger | null) =>
    isSameTrigger(dismissedTriggerRef.current, candidate) ? null : candidate;

  const applyEditCandidate = (candidate: ComposerTrigger | null) => {
    const resolved = resolveCandidate(candidate);
    if (candidate === null || resolved !== null) {
      dismissedTriggerRef.current = null;
    }
    activate(resolved);
  };

  const setTrigger = (candidate: ComposerTrigger | null) => {
    lastCaretRef.current = null;
    applyEditCandidate(candidate);
  };

  /** After a text edit in the editor, keeping an active `@` search open across spaces. */
  const editTrigger = (text: string, cursor: number, suppressed: boolean) => {
    const active = activeTriggerRef.current;
    const previous = lastCaretRef.current;
    lastCaretRef.current = { text, cursor };
    applyEditCandidate(
      suppressed
        ? null
        : continueComposerTrigger({
            previous:
              previous !== null
                ? { ...previous, trigger: active }
                : active !== null
                  ? { text: null, cursor: active.rangeEnd, trigger: active }
                  : null,
            text,
            cursor,
          }),
    );
  };

  /** After the caret moved without an edit; never opens a new menu on caret traversal. */
  const followCaret = (text: string, cursor: number, suppressed: boolean) => {
    lastCaretRef.current = { text, cursor };
    const candidate = suppressed
      ? null
      : resolveActiveComposerTriggerFromCaret(activeTriggerRef.current, text, cursor);
    if (!isSameTrigger(dismissedTriggerRef.current, candidate)) {
      dismissedTriggerRef.current = null;
    }
    activate(candidate);
  };

  /** Resolves an active trigger at `(text, cursor)` or checks a pre-computed candidate against dismissal. */
  const resolveTrigger = (
    textOrCandidate: string | ComposerTrigger | null,
    cursor?: number,
  ): ComposerTrigger | null => {
    if (typeof textOrCandidate === "string" && typeof cursor === "number") {
      return resolveActiveComposerTriggerFromCaret(
        activeTriggerRef.current,
        textOrCandidate,
        cursor,
      );
    }
    return resolveCandidate(typeof textOrCandidate === "string" ? null : textOrCandidate);
  };

  /** Replaces the open trigger once its results settled, unless an edit came first. */
  const settleTrigger = (from: ComposerTrigger | null, to: ComposerTrigger | null) => {
    if (activeTriggerRef.current === from) activate(to);
  };

  const dismissTrigger = (candidate: ComposerTrigger | null) => {
    dismissedTriggerRef.current = candidate;
    activate(null);
  };

  const resetTrigger = (candidate: ComposerTrigger | null) => {
    lastCaretRef.current = null;
    dismissedTriggerRef.current = null;
    activate(candidate);
  };

  return {
    trigger,
    setTrigger,
    editTrigger,
    followCaret,
    resolveTrigger,
    settleTrigger,
    dismissTrigger,
    resetTrigger,
  };
}
