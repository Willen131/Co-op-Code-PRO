import * as Schema from "effect/Schema";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

function createStorage(overrides: Partial<Storage> = {}): Storage {
  const store = new Map<string, string>();
  return {
    clear: () => store.clear(),
    getItem: (key) => store.get(key) ?? null,
    key: (index) => [...store.keys()][index] ?? null,
    get length() {
      return store.size;
    },
    removeItem: (key) => {
      store.delete(key);
    },
    setItem: (key, value) => {
      store.set(key, value);
    },
    ...overrides,
  };
}

afterEach(() => {
  vi.resetModules();
  vi.unstubAllGlobals();
});

describe("local storage errors", () => {
  it("retries when access to browser storage becomes available", async () => {
    const storage = createStorage();
    storage.setItem("read-key", JSON.stringify("saved value"));
    let blocked = true;
    vi.stubGlobal("window", {
      get localStorage() {
        if (blocked) throw new Error("storage unavailable");
        return storage;
      },
    });
    const { getLocalStorageItem, LocalStorageOperationError } = await import("./useLocalStorage");

    expect(() => getLocalStorageItem("read-key", Schema.String)).toThrow(
      LocalStorageOperationError,
    );
    blocked = false;
    expect(getLocalStorageItem("read-key", Schema.String)).toBe("saved value");
  });

  it("degrades writeLocalStorageValue to memory on QuotaExceededError and recovers on next write", async () => {
    const backed = createStorage();
    backed.setItem("counter", JSON.stringify(1));
    let quotaExceeded = true;
    const target = new EventTarget();
    vi.stubGlobal(
      "window",
      Object.assign(target, {
        localStorage: {
          ...backed,
          setItem: (key: string, value: string) => {
            if (quotaExceeded) {
              throw new DOMException("The quota has been exceeded.", "QuotaExceededError");
            }
            backed.setItem(key, value);
          },
          removeItem: (key: string) => {
            if (quotaExceeded) {
              throw new DOMException("blocked", "SecurityError");
            }
            backed.removeItem(key);
          },
        },
      }),
    );
    using _err = vi.spyOn(console, "error").mockImplementation(() => {});
    const { readLocalStorageValue, subscribeLocalStorageKey, writeLocalStorageValue } =
      await import("./useLocalStorage");

    const onChange = vi.fn();
    const unsubscribe = subscribeLocalStorageKey("counter", onChange);
    try {
      writeLocalStorageValue("counter", (n) => n + 1, 0, Schema.Number);
      writeLocalStorageValue("counter", (n) => n + 1, 0, Schema.Number);
      expect(readLocalStorageValue("counter", 0, Schema.Number)).toBe(3);
      expect(onChange).toHaveBeenCalledTimes(2);

      writeLocalStorageValue("counter", null, 0, Schema.NullOr(Schema.Number));
      expect(readLocalStorageValue("counter", null, Schema.NullOr(Schema.Number))).toBeNull();

      quotaExceeded = false;
      writeLocalStorageValue("counter", 10, 0, Schema.Number);
      expect(backed.getItem("counter")).toBe("10");
      expect(readLocalStorageValue("counter", 0, Schema.Number)).toBe(10);
    } finally {
      unsubscribe();
    }
  });
});
