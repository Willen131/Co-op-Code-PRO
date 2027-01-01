import { describe, expect, it, vi } from "vite-plus/test";

import { guardImeFormEnter, isImeComposingKeyEvent, isImeEnterKeyEvent } from "./ime-enter-guard";

describe("ime-enter-guard", () => {
  it("detects composition via isComposing or keyCode 229 on both DOM and React events", () => {
    expect(isImeComposingKeyEvent({ isComposing: false, keyCode: 13 })).toBe(false);
    expect(isImeComposingKeyEvent({ isComposing: true, keyCode: 13 })).toBe(true);
    expect(isImeComposingKeyEvent({ isComposing: false, keyCode: 229 })).toBe(true);
    expect(
      isImeComposingKeyEvent({
        keyCode: 13,
        nativeEvent: { isComposing: true, keyCode: 13 },
      }),
    ).toBe(true);
    expect(
      isImeComposingKeyEvent({
        keyCode: 13,
        nativeEvent: { isComposing: false, keyCode: 229 },
      }),
    ).toBe(true);
  });

  it("matches composing Enter keys only when key is Enter", () => {
    expect(isImeEnterKeyEvent({ key: "Enter", isComposing: false, keyCode: 13 })).toBe(false);
    expect(isImeEnterKeyEvent({ key: "Enter", isComposing: true, keyCode: 13 })).toBe(true);
    expect(isImeEnterKeyEvent({ key: "Enter", isComposing: false, keyCode: 229 })).toBe(true);
    expect(isImeEnterKeyEvent({ key: "Escape", isComposing: true, keyCode: 229 })).toBe(false);
  });

  it("prevents implicit form submission only on composing Enter", () => {
    const plainPrevent = vi.fn();
    expect(
      guardImeFormEnter({
        key: "Enter",
        isComposing: false,
        keyCode: 13,
        preventDefault: plainPrevent,
      }),
    ).toBe(false);
    expect(plainPrevent).not.toHaveBeenCalled();

    const composingEnterPrevent = vi.fn();
    expect(
      guardImeFormEnter({
        key: "Enter",
        nativeEvent: { isComposing: true, keyCode: 13 },
        preventDefault: composingEnterPrevent,
      }),
    ).toBe(true);
    expect(composingEnterPrevent).toHaveBeenCalledOnce();

    const keyCode229EnterPrevent = vi.fn();
    expect(
      guardImeFormEnter({
        key: "Enter",
        keyCode: 229,
        preventDefault: keyCode229EnterPrevent,
      }),
    ).toBe(true);
    expect(keyCode229EnterPrevent).toHaveBeenCalledOnce();

    const composingEscapePrevent = vi.fn();
    expect(
      guardImeFormEnter({
        key: "Escape",
        isComposing: true,
        keyCode: 229,
        preventDefault: composingEscapePrevent,
      }),
    ).toBe(true);
    expect(composingEscapePrevent).not.toHaveBeenCalled();
  });
});
