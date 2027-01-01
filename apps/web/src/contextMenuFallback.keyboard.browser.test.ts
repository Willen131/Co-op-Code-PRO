import { createElement } from "react";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";
import "~/index.css";
import { createLocalApi } from "./localApi";
import { ExpandedImageDialog } from "./components/chat/ExpandedImageDialog";
import { buildThreadActionMenuItems } from "./components/threadActionMenu.logic";
import { Dialog, DialogPopup, DialogTitle } from "./components/ui/dialog";
import { render } from "../test/render";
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

it("uses the unified web menu on Windows desktop, omits left icons, groups archive/delete, and dismisses on blur/focus transfer", async () => {
  using _fixture = setup();
  const nativeShowContextMenu = vi.fn().mockResolvedValue("native");
  vi.stubGlobal("desktopBridge", {
    getClientPlatform: () => "win32",
    showContextMenu: nativeShowContextMenu,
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
      result = menu.show(actions, { x: event.clientX, y: event.clientY }, "mouse");
    };
    for (const id of ["mark-unread", "archive", "delete", "snooze", "auto-settle"]) {
      const action = actions.find((item) => item.id === id)!;
      await userEvent.click(_fixture.origin, { button: "right" });
      const row = Array.from(
        document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'),
      ).find((button) => button.textContent === action.label);
      expect(row).toBeTruthy();
      if (id === "snooze" || id === "auto-settle") {
        expect(row?.querySelectorAll("svg")).toHaveLength(1);
        expect(row?.querySelector('[data-context-menu-chevron="true"]')).toBeTruthy();
      } else {
        expect(row?.querySelector("svg")).toBeNull();
      }
      if (id === "archive") {
        const nextSibling = row?.nextElementSibling as HTMLElement | null;
        expect(nextSibling?.getAttribute("role")).toBe("menuitem");
        expect(nextSibling?.textContent).toBe(actions.find((item) => item.id === "delete")?.label);
      }
      if (id === "delete") {
        expect(row?.style.color).toContain("destructive");
      }
      await userEvent.click(row!);
      if (id === "snooze") {
        expect(label()).toContain("12:30");
        press("Enter");
      } else if (id === "auto-settle") {
        const radios = Array.from(
          document.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]'),
        );
        expect(radios).toHaveLength(2);
        expect(radios[0]?.querySelector('[data-context-menu-check="true"]')).toBeTruthy();
        expect(radios[1]?.querySelector('[data-context-menu-check-spacer="true"]')).toBeTruthy();
        press("Enter");
      }
      expect(await result).toBe(
        id === "snooze" ? "snooze:hour" : id === "auto-settle" ? "auto-settle:enabled" : id,
      );
    }
    expect(nativeShowContextMenu).not.toHaveBeenCalled();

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

it("anchors keyboard-opened menus to the focused opener rect and focuses the first enabled item", () => {
  const input = document.createElement("input");
  input.style.cssText = "position:fixed;left:90px;top:110px;width:120px;height:30px;";
  document.body.append(input);
  using _input = {
    [Symbol.dispose]() {
      dismissContextMenu(false);
      input.remove();
    },
  };
  input.focus();

  void showContextMenuFallback(items, undefined, "keyboard");
  const menu = document.querySelector<HTMLElement>('[role="menu"]')!;
  const inputRect = input.getBoundingClientRect();

  expect(label()).toBe("Rename");
  expect(Number.parseFloat(menu.style.left)).toBeCloseTo(inputRect.left, 0);
  expect(Number.parseFloat(menu.style.top)).toBeCloseTo(inputRect.bottom, 0);
});

it("suppresses default browser context menu on nested right-click inside menuStack", () => {
  using _fixture = setup();
  void showContextMenuFallback(items, { x: 40, y: 40 }, "mouse");
  const target = document.querySelector<HTMLElement>('[role="menuitem"]')!;
  const event = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
  target.dispatchEvent(event);

  expect(event.defaultPrevented).toBe(true);
  expect(isContextMenuOpen()).toBe(true);
});

it("stays open inside a modal Dialog without closing the Dialog on Escape or item click", async () => {
  const onOpenChange = vi.fn();
  await using screen = await render(
    createElement(
      Dialog,
      { open: true, onOpenChange },
      createElement(
        DialogPopup,
        { showCloseButton: false },
        createElement(DialogTitle, null, "Modal Host"),
        createElement("button", { type: "button" }, "Dialog trigger"),
      ),
    ),
    { router: false },
  );
  const trigger = screen.getByRole("button", { name: "Dialog trigger" }).element() as HTMLElement;
  await vi.waitFor(() => expect(document.activeElement).toBe(trigger));

  const first = showContextMenuFallback(items, { x: 80, y: 80 }, "keyboard");
  await vi.waitFor(() => expect(isContextMenuOpen()).toBe(true));
  expect(label()).toBe("Rename");
  expect(onOpenChange).not.toHaveBeenCalled();

  await userEvent.keyboard("{Escape}");
  await expect(first).resolves.toBeNull();
  expect(onOpenChange).not.toHaveBeenCalled();
  expect(document.activeElement).toBe(trigger);

  const second = showContextMenuFallback(items, { x: 80, y: 80 }, "mouse");
  const rename = Array.from(document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')).find(
    (button) => button.textContent === "Rename",
  )!;
  await userEvent.click(rename);
  await expect(second).resolves.toBe("rename");
  expect(onOpenChange).not.toHaveBeenCalled();
});

it("stays open inside ExpandedImageDialog and ImageAnnotationOverlay without focus traps closing it", async () => {
  const pixel =
    "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
  const onClose = vi.fn();
  const onOpenFile = vi.fn();
  await using _screen = await render(
    createElement(ExpandedImageDialog, {
      preview: {
        images: [
          {
            src: pixel,
            name: "shot.png",
            actionsSource: {
              kind: "image",
              name: "shot.png",
              src: pixel,
              onOpenFile,
            },
            edit: {
              file: new File([new Uint8Array([137, 80, 78, 71])], "shot.png", {
                type: "image/png",
              }),
              name: "shot.png",
              mimeType: "image/png",
              save: async () => null,
            },
          },
        ],
        index: 0,
      },
      onClose,
    }),
    { router: false },
  );

  // Enter ImageAnnotationOverlay edit mode so its Escape/focus handlers are also active.
  await userEvent.click(page.getByRole("button", { name: "Draw" }));
  await vi.waitFor(() =>
    expect(document.querySelector('[aria-label="Drawing tool"]')).toBeTruthy(),
  );

  const drawingSurface = page.getByRole("img", { name: "Draw on shot.png" });
  await userEvent.click(drawingSurface, { button: "right" });
  await vi.waitFor(() => expect(isContextMenuOpen()).toBe(true));
  expect(document.querySelector('[role="menu"]')).toBeTruthy();

  await userEvent.keyboard("{Escape}");
  await vi.waitFor(() => expect(isContextMenuOpen()).toBe(false));
  expect(onClose).not.toHaveBeenCalled();
  expect(document.querySelector('[aria-label="Drawing tool"]')).toBeTruthy();
});
