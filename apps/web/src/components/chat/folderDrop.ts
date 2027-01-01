import type { PreparedConnection } from "@coop-code/client-runtime/connection";
import { PRIMARY_LOCAL_ENVIRONMENT_ID, type EnvironmentId } from "@coop-code/contracts";

import { desktopLocalBackendId, isDesktopLocalConnectionTarget } from "~/connection/desktopLocal";
import { isLoopbackHostname } from "~/environments/primary/target";

export type FolderDropTarget = "local" | "remote" | { readonly wslBackendId: string };

export function folderDropTarget(input: {
  localEnvironmentDisabled: boolean;
  environmentId: EnvironmentId;
  primaryEnvironmentId: EnvironmentId | null;
  connection: Pick<PreparedConnection, "target" | "httpBaseUrl"> | null;
  isDesktopRenderer: boolean;
  primaryRunsInWsl: boolean;
}): FolderDropTarget {
  if (
    !input.localEnvironmentDisabled &&
    input.primaryEnvironmentId !== null &&
    input.environmentId === input.primaryEnvironmentId
  ) {
    return input.primaryRunsInWsl ? { wslBackendId: PRIMARY_LOCAL_ENVIRONMENT_ID } : "local";
  }
  if (!input.isDesktopRenderer || input.connection === null) return "remote";
  const backendId = desktopLocalBackendId(input.connection.target);
  if (backendId?.startsWith("wsl:")) return { wslBackendId: backendId };
  return isSavedLoopbackConnection(input.connection) ? "local" : "remote";
}

// A direct saved connection to loopback shares the desktop's filesystem; SSH forwards do not.
function isSavedLoopbackConnection({
  target,
  httpBaseUrl,
}: Pick<PreparedConnection, "target" | "httpBaseUrl">): boolean {
  if (target._tag !== "BearerConnectionTarget" || isDesktopLocalConnectionTarget(target)) {
    return false;
  }
  try {
    return isLoopbackHostname(new URL(httpBaseUrl).hostname);
  } catch {
    return false;
  }
}

export interface DroppedFilesBridge {
  readonly resolveDroppedFiles?: (
    files: ReadonlyArray<File>,
  ) => Promise<ReadonlyArray<string | null | undefined>>;
  readonly getPathForFile?: (file: File) => string;
}

export function resolveDroppedFolderPath(
  folder: File,
  getPathForFile: ((file: File) => string) | undefined,
): string | null {
  const path = getPathForFile?.(folder);
  return typeof path === "string" && path.length > 0 ? path : null;
}

/**
 * Resolves native local paths for dropped folders/files, preferring the WebView2
 * async `resolveDroppedFiles` bridge and falling back to synchronous `getPathForFile`.
 */
export async function resolveDroppedFolderPaths(
  folders: ReadonlyArray<File>,
  bridge: DroppedFilesBridge | undefined,
): Promise<Array<string | null>> {
  if (folders.length === 0) return [];
  if (typeof bridge?.resolveDroppedFiles === "function") {
    try {
      const resolved = await bridge.resolveDroppedFiles(folders);
      if (Array.isArray(resolved) && resolved.length === folders.length) {
        return folders.map((folder, index) => {
          const candidate = resolved[index];
          if (typeof candidate === "string" && candidate.length > 0) return candidate;
          return resolveDroppedFolderPath(folder, bridge.getPathForFile);
        });
      }
    } catch {
      // Fall through to synchronous fallback if async bridge call rejects.
    }
  }
  return folders.map((folder) => resolveDroppedFolderPath(folder, bridge?.getPathForFile));
}
