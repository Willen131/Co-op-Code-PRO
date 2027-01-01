export interface ImeKeyboardEventLike {
  readonly key?: string;
  readonly isComposing?: boolean;
  readonly keyCode?: number;
  readonly nativeEvent?: {
    readonly isComposing?: boolean;
    readonly keyCode?: number;
  };
  readonly preventDefault?: () => void;
}

/**
 * Returns true when a key event is part of an active IME composition.
 * Checks both `isComposing` and legacy `keyCode === 229` reported by CJK IMEs
 * when confirming a candidate with Enter or cancelling with Escape.
 */
export function isImeComposingKeyEvent(event: ImeKeyboardEventLike): boolean {
  return (
    event.isComposing === true ||
    event.nativeEvent?.isComposing === true ||
    event.keyCode === 229 ||
    event.nativeEvent?.keyCode === 229
  );
}

/**
 * Returns true when Enter is pressed during an active IME composition.
 */
export function isImeEnterKeyEvent(event: ImeKeyboardEventLike): boolean {
  return event.key === "Enter" && isImeComposingKeyEvent(event);
}

/**
 * Guards an input inside a `<form>` during IME composition.
 * Calls `preventDefault()` on composing Enter so a trusted Enter cannot trigger
 * implicit form submission, and returns `true` when callers should ignore the event.
 */
export function guardImeFormEnter(event: ImeKeyboardEventLike): boolean {
  if (!isImeComposingKeyEvent(event)) return false;
  if (event.key === "Enter") event.preventDefault?.();
  return true;
}
