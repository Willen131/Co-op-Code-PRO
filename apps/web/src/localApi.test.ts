import {
  type ConfirmDialogOptions,
  type ContextMenuItem,
  type ContextMenuSource,
} from "@coop-code/contracts";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const showContextMenuFallbackMock =
  vi.fn<
    <T extends string>(
      items: readonly ContextMenuItem<T>[],
      position?: { x: number; y: number },
      source?: ContextMenuSource,
    ) => Promise<T | null>
  >();
const dismissContextMenuMock = vi.fn<() => void>();

const requestConfirmDialogMock =
  vi.fn<(message: string, options?: ConfirmDialogOptions) => Promise<boolean> | undefined>();

vi.mock("./contextMenuFallback", () => ({
  showContextMenuFallback: showContextMenuFallbackMock,
  dismissContextMenu: dismissContextMenuMock,
}));

vi.mock("./confirmDialog", () => ({
  requestConfirmDialog: requestConfirmDialogMock,
}));

function createLocalStorageStub(): Storage {
  const values = new Map<string, string>();
  return {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => {
      values.set(key, value);
    },
    removeItem: (key) => {
      values.delete(key);
    },
    clear: () => values.clear(),
    key: (index) => [...values.keys()][index] ?? null,
    get length() {
      return values.size;
    },
  };
}

function testWindow(): Window & typeof globalThis {
  return globalThis.window ?? (globalThis as unknown as Window & typeof globalThis);
}

beforeEach(() => {
  vi.resetModules();
  vi.clearAllMocks();
  if (globalThis.window === undefined) {
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: globalThis,
    });
  }
  Reflect.deleteProperty(testWindow(), "desktopBridge");
  Object.defineProperty(testWindow(), "localStorage", {
    configurable: true,
    value: createLocalStorageStub(),
  });
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("LocalApi", () => {
  it.each(["win32", "linux", "darwin"] as const)(
    "routes context menus uniformly to the web menu on %s desktop hosts",
    async (platform) => {
      const showContextMenu = vi.fn().mockResolvedValue("native");
      showContextMenuFallbackMock.mockResolvedValue("copy");
      Reflect.set(testWindow(), "desktopBridge", {
        getClientPlatform: () => platform,
        showContextMenu,
      });
      const { createLocalApi } = await import("./localApi");
      const items = [{ id: "copy", label: "Copy" }];
      const position = { x: 24, y: 36 };

      await expect(createLocalApi().contextMenu.show(items, position, "mouse")).resolves.toBe(
        "copy",
      );
      expect(showContextMenu).not.toHaveBeenCalled();
      expect(showContextMenuFallbackMock).toHaveBeenCalledWith(items, position, "mouse");

      await createLocalApi().contextMenu.close();
      expect(showContextMenu).not.toHaveBeenCalled();
      expect(dismissContextMenuMock).toHaveBeenCalledTimes(1);
    },
  );

  it("forwards keyboard source without invoking native showContextMenu on Windows desktop", async () => {
    const showContextMenu = vi.fn().mockResolvedValue("native");
    showContextMenuFallbackMock.mockResolvedValue(null);
    Reflect.set(testWindow(), "desktopBridge", {
      getClientPlatform: () => "win32",
      showContextMenu,
    });
    const { createLocalApi } = await import("./localApi");
    const items = [{ id: "copy", label: "Copy" }];

    await expect(
      createLocalApi().contextMenu.show(items, undefined, "keyboard"),
    ).resolves.toBeNull();
    expect(showContextMenu).not.toHaveBeenCalled();
    expect(showContextMenuFallbackMock).toHaveBeenCalledWith(items, undefined, "keyboard");

    await createLocalApi().contextMenu.close();
    expect(showContextMenu).not.toHaveBeenCalled();
    expect(dismissContextMenuMock).toHaveBeenCalledTimes(1);
  });

  it("routes web context menus through the unified fallback without desktopBridge", async () => {
    showContextMenuFallbackMock.mockResolvedValue("rename");
    const { createLocalApi } = await import("./localApi");
    const items = [{ id: "rename", label: "Rename" }];

    await expect(createLocalApi().contextMenu.show(items, { x: 10, y: 20 })).resolves.toBe(
      "rename",
    );
    expect(showContextMenuFallbackMock).toHaveBeenCalledWith(items, { x: 10, y: 20 }, undefined);

    await createLocalApi().contextMenu.close();
    expect(dismissContextMenuMock).toHaveBeenCalledTimes(1);
  });

  it("fails closed in a browser when no themed host is available", async () => {
    requestConfirmDialogMock.mockReturnValue(undefined);
    const { createLocalApi } = await import("./localApi");

    await expect(createLocalApi().dialogs.confirm("Delete this thread?")).resolves.toBe(false);
  });
});
