import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import {
  dismissContextMenu,
  isContextMenuOpen,
  showContextMenuFallback,
} from "./contextMenuFallback";

type FakeListener = (event: FakeDomEvent) => void;

class FakeDomEvent {
  defaultPrevented = false;
  target: unknown;

  constructor(
    readonly type: string,
    init: Record<string, unknown> = {},
  ) {
    Object.assign(this, init);
  }

  preventDefault() {
    this.defaultPrevented = true;
  }

  stopPropagation() {}

  stopImmediatePropagation() {}
}

class FakeElement {
  children: FakeElement[] = [];
  parent: FakeElement | null = null;
  style: Record<string, string> & { cssText?: string } = {};
  dataset: Record<string, string> = {};
  attributes = new Map<string, string>();
  className = "";
  disabled = false;
  focused = false;
  type = "";
  private textValue = "";
  private readonly listeners = new Map<string, FakeListener[]>();

  constructor(readonly tagName: string) {}

  get isConnected() {
    let current: FakeElement | null = this;
    while (current?.parent) {
      current = current.parent;
    }
    return current?.tagName === "body";
  }

  appendChild(child: FakeElement) {
    child.parent = this;
    this.children.push(child);
    return child;
  }

  remove() {
    if (!this.parent) {
      return;
    }
    const index = this.parent.children.indexOf(this);
    if (index >= 0) {
      this.parent.children.splice(index, 1);
    }
    this.parent = null;
  }

  addEventListener(type: string, listener: FakeListener) {
    const existing = this.listeners.get(type) ?? [];
    existing.push(listener);
    this.listeners.set(type, existing);
  }

  setAttribute(name: string, value: string) {
    this.attributes.set(name, value);
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }

  matches(_selector: string): boolean {
    return false;
  }

  dispatchEvent(event: FakeDomEvent) {
    for (const listener of this.listeners.get(event.type) ?? []) {
      listener(event);
    }
    return true;
  }

  focus() {
    const fakeDocument = document as unknown as FakeDocument;
    if (fakeDocument.activeElement === this) {
      return;
    }
    fakeDocument.activeElement?.blur();
    fakeDocument.activeElement = this;
    this.focused = true;
    this.dispatchEvent(new FakeDomEvent("focus"));
  }

  blur() {
    const fakeDocument = document as unknown as FakeDocument;
    if (fakeDocument.activeElement === this) {
      fakeDocument.activeElement = null;
    }
    this.focused = false;
    this.dispatchEvent(new FakeDomEvent("blur"));
  }

  set textContent(value: string) {
    this.textValue = value;
  }

  get textContent() {
    return `${this.textValue}${this.children.map((child) => child.textContent).join("")}`;
  }

  querySelectorAll(tagName: string): FakeElement[] {
    const matches: FakeElement[] = [];
    if (this.tagName === tagName) {
      matches.push(this);
    }
    for (const child of this.children) {
      matches.push(...child.querySelectorAll(tagName));
    }
    return matches;
  }

  rectOverride: {
    left: number;
    top: number;
    width: number;
    height: number;
    right: number;
    bottom: number;
  } | null = null;

  getBoundingClientRect() {
    if (this.rectOverride) {
      return this.rectOverride;
    }
    const left = Number.parseInt(this.style.left ?? "0", 10) || 0;
    const top = Number.parseInt(this.style.top ?? "0", 10) || 0;
    const width = this.tagName === "div" ? 180 : 140;
    const height = this.tagName === "div" ? 120 : 28;
    return {
      left,
      top,
      width,
      height,
      right: left + width,
      bottom: top + height,
    };
  }
}

class FakeBody extends FakeElement {
  private html = "";

  constructor() {
    super("body");
  }

  set innerHTML(value: string) {
    this.html = value;
    this.children = [];
  }

  get innerHTML() {
    return this.html;
  }
}

class FakeDocument {
  body = new FakeBody();
  activeElement: FakeElement | null = null;
  private readonly listeners = new Map<string, FakeListener[]>();

  createElement(tagName: string) {
    return new FakeElement(tagName);
  }

  createElementNS(_ns: string, tagName: string) {
    return new FakeElement(tagName);
  }

  dispatchEvent(event: FakeDomEvent) {
    const listeners = this.listeners.get(event.type);
    if (!listeners) {
      return true;
    }
    for (const listener of listeners.slice()) {
      listener(event);
    }
    return !event.defaultPrevented;
  }

  addEventListener(type: string, listener: FakeListener) {
    const existing = this.listeners.get(type) ?? [];
    existing.push(listener);
    this.listeners.set(type, existing);
  }

  removeEventListener(type: string, listener: FakeListener) {
    const existing = this.listeners.get(type);
    if (!existing) {
      return;
    }
    const index = existing.indexOf(listener);
    if (index >= 0) {
      existing.splice(index, 1);
    }
  }

  querySelectorAll(tagName: string) {
    return this.body.querySelectorAll(tagName);
  }
}

function findButton(label: string): FakeElement | undefined {
  return (document as unknown as FakeDocument)
    .querySelectorAll("button")
    .find((button) => button.textContent.includes(label));
}

beforeEach(() => {
  vi.stubGlobal("document", new FakeDocument());
  vi.stubGlobal("HTMLElement", FakeElement);
  vi.stubGlobal("window", {
    innerWidth: 1280,
    innerHeight: 800,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
  vi.stubGlobal("requestAnimationFrame", (callback: (time: number) => void) => {
    callback(0);
    return 0;
  });
  vi.stubGlobal(
    "MouseEvent",
    class extends FakeDomEvent {
      constructor(type: string, init: Record<string, unknown> = {}) {
        super(type, init);
      }
    },
  );
  vi.stubGlobal(
    "KeyboardEvent",
    class extends FakeDomEvent {
      constructor(type: string, init: Record<string, unknown> = {}) {
        super(type, init);
      }
    },
  );
});

afterEach(() => {
  dismissContextMenu(false);
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("showContextMenuFallback", () => {
  it("ignores a click from the gesture that opened the menu", async () => {
    let enablePointerSelection: ((time: number) => void) | undefined;
    vi.stubGlobal("requestAnimationFrame", (callback: (time: number) => void) => {
      enablePointerSelection = callback;
      return 0;
    });

    const selectionPromise = showContextMenuFallback([{ id: "rename", label: "Rename" }]);
    const renameButton = findButton("Rename");

    renameButton?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    enablePointerSelection?.(0);
    renameButton?.dispatchEvent(new MouseEvent("click", { bubbles: true }));

    await expect(selectionPromise).resolves.toBe("rename");
  });

  it.each([
    // Flips left of the parent menu instead of being clamped over it.
    { innerWidth: 400, triggerLeft: 200, submenuLeft: 16 },
    // Neither side fits; the right has more room, so it stays there, clamped.
    { innerWidth: 300, triggerLeft: 4, submenuLeft: 116 },
  ])(
    "places an overflowing submenu on the side with more room ($innerWidth)",
    ({ innerWidth, triggerLeft, submenuLeft }) => {
      vi.stubGlobal("window", { ...window, innerWidth });

      void showContextMenuFallback(
        [
          {
            id: "group",
            label: "Group with",
            children: [{ id: "terminal-1", label: "Terminal 1" }],
          },
        ],
        { x: triggerLeft, y: 0 },
      );
      const trigger = findButton("Group with")!;
      trigger.style.left = `${triggerLeft}px`;
      trigger.dispatchEvent(new MouseEvent("click", { bubbles: true }));

      const submenu = findButton("Terminal 1")!.parent!.parent!;
      expect(submenu.getBoundingClientRect().left).toBe(submenuLeft);
    },
  );

  it("shows an item's detail beside its label and reads both to screen readers", () => {
    void showContextMenuFallback([{ id: "snooze:hour", label: "In 1 hour", detail: "3:00 PM" }]);
    const button = findButton("In 1 hour");

    expect(button?.textContent).toBe("In 1 hour3:00 PM");
    expect(button?.attributes.get("aria-label")).toBe("In 1 hour, 3:00 PM");
  });

  it("renders icon-free items with semantic theme tokens and reserves checkmarks for boolean checked items", () => {
    void showContextMenuFallback([
      { id: "rename", label: "Rename", icon: "pencil" },
      { id: "archive", label: "Archive thread", icon: "archive", separatorBefore: true },
      { id: "delete", label: "Delete", icon: "trash", destructive: true },
      { id: "more", label: "More", icon: "clock", children: [{ id: "later", label: "Later" }] },
    ]);

    const menu = (document as unknown as FakeDocument).body.children[0]!;
    expect(menu.attributes.get("role")).toBe("menu");
    expect(menu.className).toBe("animate-popover-in");
    expect(menu.style.cssText).toContain("var(--bg-popover)");
    expect(menu.style.cssText).toContain("var(--border-strong)");
    expect(menu.style.cssText).not.toMatch(/#[0-9a-f]{3,8}/i);

    const rename = findButton("Rename")!;
    const archive = findButton("Archive thread")!;
    const del = findButton("Delete")!;
    const more = findButton("More")!;
    expect(rename.querySelectorAll("svg")).toHaveLength(0);
    expect(archive.querySelectorAll("svg")).toHaveLength(0);
    expect(del.querySelectorAll("svg")).toHaveLength(0);
    expect(del.style.color).toBe("var(--destructive-foreground)");
    del.dispatchEvent(new FakeDomEvent("mouseenter"));
    expect(del.style.background).toBe("color-mix(in srgb, var(--destructive) 14%, transparent)");

    const moreIcons = more.querySelectorAll("svg");
    expect(moreIcons).toHaveLength(1);
    expect(moreIcons[0]?.dataset.contextMenuChevron).toBe("true");

    void showContextMenuFallback([
      { id: "on", label: "Follow settings", checked: true },
      { id: "off", label: "Never", checked: false },
    ]);
    const onButton = findButton("Follow settings")!;
    const offButton = findButton("Never")!;
    expect(onButton.attributes.get("role")).toBe("menuitemradio");
    expect(onButton.attributes.get("aria-checked")).toBe("true");
    expect(onButton.querySelectorAll("svg")[0]?.dataset.contextMenuCheck).toBe("true");
    expect(offButton.attributes.get("aria-checked")).toBe("false");
    expect(offButton.querySelectorAll("svg")).toHaveLength(0);
    expect(offButton.children[0]?.dataset.contextMenuCheckSpacer).toBe("true");
  });

  it("anchors omitted position to previously focused element rect and focuses first enabled item on keyboard open", () => {
    const fakeDoc = document as unknown as FakeDocument;
    const anchor = fakeDoc.createElement("button");
    anchor.rectOverride = { left: 120, top: 200, width: 80, height: 32, right: 200, bottom: 232 };
    fakeDoc.body.appendChild(anchor);
    anchor.focus();

    void showContextMenuFallback(
      [
        { id: "header", label: "Actions", header: true },
        { id: "disabled", label: "Disabled", disabled: true },
        { id: "rename", label: "Rename" },
      ],
      undefined,
      "keyboard",
    );

    const menu = fakeDoc.body.children[1]!;
    expect(menu.style.left).toBe("120px");
    expect(menu.style.top).toBe("232px");
    expect(fakeDoc.activeElement).toBe(findButton("Rename"));

    anchor.rectOverride = { left: 1250, top: 760, width: 60, height: 30, right: 1310, bottom: 790 };
    anchor.focus();
    void showContextMenuFallback([{ id: "rename", label: "Rename" }], undefined, "mouse");
    const clampedMenu = fakeDoc.body.children[1]!;
    expect(clampedMenu.style.left).toBe("1096px");
    expect(clampedMenu.style.top).toBe("676px");
    expect(fakeDoc.activeElement).toBe(clampedMenu);
  });

  it("suppresses default browser context menu on nested right-click inside menuStack", () => {
    const fakeDoc = document as unknown as FakeDocument;
    void showContextMenuFallback([{ id: "rename", label: "Rename" }], { x: 20, y: 20 });
    const rename = findButton("Rename")!;

    const nestedEvent = new FakeDomEvent("contextmenu", { target: rename });
    fakeDoc.dispatchEvent(nestedEvent);

    expect(nestedEvent.defaultPrevented).toBe(true);
    expect(isContextMenuOpen()).toBe(true);
  });

  it("recursively filters empty submenus and strips leading, trailing, and duplicate separators", async () => {
    const fakeDoc = document as unknown as FakeDocument;
    await expect(
      showContextMenuFallback([{ id: "empty", label: "Empty", children: [] }]),
    ).resolves.toBeNull();
    expect(fakeDoc.body.children).toHaveLength(0);

    void showContextMenuFallback([
      { id: "leading-empty", label: "Leading empty", separatorBefore: true, children: [] },
      { id: "rename", label: "Rename", separatorBefore: true },
      {
        id: "nested-empty",
        label: "Nested empty",
        separatorBefore: true,
        children: [{ id: "inner-empty", label: "Inner", children: [] }],
      },
      { id: "archive", label: "Archive thread", separatorBefore: true },
      { id: "delete", label: "Delete", destructive: true },
      { id: "trailing-empty", label: "Trailing empty", separatorBefore: true, children: [] },
    ]);

    const menuList = fakeDoc.body.children[0]!.children[0]!;
    const entries = menuList.children.map((node) =>
      node.attributes.get("role") === "separator" ? "---" : node.textContent,
    );
    expect(entries).toEqual(["Rename", "---", "Archive thread", "Delete"]);
  });

  it("applies 120ms submenu hover-intent delay for diagonal moves and cleans up timers on dismiss", () => {
    vi.useFakeTimers();
    const fakeDoc = document as unknown as FakeDocument;

    void showContextMenuFallback(
      [
        {
          id: "copy",
          label: "Copy",
          children: [{ id: "copy-path", label: "Path" }],
        },
        { id: "rename", label: "Rename" },
      ],
      { x: 10, y: 10 },
    );

    const copyButton = findButton("Copy")!;
    const renameButton = findButton("Rename")!;

    copyButton.dispatchEvent(new FakeDomEvent("mouseenter"));
    vi.advanceTimersByTime(119);
    expect(findButton("Path")).toBeUndefined();
    vi.advanceTimersByTime(1);
    expect(findButton("Path")).toBeDefined();

    // Diagonal sweep across sibling leaf into submenu must not flash-close before 120ms.
    renameButton.dispatchEvent(new FakeDomEvent("mouseenter"));
    vi.advanceTimersByTime(60);
    const submenu = findButton("Path")!.parent!.parent!;
    expect(submenu.isConnected).toBe(true);
    submenu.dispatchEvent(new FakeDomEvent("mouseenter"));
    vi.advanceTimersByTime(200);
    expect(findButton("Path")).toBeDefined();

    // Resting on sibling leaf for 120ms closes the submenu.
    renameButton.dispatchEvent(new FakeDomEvent("mouseenter"));
    vi.advanceTimersByTime(119);
    expect(findButton("Path")).toBeDefined();
    vi.advanceTimersByTime(1);
    expect(findButton("Path")).toBeUndefined();

    // Dismissing clears pending hover-intent timers so no stray submenu mounts later.
    copyButton.dispatchEvent(new FakeDomEvent("mouseenter"));
    dismissContextMenu(false);
    vi.advanceTimersByTime(200);
    expect(fakeDoc.body.children).toHaveLength(0);
  });

  it("flips left to avoid a visible native preview surface and positions submenus synchronously before rAF", () => {
    const fakeDoc = document as unknown as FakeDocument;
    const nativeSurface = fakeDoc.createElement("div");
    nativeSurface.rectOverride = {
      left: 700,
      top: 0,
      width: 580,
      height: 800,
      right: 1280,
      bottom: 800,
    };
    const originalQuerySelectorAll = fakeDoc.querySelectorAll.bind(fakeDoc);
    fakeDoc.querySelectorAll = (selector: string) =>
      selector === '[data-native-surface-visible="true"]'
        ? [nativeSurface]
        : originalQuerySelectorAll(selector);
    vi.stubGlobal("requestAnimationFrame", () => 0);

    void showContextMenuFallback(
      [
        {
          id: "copy",
          label: "Copy",
          children: [{ id: "path", label: "Path" }],
        },
      ],
      { x: 680, y: 40 },
    );

    const rootMenu = fakeDoc.body.children[0]!;
    expect(Number.parseInt(rootMenu.style.left ?? "0", 10)).toBeLessThanOrEqual(520);

    const trigger = findButton("Copy")!;
    trigger.style.left = "660px";
    trigger.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    const submenu = findButton("Path")!.parent!.parent!;
    // Synchronously flipped left of trigger without waiting for rAF.
    expect(submenu.getBoundingClientRect().left).toBe(476);
  });
});
