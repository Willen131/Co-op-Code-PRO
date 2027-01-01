import type { SidebarLayoutMode } from "./threadSidebarFusion.types";

const SIDEBAR_LAYOUT_MODE_KEY = "coop-code:sidebar-layout-mode:v1";
const SIDEBAR_FOLDER_EXPANDED_KEY = "coop-code:sidebar-folder-expanded:v1";

export function readSidebarLayoutMode(): SidebarLayoutMode {
  try {
    const raw = window.localStorage.getItem(SIDEBAR_LAYOUT_MODE_KEY);
    if (raw === "status_stream" || raw === "project_tree") {
      return raw;
    }
  } catch {
    // Ignore storage read failures in restricted environments.
  }
  return "project_tree";
}

export function writeSidebarLayoutMode(mode: SidebarLayoutMode): void {
  try {
    window.localStorage.setItem(SIDEBAR_LAYOUT_MODE_KEY, mode);
  } catch {
    // Ignore storage write failures in restricted environments.
  }
}

export function readSidebarFolderExpanded(): Record<string, boolean> {
  try {
    const raw = window.localStorage.getItem(SIDEBAR_FOLDER_EXPANDED_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {};
    }
    const result: Record<string, boolean> = {};
    for (const [key, value] of Object.entries(parsed)) {
      if (typeof value === "boolean") {
        result[key] = value;
      }
    }
    return result;
  } catch {
    return {};
  }
}

export function writeSidebarFolderExpanded(state: Record<string, boolean>): void {
  try {
    window.localStorage.setItem(SIDEBAR_FOLDER_EXPANDED_KEY, JSON.stringify(state));
  } catch {
    // Ignore storage write failures in restricted environments.
  }
}
