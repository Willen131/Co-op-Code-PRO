import { describe, expect, it, vi } from "vite-plus/test";
import { DraftId } from "../../composerDraftStore";
import type { ComposerCommandItem } from "./ComposerCommandMenu";
import { composerCommandKeyHandler, isImeComposing } from "./composerCommandKey";

const menuItem: ComposerCommandItem = {
  id: "cmd:clear",
  type: "slash-command",
  command: "clear",
  label: "/clear",
  description: "Clear",
};

function keyEvent(
  key: string,
  overrides: { isComposing?: boolean; keyCode?: number; shiftKey?: boolean } = {},
): KeyboardEvent {
  return {
    key,
    isComposing: overrides.isComposing ?? false,
    keyCode: overrides.keyCode ?? 0,
    shiftKey: overrides.shiftKey ?? false,
    altKey: false,
    metaKey: false,
    ctrlKey: false,
    repeat: false,
    target: null,
  } as unknown as KeyboardEvent;
}

function createHarness() {
  const nudgeComposerMenuHighlight = vi.fn();
  const onSelectComposerItem = vi.fn();
  const dismissComposerTrigger = vi.fn();
  const dismissPromptSuggestion = vi.fn();
  const applyPromptReplacement = vi.fn(() => true);
  const submitComposer = vi.fn();
  const composerMenuOpenRef = { current: true };
  const handler = composerCommandKeyHandler({
    keybindings: [],
    getShortcutContext: () => ({
      terminalFocus: false,
      terminalOpen: false,
      previewFocus: false,
      previewOpen: false,
      isWeb: true,
      isDesktop: false,
      editableFocus: true,
    }),
    sendShortcut: "enter",
    routeKind: "server",
    phase: "ready",
    canSteer: false,
    followUpBehavior: "queue",
    isSoftwareKeyboardOpen: false,
    isLiteralPendingAnswer: false,
    pendingUserInputs: [],
    promptHistoryEntries: [],
    promptHistoryPositionRef: { current: null },
    composerDraftTarget: DraftId.make("draft-1"),
    promptRef: { current: "" },
    composerImagesRef: { current: [] },
    composerFilesRef: { current: [] },
    composerTerminalContextsRef: { current: [] },
    composerPreviewAnnotations: [],
    composerReviewComments: [],
    composerEditorRef: { current: null },
    composerMenuOpenRef,
    composerMenuItemsRef: { current: [menuItem] },
    activeComposerMenuItemRef: { current: menuItem },
    setComposerDraftPrompt: vi.fn(),
    setComposerDraftThreadContexts: vi.fn(),
    setComposerDraftEnvironmentContexts: vi.fn(),
    setComposerCursor: vi.fn(),
    setComposerTrigger: vi.fn(),
    setComposerHighlightedItemId: vi.fn(),
    dismissComposerTrigger,
    nudgeComposerMenuHighlight,
    onSelectComposerItem,
    resolveActiveComposerTrigger: () => ({ trigger: null }),
    readComposerSnapshot: () => ({ value: "" }),
    applyPromptReplacement,
    submitComposer,
    promptSuggestion: "suggested prompt",
    dismissPromptSuggestion,
  });
  return {
    handler,
    nudgeComposerMenuHighlight,
    onSelectComposerItem,
    dismissComposerTrigger,
    dismissPromptSuggestion,
    applyPromptReplacement,
    submitComposer,
  };
}

describe("isImeComposing", () => {
  it("detects composition via isComposing, keyCode 229, or ProseMirror view state", () => {
    expect(isImeComposing({ isComposing: false, keyCode: 13 }, false)).toBe(false);
    expect(isImeComposing({ isComposing: true, keyCode: 13 }, false)).toBe(true);
    expect(isImeComposing({ isComposing: false, keyCode: 229 }, false)).toBe(true);
    expect(isImeComposing({ isComposing: false, keyCode: 13 }, true)).toBe(true);
  });
});

describe("composerCommandKeyHandler IME guards", () => {
  it.each(["ArrowDown", "ArrowUp", "Enter", "Tab", "Escape"])(
    "does not hijack active menu %s while IME is composing",
    (key) => {
      const harness = createHarness();
      expect(harness.handler(key, keyEvent(key, { isComposing: true }))).toBe(false);
      expect(harness.handler(key, keyEvent(key, { keyCode: 229 }))).toBe(false);
      expect(harness.nudgeComposerMenuHighlight).not.toHaveBeenCalled();
      expect(harness.onSelectComposerItem).not.toHaveBeenCalled();
      expect(harness.dismissComposerTrigger).not.toHaveBeenCalled();
      expect(harness.submitComposer).not.toHaveBeenCalled();
    },
  );

  it("handles active menu navigation and selection once IME composition ends", () => {
    const harness = createHarness();
    expect(harness.handler("ArrowDown", keyEvent("ArrowDown"))).toBe(true);
    expect(harness.nudgeComposerMenuHighlight).toHaveBeenCalledWith("ArrowDown");
    expect(harness.handler("Enter", keyEvent("Enter"))).toBe(true);
    expect(harness.onSelectComposerItem).toHaveBeenCalledWith(menuItem);
  });
});
