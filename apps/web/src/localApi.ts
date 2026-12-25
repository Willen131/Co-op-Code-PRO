import type { ConfirmDialogOptions, ContextMenuItem, ContextMenuSource, LocalApi } from "@coop-code/contracts";
import { msg } from "gt-react";

import { isWebUrl } from "./browser/webUrl";
import { requestConfirmDialog } from "./confirmDialog";
import { dismissContextMenu, showContextMenuFallback } from "./contextMenuFallback";
import { readBrowserClientSettings, writeBrowserClientSettings } from "./clientPersistenceStorage";
import { m } from "./i18n/messages";

let cachedApi: LocalApi | undefined;
const unsupportedNativeContextMenuBridges = new WeakSet<object>();

function isUnsupportedDesktopOperationError(error: unknown): boolean {
  const message = error instanceof Error ? error.message : String(error ?? "");
  return /unsupported desktop operation/i.test(message);
}

function supportsNativeDesktopContextMenu(
  bridge: Window["desktopBridge"],
): bridge is NonNullable<Window["desktopBridge"]> {
  if (!bridge || typeof bridge.showContextMenu !== "function") return false;
  if (unsupportedNativeContextMenuBridges.has(bridge)) return false;
  if (typeof bridge.getClientPlatform === "function") {
    return bridge.getClientPlatform() === "win32";
  }
  const platform = typeof navigator !== "undefined" ? navigator.platform : "";
  const userAgent = typeof navigator !== "undefined" ? navigator.userAgent : "";
  return /^Win/i.test(platform) || /\bWindows\b/i.test(userAgent);
}

export function createLocalApi(): LocalApi {
  return {
    dialogs: {
      pickFolder: async (options) => {
        if (!window.desktopBridge) return null;
        return window.desktopBridge.pickFolder(options);
      },
      confirm: async (message, options?: ConfirmDialogOptions) => {
        return requestConfirmDialog(message, options) ?? false;
      },
    },
    shell: {
      openExternal: async (url) => {
        if (window.desktopBridge) {
          const opened = await window.desktopBridge.openExternal(url);
          if (!opened) {
            throw new Error(m(msg("Unable to open link.")));
          }
          return;
        }

        if (!isWebUrl(url)) throw new Error(m(msg("Unable to open link.")));
        window.open(url, "_blank", "noopener,noreferrer");
      },
      openSystemSettings: async (pane) => {
        if (!window.desktopBridge) {
          throw new Error(m(msg("Unable to open System Settings.")));
        }
        const opened = await window.desktopBridge.openSystemSettings(pane);
        if (!opened) {
          throw new Error(m(msg("Unable to open System Settings.")));
        }
      },
    },
    contextMenu: {
      show: async <T extends string>(
        items: readonly ContextMenuItem<T>[],
        position?: { x: number; y: number },
        source?: ContextMenuSource,
      ): Promise<T | null> => {
        const bridge = window.desktopBridge;
        if (supportsNativeDesktopContextMenu(bridge)) {
          try {
            return await bridge.showContextMenu(items, position, source);
          } catch (error) {
            if (!isUnsupportedDesktopOperationError(error)) throw error;
            unsupportedNativeContextMenuBridges.add(bridge);
          }
        }
        return showContextMenuFallback(items, position);
      },
      close: async () => {
        const bridge = window.desktopBridge;
        if (supportsNativeDesktopContextMenu(bridge)) {
          try {
            await bridge.showContextMenu([]);
            return;
          } catch (error) {
            if (!isUnsupportedDesktopOperationError(error)) throw error;
            unsupportedNativeContextMenuBridges.add(bridge);
          }
        }
        dismissContextMenu();
      },
    },
    persistence: {
      getClientSettings: async () => {
        if (!window.desktopBridge) {
          return readBrowserClientSettings();
        }
        const settings = await window.desktopBridge.getClientSettings();
        if (
          /^Win/i.test(navigator.platform) &&
          settings?.notificationMode?.startsWith("notifications") &&
          typeof Notification !== "undefined" &&
          Notification.permission === "default"
        ) {
          Notification.requestPermission().catch(() => {});
        }
        return settings;
      },
      setClientSettings: async (settings) => {
        if (window.desktopBridge) {
          return window.desktopBridge.setClientSettings(settings);
        }
        writeBrowserClientSettings(settings);
      },
    },
  };
}

export function readLocalApi(): LocalApi | undefined {
  if (typeof window === "undefined") return undefined;
  if (cachedApi) return cachedApi;

  cachedApi = createLocalApi();
  return cachedApi;
}

export function ensureLocalApi(): LocalApi {
  const api = readLocalApi();
  if (!api) {
    throw new Error("Local API not found");
  }
  return api;
}
