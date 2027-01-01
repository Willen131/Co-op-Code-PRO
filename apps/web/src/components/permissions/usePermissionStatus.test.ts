import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { createPermissionStore } from "./usePermissionStatus";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("createPermissionStore", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal(
      "document",
      Object.assign(new EventTarget(), { visibilityState: "visible", hasFocus: () => true }),
    );
    vi.stubGlobal("window", new EventTarget());
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it("removes the timer while hidden and checks immediately on return", async () => {
    const page = Object.assign(new EventTarget(), {
      visibilityState: "hidden",
      hasFocus: () => false,
    });
    vi.stubGlobal("document", page);
    vi.stubGlobal("window", new EventTarget());
    const check = vi.fn(async () => ({ screen: true }));
    const stop = createPermissionStore(check, { screen: false }).subscribe(() => {});
    try {
      expect(vi.getTimerCount()).toBe(0);
      for (let cycle = 1; cycle <= 20; cycle++) {
        page.visibilityState = "visible";
        page.dispatchEvent(new Event("visibilitychange"));
        expect(check).toHaveBeenCalledTimes(cycle);
        expect(vi.getTimerCount()).toBe(0);
        page.visibilityState = "hidden";
        page.dispatchEvent(new Event("visibilitychange"));
        expect(vi.getTimerCount()).toBe(0);
        await vi.advanceTimersByTimeAsync(60_000);
      }
    } finally {
      stop();
    }
    expect(check).toHaveBeenCalledTimes(20);
  });

  it("refreshes on return without polling a visible, idle window", async () => {
    const onChange = vi.fn();
    let granted = false;
    const check = vi.fn(async () => ({ screen: granted }));
    const store = createPermissionStore(check, { screen: false });
    const stop = store.subscribe(onChange);

    await vi.advanceTimersByTimeAsync(0);
    expect(check).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(check).toHaveBeenCalledTimes(1);
    granted = true;
    window.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(1500);
    expect(check).toHaveBeenCalledTimes(2);
    expect(store.getSnapshot()).toEqual({ status: { screen: true }, error: null });
    expect(onChange).toHaveBeenCalledTimes(2);

    stop();
    await vi.advanceTimersByTimeAsync(3000);
    expect(check).toHaveBeenCalledTimes(2);
  });

  it("never overlaps checks while one is still pending", async () => {
    const pending = deferred<{ screen: boolean }>();
    const check = vi.fn(() => pending.promise);
    const store = createPermissionStore(check, { screen: false });
    const stop = store.subscribe(() => {});

    window.dispatchEvent(new Event("focus"));
    window.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(4500);
    expect(check).toHaveBeenCalledTimes(1);
    pending.resolve({ screen: true });
    await vi.advanceTimersByTimeAsync(1500);
    expect(check).toHaveBeenCalledTimes(2);
    stop();
  });

  it("keeps the last status on failure and clears the error on the next success", async () => {
    let fail = false;
    const check = vi.fn(async () => {
      if (fail) throw new Error("unavailable");
      return { screen: true };
    });
    const store = createPermissionStore(check, { screen: false });
    const stop = store.subscribe(() => {});

    await vi.advanceTimersByTimeAsync(0);
    fail = true;
    window.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(1500);
    expect(store.getSnapshot().status).toEqual({ screen: true });
    expect(store.getSnapshot().error).not.toBeNull();
    fail = false;
    window.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(1500);
    expect(store.getSnapshot().error).toBeNull();
    stop();
  });

  it("drops a result that lands after unsubscribing", async () => {
    const pending = deferred<{ screen: boolean }>();
    const onChange = vi.fn();
    const store = createPermissionStore(() => pending.promise, { screen: false });
    const stop = store.subscribe(onChange);

    stop();
    pending.resolve({ screen: true });
    await vi.advanceTimersByTimeAsync(0);
    expect(onChange).not.toHaveBeenCalled();
    expect(store.getSnapshot().status).toEqual({ screen: false });
  });
});
