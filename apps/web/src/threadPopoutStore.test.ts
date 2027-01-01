import { scopeThreadRef } from "@coop-code/client-runtime/environment";
import type { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import { isElementOfAnyWindow } from "./lib/ownerWindow";
import {
  closeAllThreadPopouts,
  closeThreadPopout,
  focusedClipboard,
  isThreadPopoutFocused,
  isThreadPoppedOut,
  openThreadPopout,
  revealThreadPopout,
  useThreadPopoutStore,
} from "./threadPopoutStore";

const threadRef = scopeThreadRef("env-1" as EnvironmentId, "thread-1" as ThreadId);

function createFakePopoutWindow(focused: boolean) {
  const listeners = new Map<string, Array<() => void>>();
  const headChildren: Array<unknown> = [];
  const bodyChildren: Array<unknown> = [];
  const rootAttrs = new Map<string, string>();
  const clipboard = { writeText: vi.fn() } as unknown as Clipboard;
  const focus = vi.fn();
  const close = vi.fn();

  const childDoc = {
    defaultView: null,
    head: {
      appendChild: (node: unknown) => {
        headChildren.push(node);
        return node;
      },
      querySelectorAll: () => [],
    },
    body: {
      appendChild: (node: unknown) => {
        bodyChildren.push(node);
        return node;
      },
    },
    documentElement: {
      getAttributeNames: () => [...rootAttrs.keys()],
      setAttribute: (name: string, value: string) => rootAttrs.set(name, value),
      removeAttribute: (name: string) => rootAttrs.delete(name),
    },
    importNode: (node: unknown) => node,
    hasFocus: () => focused,
  };

  const childWindow = {
    closed: false,
    document: childDoc,
    navigator: { clipboard },
    focus,
    close,
    addEventListener: (type: string, listener: () => void) => {
      const list = listeners.get(type) ?? [];
      list.push(listener);
      listeners.set(type, list);
    },
  } as unknown as Window;

  return {
    childWindow,
    clipboard,
    focus,
    close,
    headChildren,
    bodyChildren,
    rootAttrs,
    emitPageHide: () => {
      for (const listener of listeners.get("pagehide") ?? []) listener();
    },
  };
}

describe("ownerWindow & threadPopoutStore", () => {
  afterEach(() => {
    closeAllThreadPopouts();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("recognizes element nodes from any window via nodeType", () => {
    vi.stubGlobal("Node", { ELEMENT_NODE: 1 });
    expect(isElementOfAnyWindow(null)).toBe(false);
    expect(isElementOfAnyWindow({ nodeType: 3 } as unknown as EventTarget)).toBe(false);
    expect(isElementOfAnyWindow({ nodeType: 1 } as unknown as EventTarget)).toBe(true);
  });

  it("opens, focuses, routes clipboard to, and closes a thread popout", async () => {
    const fakeChild = createFakePopoutWindow(true);
    const disconnect = vi.fn();
    vi.stubGlobal(
      "MutationObserver",
      class {
        observe = vi.fn();
        disconnect = disconnect;
      },
    );
    const mainClipboard = { writeText: vi.fn() } as unknown as Clipboard;
    vi.stubGlobal("navigator", { clipboard: mainClipboard });
    vi.stubGlobal("document", {
      head: { querySelectorAll: () => [] },
      documentElement: {
        getAttributeNames: () => ["class"],
        hasAttribute: (name: string) => name === "class",
        getAttribute: (name: string) => (name === "class" ? "dark" : null),
      },
      adoptedStyleSheets: [],
      createElement: (tag: string) => ({ tag }),
      createElementNS: vi.fn(),
      createTextNode: vi.fn(),
      createComment: vi.fn(),
      createDocumentFragment: vi.fn(),
    });
    vi.stubGlobal("window", {
      open: vi.fn(() => fakeChild.childWindow),
    });

    await openThreadPopout(threadRef);
    expect(isThreadPoppedOut(threadRef)).toBe(true);
    expect(isThreadPopoutFocused(threadRef)).toBe(true);
    expect(focusedClipboard()).toBe(fakeChild.clipboard);
    expect(fakeChild.rootAttrs.get("class")).toBe("dark");
    expect(useThreadPopoutStore.getState().popouts).toHaveLength(1);

    expect(revealThreadPopout(threadRef)).toBe(true);
    expect(fakeChild.focus).toHaveBeenCalledTimes(1);

    closeThreadPopout(threadRef);
    expect(isThreadPoppedOut(threadRef)).toBe(false);
    expect(focusedClipboard()).toBe(mainClipboard);
    expect(disconnect).toHaveBeenCalledTimes(2);
    expect(fakeChild.close).toHaveBeenCalledTimes(1);
  });
});
