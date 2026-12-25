import { useSyncExternalStore } from "react";

export type InspectorSectionId =
  | "environment"
  | "context"
  | "outputs"
  | "vcs"
  | "connectors"
  | "changes";

export const INSPECTOR_SECTIONS_STORAGE_KEY = "coop.inspector.sections.v1";

export interface InspectorSectionStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export type InspectorSectionMap = Partial<Record<InspectorSectionId, boolean>>;

const VALID_SECTION_IDS: ReadonlySet<string> = new Set<InspectorSectionId>([
  "environment",
  "context",
  "outputs",
  "vcs",
  "connectors",
  "changes",
]);

const listeners = new Set<() => void>();

function resolveStorage(storage?: InspectorSectionStorage | null): InspectorSectionStorage | null {
  if (storage !== undefined) {
    return storage;
  }
  try {
    return typeof globalThis !== "undefined" && "localStorage" in globalThis
      ? globalThis.localStorage
      : null;
  } catch {
    return null;
  }
}

function notifyListeners(): void {
  for (const listener of listeners) {
    listener();
  }
}

function handleStorageEvent(event: StorageEvent): void {
  if (event.key === null || event.key === INSPECTOR_SECTIONS_STORAGE_KEY) {
    notifyListeners();
  }
}

function subscribeInspectorSections(listener: () => void): () => void {
  const shouldAttachWindow = listeners.size === 0 && typeof window !== "undefined";
  listeners.add(listener);
  if (shouldAttachWindow) {
    window.addEventListener("storage", handleStorageEvent);
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0 && typeof window !== "undefined") {
      window.removeEventListener("storage", handleStorageEvent);
    }
  };
}

export function readInspectorSectionMap(
  storage?: InspectorSectionStorage | null,
): InspectorSectionMap {
  const store = resolveStorage(storage);
  if (!store) {
    return {};
  }
  try {
    const raw = store.getItem(INSPECTOR_SECTIONS_STORAGE_KEY);
    if (!raw) {
      return {};
    }
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {};
    }
    const result: InspectorSectionMap = {};
    for (const [key, value] of Object.entries(parsed)) {
      if (VALID_SECTION_IDS.has(key) && typeof value === "boolean") {
        result[key as InspectorSectionId] = value;
      }
    }
    return result;
  } catch {
    return {};
  }
}

export function getInspectorSectionOpen(
  id: InspectorSectionId,
  defaultOpen = true,
  storage?: InspectorSectionStorage | null,
): boolean {
  const value = readInspectorSectionMap(storage)[id];
  return typeof value === "boolean" ? value : defaultOpen;
}

export function writeInspectorSectionOpen(
  id: InspectorSectionId,
  open: boolean,
  storage?: InspectorSectionStorage | null,
): InspectorSectionMap {
  const next: InspectorSectionMap = {
    ...readInspectorSectionMap(storage),
    [id]: open,
  };
  const store = resolveStorage(storage);
  if (store) {
    try {
      store.setItem(INSPECTOR_SECTIONS_STORAGE_KEY, JSON.stringify(next));
    } catch {
      // Ignore storage quota or private browsing errors.
    }
  }
  if (storage === undefined) {
    notifyListeners();
  }
  return next;
}

export function useInspectorSectionOpen(
  id: InspectorSectionId,
  defaultOpen = true,
): readonly [boolean, () => void] {
  const open = useSyncExternalStore(
    subscribeInspectorSections,
    () => getInspectorSectionOpen(id, defaultOpen),
    () => defaultOpen,
  );
  const toggle = () => {
    writeInspectorSectionOpen(id, !getInspectorSectionOpen(id, defaultOpen));
  };
  return [open, toggle] as const;
}
