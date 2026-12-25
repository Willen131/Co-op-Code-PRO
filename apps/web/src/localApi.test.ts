import { type ConfirmDialogOptions, type ContextMenuItem } from "@coop-code/contracts";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

const showContextMenuFallbackMock =
  vi.fn<
    <T extends string>(
      items: readonly ContextMenuItem<T>[],
      position?: { x: number; y: number },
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
  it("routes keyboard menus to the native Win32 desktop and respects cancellation", async () => {
    const showContextMenu = vi.fn().mockResolvedValue(null);
    Reflect.set(testWindow(), "desktopBridge", {
      getClientPlatform: () => "win32",
      showContextMenu,
    });
    const { createLocalApi } = await import("./localApi");
    const items = [{ id: "copy", label: "Copy" }];
    await expect(createLocalApi().contextMenu.show(items, undefined, "keyboard")).resolves.toBeNull();
    expect(showContextMenu).toHaveBeenCalledWith(items, undefined, "keyboard");
    await createLocalApi().contextMenu.close();
    expect(showContextMenu).toHaveBeenLastCalledWith([]);
    expect(showContextMenuFallbackMock).not.toHaveBeenCalled();
    expect(dismissContextMenuMock).not.toHaveBeenCalled();
  });

  it.each(["linux", "darwin"] as const)(
    "falls back to the web context menu on %s desktop hosts",
    async (platform) => {
      const showContextMenu = vi.fn().mockRejectedValue(new Error("unsupported desktop operation"));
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
      expect(showContextMenuFallbackMock).toHaveBeenCalledWith(items, position);
      await createLocalApi().contextMenu.close();
      expect(showContextMenu).not.toHaveBeenCalled();
      expect(dismissContextMenuMock).toHaveBeenCalledTimes(1);
    },
  );

  it("transparently falls back to the web menu when native showContextMenu is unsupported", async () => {
    const showContextMenu = vi.fn().mockRejectedValue(new Error("unsupported desktop operation"));
    showContextMenuFallbackMock.mockResolvedValue("copy");
    Reflect.set(testWindow(), "desktopBridge", {
      getClientPlatform: () => "win32",
      showContextMenu,
    });
    const { createLocalApi } = await import("./localApi");
    const items = [{ id: "copy", label: "Copy" }];
    await expect(createLocalApi().contextMenu.show(items, { x: 10, y: 20 })).resolves.toBe("copy");
    expect(showContextMenu).toHaveBeenCalledTimes(1);
    expect(showContextMenuFallbackMock).toHaveBeenCalledWith(items, { x: 10, y: 20 });
    await createLocalApi().contextMenu.close();
    expect(showContextMenu).toHaveBeenCalledTimes(1);
    expect(dismissContextMenuMock).toHaveBeenCalledTimes(1);
  });

  it("fails closed in a browser when no themed host is available", async () => {
    requestConfirmDialogMock.mockReturnValue(undefined);
    const { createLocalApi } = await import("./localApi");

    await expect(createLocalApi().dialogs.confirm("Delete this thread?")).resolves.toBe(false);
  });
});
