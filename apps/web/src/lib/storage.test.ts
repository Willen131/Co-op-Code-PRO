import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import {
  createDeferredStorage,
  createMemoryStorage,
  isQuotaExceededError,
  resolveStorage,
} from "./storage";

afterEach(() => {
  vi.useRealTimers();
});

describe("isQuotaExceededError", () => {
  it("recognizes DOMException quota errors and legacy quota codes", () => {
    expect(isQuotaExceededError(new DOMException("full", "QuotaExceededError"))).toBe(true);
    expect(isQuotaExceededError(new DOMException("full", "NS_ERROR_DOM_QUOTA_REACHED"))).toBe(true);
    expect(isQuotaExceededError({ code: 22 })).toBe(true);
    expect(isQuotaExceededError({ code: 1014 })).toBe(true);
    expect(isQuotaExceededError(new Error("network error"))).toBe(false);
    expect(isQuotaExceededError(null)).toBe(false);
  });
});

describe("resolveStorage", () => {
  it("degrades to memory on QuotaExceededError and recovers when primary accepts writes", () => {
    const backed = new Map<string, string>([["k", "stale"]]);
    let failWrites = true;
    const primary = {
      getItem: vi.fn((name: string) => backed.get(name) ?? null),
      setItem: vi.fn((name: string, value: string) => {
        if (failWrites)
          throw new DOMException("The quota has been exceeded.", "QuotaExceededError");
        backed.set(name, value);
      }),
      removeItem: vi.fn((name: string) => {
        if (failWrites) throw new DOMException("remove blocked", "SecurityError");
        backed.delete(name);
      }),
    };

    const storage = resolveStorage(primary);
    expect(storage.getItem("k")).toBe("stale");

    expect(() => storage.setItem("k", "fresh")).not.toThrow();
    expect(storage.getItem("k")).toBe("fresh");

    expect(() => storage.removeItem("k")).not.toThrow();
    expect(storage.getItem("k")).toBeNull();

    failWrites = false;
    storage.setItem("k", "persisted");
    expect(backed.get("k")).toBe("persisted");
    expect(storage.getItem("k")).toBe("persisted");
  });

  it("returns memory storage unchanged when passed createMemoryStorage()", () => {
    const memory = createMemoryStorage();
    expect(resolveStorage(memory)).toBe(memory);
  });
});

describe("createDeferredStorage", () => {
  it("degrades to memory when deferred flush hits QuotaExceededError", () => {
    vi.useFakeTimers();
    const base = {
      getItem: vi.fn(() => null),
      setItem: vi.fn(() => {
        throw new DOMException("full", "QuotaExceededError");
      }),
      removeItem: vi.fn(),
    };
    const storage = createDeferredStorage<string>(base, (value) => `v:${value}`, 300);

    storage.setItem("draft", "hello");
    expect(() => storage.flush()).not.toThrow();
    expect(storage.getItem("draft")).toBe("v:hello");

    storage.setItem("draft", "world");
    expect(() => vi.advanceTimersByTime(300)).not.toThrow();
    expect(storage.getItem("draft")).toBe("v:world");
  });
});
