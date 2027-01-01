import { PRIMARY_LOCAL_ENVIRONMENT_ID, type DesktopBridge } from "@coop-code/contracts";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import {
  __resetDesktopPrimaryAuthForTests,
  invalidateDesktopPrimaryBearerToken,
  peekCachedDesktopPrimaryBearerToken,
  readDesktopPrimaryBearerToken,
  refreshDesktopPrimaryBearerToken,
} from "./desktopAuth";

function createDeferred<A>() {
  let resolve!: (value: A) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<A>((onResolve, onReject) => {
    resolve = onResolve;
    reject = onReject;
  });
  return { promise, resolve, reject };
}

function stubDesktopBridge(getLocalEnvironmentBearerToken: () => Promise<string>): void {
  vi.stubGlobal("window", {
    desktopBridge: {
      getLocalEnvironmentBearerToken,
    } as unknown as DesktopBridge,
  });
}

describe("desktop primary bearer token cache", () => {
  afterEach(() => {
    __resetDesktopPrimaryAuthForTests();
    vi.unstubAllGlobals();
  });

  it("shares in-flight reads across WS attempts and evicts failures", async () => {
    const pending = Promise.withResolvers<string>();
    const fetch = vi.fn().mockReturnValueOnce(pending.promise).mockResolvedValueOnce("next");
    stubDesktopBridge(fetch);
    const first = refreshDesktopPrimaryBearerToken();
    const next = refreshDesktopPrimaryBearerToken();
    const reader = readDesktopPrimaryBearerToken();
    expect(fetch).toHaveBeenCalledTimes(1);
    pending.reject(new Error("IPC disconnected"));
    const results = await Promise.allSettled([first, next, reader]);
    expect(results.map((r) => r.status)).toEqual(["rejected", "rejected", "rejected"]);
    await expect(readDesktopPrimaryBearerToken()).resolves.toBe("next");
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it("rejects a rotated token while the synchronous origin still names the old port", async () => {
    const bootstrap = (port: number) => [
      {
        id: PRIMARY_LOCAL_ENVIRONMENT_ID,
        label: "Local",
        httpBaseUrl: "http://127.0.0.1:" + port,
        wsBaseUrl: "ws://127.0.0.1:" + port,
      },
    ];
    let current = 4100;
    vi.stubGlobal("window", {
      desktopBridge: {
        getLocalEnvironmentBearerToken: async () => "rotated",
        getLocalEnvironmentBootstraps: () => bootstrap(current),
        readLocalEnvironmentBootstraps: async () => bootstrap(4200),
      },
    });
    await expect(readDesktopPrimaryBearerToken()).rejects.toThrow("Desktop endpoint changed");
    expect(peekCachedDesktopPrimaryBearerToken()).toBeNull();
    current = 4200;
    await expect(readDesktopPrimaryBearerToken()).resolves.toBe("rotated");
  });

  it("coalesces concurrent reads and caches non-empty tokens without caching blanks", async () => {
    let calls = 0;
    let nextToken = "   ";
    stubDesktopBridge(async () => {
      calls += 1;
      return nextToken;
    });

    await expect(readDesktopPrimaryBearerToken()).resolves.toBeNull();
    expect(peekCachedDesktopPrimaryBearerToken()).toBeNull();
    expect(calls).toBe(1);

    nextToken = "token-1";
    const [a, b] = await Promise.all([
      readDesktopPrimaryBearerToken(),
      readDesktopPrimaryBearerToken(),
    ]);
    expect(a).toBe("token-1");
    expect(b).toBe("token-1");
    expect(calls).toBe(2);
    expect(peekCachedDesktopPrimaryBearerToken()).toBe("token-1");
    await expect(readDesktopPrimaryBearerToken()).resolves.toBe("token-1");
    expect(calls).toBe(2);
  });

  it("prevents an older in-flight read from repopulating the cache after invalidation", async () => {
    const first = createDeferred<string>();
    const second = createDeferred<string>();
    let calls = 0;
    stubDesktopBridge(() => {
      calls += 1;
      return calls === 1 ? first.promise : second.promise;
    });

    const staleRead = readDesktopPrimaryBearerToken();
    invalidateDesktopPrimaryBearerToken();
    const freshRead = readDesktopPrimaryBearerToken();

    second.resolve("token-fresh");
    await expect(freshRead).resolves.toBe("token-fresh");
    first.resolve("token-stale");
    await expect(staleRead).resolves.toBe("token-stale");

    expect(peekCachedDesktopPrimaryBearerToken()).toBe("token-fresh");
    await expect(readDesktopPrimaryBearerToken()).resolves.toBe("token-fresh");
    expect(calls).toBe(2);
  });

  it("coalesces concurrent 401 refreshes and always fetches fresh on unconditional refresh", async () => {
    const refreshDeferred = createDeferred<string>();
    let calls = 0;
    stubDesktopBridge(() => {
      calls += 1;
      if (calls === 1) return Promise.resolve("token-1");
      if (calls === 2) return refreshDeferred.promise;
      return Promise.resolve("token-3");
    });

    await expect(readDesktopPrimaryBearerToken()).resolves.toBe("token-1");

    const r1 = refreshDesktopPrimaryBearerToken("token-1");
    const r2 = refreshDesktopPrimaryBearerToken("token-1");
    expect(calls).toBe(2);

    refreshDeferred.resolve("token-2");
    await expect(Promise.all([r1, r2])).resolves.toEqual(["token-2", "token-2"]);
    await expect(refreshDesktopPrimaryBearerToken("token-1")).resolves.toBe("token-2");
    expect(calls).toBe(2);

    invalidateDesktopPrimaryBearerToken("token-1");
    expect(peekCachedDesktopPrimaryBearerToken()).toBe("token-2");

    await expect(refreshDesktopPrimaryBearerToken()).resolves.toBe("token-3");
    expect(calls).toBe(3);
    expect(peekCachedDesktopPrimaryBearerToken()).toBe("token-3");
  });
});
