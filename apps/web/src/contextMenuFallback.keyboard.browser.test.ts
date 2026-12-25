import { expect, it, vi } from "vite-plus/test";
import { createLocalApi } from "./localApi";
import { buildThreadActionMenuItems } from "./components/threadActionMenu.logic";
import { userEvent } from "vite-plus/test/browser";
import {
  dismissContextMenu,
  isContextMenuOpen,
  showContextMenuFallback,
} from "./contextMenuFallback";

const items = [
  { id: "heading", label: "Thread actions", header: true },
  { id: "disabled", label: "Unavailable", disabled: true },
  { id: "rename", label: "Rename" },
  { id: "pin", label: "Pinned", checked: true, separatorBefore: true },
  {
    id: "copy",
    label: "Copy",
    children: [
      { id: "copy-unavailable", label: "Unavailable copy", disabled: true },
      { id: "path", label: "Path" },
      { id: "branch", label: "Branch" },
    ],
  },
];

function setup() {
  const origin = document.createElement("button");
  origin.textContent = "Selected thread";
  document.body.append(origin);
  origin.focus();
  return {
    origin,
    [Symbol.dispose]() {
      dismissContextMenu();
      origin.remove();
    },
  };
}

function press(key: string, shiftKey = false) {
  const event = new KeyboardEvent("keydown", { key, shiftKey, bubbles: true, cancelable: true });
  document.activeElement!.dispatchEvent(event);
  return event;
}

const label = () => document.activeElement?.textContent;

it("uses the thread menu on desktop and dismisses on close or native focus transfer", async () => {
  using _fixture = setup();
  vi.stubGlobal("desktopBridge", {
    getClientPlatform: () => "linux",
    showContextMenu: () => null,
  });
  try {
    const menu = createLocalApi().contextMenu;
    const actions = buildThreadActionMenuItems({
      canOperate: true,
      branch: null,
      projectFilter: null,
      isPinned: false,
      isSettled: false,
      autoSettleEnabled: true,
      isSnoozed: false,
      canSnoozeNow: true,
      isRegeneratingTitle: false,
      isRunning: false,
      supports: {
        settlement: true,
        autoSettleOptOut: true,
        snooze: true,
        pinning: true,
        titleRegeneration: true,
      },
      snoozePresets: [
        { id: "hour", label: "Later", whenLabel: "12:30", snoozedUntil: "2026-12-24T12:30:00Z" },
      ],
    });
    let result: Promise<string | null> | undefined;
    _fixture.origin.oncontextmenu = (event) => {
      event.preventDefault();
      result = menu.show(actions, { x: event.clientX, y: event.clientY });
    };
    for (const id of ["mark-unread", "archive", "delete", "snooze"]) {
      const action = actions.find((item) => item.id === id)!;
      await userEvent.click(_fixture.origin, { button: "right" });
      const row = Array.from(
        document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'),
      ).find((button) => button.textContent === action.label);
      expect(row?.querySelector("svg")).toBeTruthy();
      if (id === "delete") expect(row?.style.color).toContain("destructive");
      await userEvent.click(row!);
      if (id === "snooze") {
        expect(label()).toContain("12:30");
        press("Enter");
      }
      expect(await result).toBe(id === "snooze" ? "snooze:hour" : id);
    }
    const closing = menu.show(actions);
    await menu.close();
    expect(await closing).toBeNull();
    const blurring = menu.show(actions);
    window.dispatchEvent(new Event("blur"));
    expect(await blurring).toBeNull();
    const guest = menu.show(actions);
    window.dispatchEvent(new Event("coop-surface-focus"));
    expect(document.querySelector('[role="menu"]')).toBeNull();
    expect(await guest).toBeNull();
  } finally {
    vi.unstubAllGlobals();
  }
});

it("starts a keyboard-opened menu on its first action and wraps through enabled actions", () => {
  using _fixture = setup();
  void showContextMenuFallback(items);
  expect(label()).toBe("Rename");
  press("ArrowUp");
  expect(label()).toBe("Copy");
  press("ArrowDown");
  expect(label()).toBe("Rename");
  press("End");
  expect(label()).toBe("Copy");
  press("Home");
  expect(label()).toBe("Rename");
});

it("opens and cancels one submenu level at a time, then returns to the thread", async () => {
  using fixture = setup();
  const result = showContextMenuFallback(items);
  press("End");
  const parent = document.activeElement;
  press("ArrowRight");
  expect(label()).toBe("Path");
  press("ArrowLeft");
  expect(document.activeElement).toBe(parent);
  press("Enter");
  expect(label()).toBe("Path");
  press("Escape");
  expect(document.activeElement).toBe(parent);
  expect(isContextMenuOpen()).toBe(true);
  press("Escape");
  expect(document.activeElement).toBe(fixture.origin);
  await expect(result).resolves.toBeNull();
});

it("activates the focused action with Space or Enter", async () => {
  using _fixture = setup();
  const first = showContextMenuFallback(items);
  press(" ");
  await expect(first).resolves.toBe("rename");
  const second = showContextMenuFallback(items);
  press("Enter");
  await expect(second).resolves.toBe("rename");
});

it("closes on Tab and returns focus to the opener so Tab continues from there", async () => {
  using fixture = setup();
  const result = showContextMenuFallback(items);
  expect(press("Tab").defaultPrevented).toBe(false);
  await expect(result).resolves.toBeNull();
  expect(document.activeElement).toBe(fixture.origin);
});

it("closes without taking focus back when focus moves elsewhere", async () => {
  using _fixture = setup();
  const result = showContextMenuFallback(items);
  const destination = document.createElement("button");
  document.body.append(destination);
  using _destination = { [Symbol.dispose]: () => destination.remove() };
  destination.focus();
  await expect(result).resolves.toBeNull();
  expect(document.activeElement).toBe(destination);
});

it("takes thumb Back and Forward presses so the app router stays put", () => {
  using _fixture = setup();
  void showContextMenuFallback(items);
  for (const button of [3, 4]) {
    const event = new MouseEvent("mouseup", { button, bubbles: true, cancelable: true });
    document.activeElement!.dispatchEvent(event);
    // Chromium runs history back/forward on a thumb-button mouseup nobody cancelled.
    expect(event.defaultPrevented).toBe(true);
  }
  expect(isContextMenuOpen()).toBe(true);
});
