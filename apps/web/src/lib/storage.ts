import { Debouncer } from "@tanstack/react-pacer";

export interface StateStorage<R = unknown> {
  getItem: (name: string) => string | null | Promise<string | null>;
  setItem: (name: string, value: string) => R;
  removeItem: (name: string) => R;
}

export interface DeferredStorage<TValue> {
  getItem: (name: string) => string | null | Promise<string | null>;
  setItem: (name: string, value: TValue) => void;
  removeItem: (name: string) => void;
  flush: () => void;
}

const MEMORY_STORAGE_TAG = Symbol("coop.memoryStorage");

interface TaggedMemoryStorage extends StateStorage {
  readonly [MEMORY_STORAGE_TAG]: true;
}

export function isQuotaExceededError(error: unknown): boolean {
  if (!error || typeof error !== "object") return false;
  const candidate = error as { name?: unknown; code?: unknown };
  if (candidate.name === "QuotaExceededError" || candidate.name === "NS_ERROR_DOM_QUOTA_REACHED") {
    return true;
  }
  return candidate.code === 22 || candidate.code === 1014;
}

function isPromiseLike<T>(value: unknown): value is PromiseLike<T> {
  return (
    value !== null &&
    (typeof value === "object" || typeof value === "function") &&
    typeof (value as { then?: unknown }).then === "function"
  );
}

export function createMemoryStorage(): StateStorage {
  const store = new Map<string, string>();
  const storage: TaggedMemoryStorage = {
    [MEMORY_STORAGE_TAG]: true,
    getItem: (name) => store.get(name) ?? null,
    setItem: (name, value) => {
      store.set(name, value);
    },
    removeItem: (name) => {
      store.delete(name);
    },
  };
  return storage;
}

export function browserLocalStorage(): Storage | undefined {
  try {
    // In a headless process Node's lazy getter can open a process-wide store.
    // Use only an explicitly supplied storage object outside the browser.
    if (
      typeof window === "undefined" &&
      Object.getOwnPropertyDescriptor(globalThis, "localStorage")?.get
    ) {
      return undefined;
    }
    return globalThis.localStorage;
  } catch {
    // A restricted origin may throw SecurityError on access.
    return undefined;
  }
}

function isStateStorage(
  storage: Partial<StateStorage> | null | undefined,
): storage is StateStorage {
  return (
    storage !== null &&
    storage !== undefined &&
    typeof storage.getItem === "function" &&
    typeof storage.setItem === "function" &&
    typeof storage.removeItem === "function"
  );
}

function wrapStorageWithMemoryFallback(primary: StateStorage): StateStorage {
  const fallback = createMemoryStorage();
  const shadowedNames = new Set<string>();

  return {
    getItem: (name) => {
      if (shadowedNames.has(name)) return fallback.getItem(name);
      try {
        const result = primary.getItem(name);
        if (isPromiseLike<string | null>(result)) {
          return Promise.resolve(result).catch(() => fallback.getItem(name));
        }
        return result;
      } catch {
        return fallback.getItem(name);
      }
    },
    setItem: (name, value) => {
      try {
        const result = primary.setItem(name, value);
        if (isPromiseLike<unknown>(result)) {
          return Promise.resolve(result).then(
            (resolved) => {
              shadowedNames.delete(name);
              fallback.removeItem(name);
              return resolved;
            },
            () => {
              shadowedNames.add(name);
              fallback.setItem(name, value);
            },
          );
        }
        shadowedNames.delete(name);
        fallback.removeItem(name);
        return result;
      } catch {
        shadowedNames.add(name);
        fallback.setItem(name, value);
        return undefined;
      }
    },
    removeItem: (name) => {
      fallback.removeItem(name);
      try {
        const result = primary.removeItem(name);
        if (isPromiseLike<unknown>(result)) {
          return Promise.resolve(result).then(
            (resolved) => {
              shadowedNames.delete(name);
              return resolved;
            },
            () => {
              shadowedNames.add(name);
            },
          );
        }
        shadowedNames.delete(name);
        return result;
      } catch {
        shadowedNames.add(name);
        return undefined;
      }
    },
  };
}

export function resolveStorage(storage: Partial<StateStorage> | null | undefined): StateStorage {
  if (!isStateStorage(storage)) return createMemoryStorage();
  if (MEMORY_STORAGE_TAG in storage) return storage;
  return wrapStorageWithMemoryFallback(storage);
}

export function createDeferredStorage<TValue>(
  baseStorage: Partial<StateStorage> | null | undefined,
  serialize: (value: TValue) => string,
  debounceMs: number = 300,
): DeferredStorage<TValue> {
  const resolvedStorage = resolveStorage(baseStorage);
  const debouncedSetItem = new Debouncer(
    (name: string, value: TValue) => {
      resolvedStorage.setItem(name, serialize(value));
    },
    { wait: debounceMs },
  );

  return {
    getItem: (name) => resolvedStorage.getItem(name),
    setItem: (name, value) => {
      debouncedSetItem.maybeExecute(name, value);
    },
    removeItem: (name) => {
      debouncedSetItem.cancel();
      // cancel() leaves the captured value in Pacer's lastArgs.
      debouncedSetItem.reset();
      resolvedStorage.removeItem(name);
    },
    flush: () => {
      debouncedSetItem.flush();
    },
  };
}
