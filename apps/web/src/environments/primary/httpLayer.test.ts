import { PRIMARY_LOCAL_ENVIRONMENT_ID, type DesktopBridge } from "@coop-code/contracts";
import { afterEach, describe, expect, it, vi } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http";

import {
  __resetDesktopPrimaryAuthForTests,
  peekCachedDesktopPrimaryBearerToken,
  readDesktopPrimaryBearerToken,
} from "./desktopAuth";
import * as PrimaryEnvironmentHttpLayer from "./httpLayer";

function createSignal<A>() {
  let resolve!: (value: A) => void;
  const promise = new Promise<A>((complete) => {
    resolve = complete;
  });
  return { promise, resolve };
}

describe("primary environment HTTP layer", { concurrent: false }, () => {
  afterEach(() => {
    __resetDesktopPrimaryAuthForTests();
    Reflect.deleteProperty(globalThis, "window");
    vi.unstubAllGlobals();
  });

  it.effect("uses cookie credentials for browser primary environments", () => {
    const fetchMock = vi.fn().mockResolvedValue(new Response(null, { status: 200 }));
    vi.stubGlobal("fetch", fetchMock);
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: {
        location: {
          href: "http://127.0.0.1:3773/settings",
          origin: "http://127.0.0.1:3773",
        },
      },
    });

    return Effect.gen(function* () {
      yield* HttpClient.get("http://127.0.0.1:3773/api/auth/session");

      const request = new Request(fetchMock.mock.calls[0]?.[0], fetchMock.mock.calls[0]?.[1]);
      expect(request.credentials).toBe("include");
      expect(request.headers.get("authorization")).toBeNull();
    }).pipe(Effect.provide(PrimaryEnvironmentHttpLayer.layerForCurrentOrigin()));
  });

  it.effect("uses bearer auth without cookies for desktop-managed primaries", () => {
    const requested = createSignal<void>();
    const bearerToken = createSignal<string>();
    const fetchMock = vi.fn().mockResolvedValue(new Response(null, { status: 200 }));
    vi.stubGlobal("fetch", fetchMock);
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: {
        location: { origin: "coop-code://app" },
        desktopBridge: {
          getLocalEnvironmentBootstrap: () => ({
            label: "Local environment",
            httpBaseUrl: "http://127.0.0.1:3773",
            wsBaseUrl: "ws://127.0.0.1:3773",
            bootstrapToken: "desktop-bootstrap-token",
          }),
          getLocalEnvironmentBearerToken: () => {
            requested.resolve(undefined);
            return bearerToken.promise;
          },
        } as unknown as DesktopBridge,
      },
    });

    return Effect.gen(function* () {
      const requestFiber = yield* HttpClient.get(
        "http://127.0.0.1:3773/api/connect/link-state",
      ).pipe(Effect.forkChild);
      yield* Effect.promise(() => requested.promise);
      expect(fetchMock).not.toHaveBeenCalled();
      bearerToken.resolve("desktop-bearer-token");
      yield* Fiber.join(requestFiber);

      const request = new Request(fetchMock.mock.calls[0]?.[0], fetchMock.mock.calls[0]?.[1]);
      expect(request.credentials).not.toBe("include");
      expect(request.headers.get("authorization")).toBe("Bearer desktop-bearer-token");
    }).pipe(Effect.provide(PrimaryEnvironmentHttpLayer.layerForCurrentOrigin()));
  });

  it.effect("refreshes the desktop bearer token and retries once on HTTP 401", () => {
    let activeToken = "stale-token";
    let tokenReads = 0;
    const seenAuthHeaders: Array<string | null> = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const request = new Request(input, init);
      const auth = request.headers.get("authorization");
      seenAuthHeaders.push(auth);
      if (auth === "Bearer fresh-token") {
        return new Response("ok", { status: 200 });
      }
      activeToken = "fresh-token";
      return new Response("unauthorized", { status: 401 });
    });
    vi.stubGlobal("fetch", fetchMock);
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: {
        location: { origin: "coop-code://app" },
        desktopBridge: {
          getLocalEnvironmentEnabled: () => true,
          getLocalEnvironmentBootstraps: () => [
            {
              id: PRIMARY_LOCAL_ENVIRONMENT_ID,
              label: "Local",
              httpBaseUrl: "http://127.0.0.1:3773",
              wsBaseUrl: "ws://127.0.0.1:3773",
            },
          ],
          getLocalEnvironmentBearerToken: async () => {
            tokenReads += 1;
            return activeToken;
          },
        } as unknown as DesktopBridge,
      },
    });

    return Effect.gen(function* () {
      const response = yield* HttpClient.get("http://127.0.0.1:3773/api/auth/session");
      expect(response.status).toBe(200);
      expect(seenAuthHeaders).toEqual(["Bearer stale-token", "Bearer fresh-token"]);
      expect(tokenReads).toBe(2);
      expect(peekCachedDesktopPrimaryBearerToken()).toBe("fresh-token");
    }).pipe(Effect.provide(PrimaryEnvironmentHttpLayer.layerForCurrentOrigin()));
  });

  it.effect(
    "stops after one 401 retry and invalidates cache when the token is still rejected",
    () => {
      let tokenReads = 0;
      const fetchMock = vi.fn(async () => new Response("unauthorized", { status: 401 }));
      vi.stubGlobal("fetch", fetchMock);
      Object.defineProperty(globalThis, "window", {
        configurable: true,
        value: {
          location: { origin: "coop-code://app" },
          desktopBridge: {
            getLocalEnvironmentEnabled: () => true,
            getLocalEnvironmentBootstraps: () => [],
            getLocalEnvironmentBearerToken: async () => {
              tokenReads += 1;
              return tokenReads === 1 ? "token-1" : "token-2";
            },
          } as unknown as DesktopBridge,
        },
      });

      return Effect.gen(function* () {
        const response = yield* HttpClient.get("http://127.0.0.1:3773/api/auth/session");
        expect(response.status).toBe(401);
        expect(fetchMock).toHaveBeenCalledTimes(2);
        expect(peekCachedDesktopPrimaryBearerToken()).toBeNull();
      }).pipe(Effect.provide(PrimaryEnvironmentHttpLayer.layerForCurrentOrigin()));
    },
  );

  it.effect.each(["same", "moved"] as const)(
    "coalesces simultaneous desktop 401s when the endpoint is %s",
    (mode) => {
      const origin = "http://127.0.0.1:4110";
      let port = 4110;
      let reads = 0;
      const seen: string[] = [];
      vi.stubGlobal("window", {
        location: new URL(origin),
        desktopBridge: {
          getLocalEnvironmentBootstraps: () => [
            {
              id: PRIMARY_LOCAL_ENVIRONMENT_ID,
              label: "Local",
              httpBaseUrl: "http://127.0.0.1:" + port,
              wsBaseUrl: "ws://127.0.0.1:" + port,
            },
          ],
          getLocalEnvironmentBearerToken: async () => {
            if (++reads === 1) return "old";
            if (mode === "moved") port = 4111;
            return "new";
          },
        },
      });
      const pending = createSignal<void>();
      vi.stubGlobal("fetch", async (input: RequestInfo | URL, init?: RequestInit) => {
        const request = new Request(input, init);
        const auth = request.headers.get("authorization");
        if (request.url !== origin + "/api/auth/session" || auth === null)
          throw Error("unexpected request");
        seen.push(auth);
        if (auth === "Bearer new") return new Response(null, { status: 200 });
        if (seen.length === 4) pending.resolve(undefined);
        await pending.promise;
        return new Response(null, { status: 401 });
      });
      return Effect.gen(function* () {
        const responses = yield* Effect.all(
          Array.from({ length: 4 }, () => HttpClient.get(origin + "/api/auth/session")),
          { concurrency: "unbounded" },
        );
        expect(reads).toBe(2);
        expect(responses.map((r) => r.status)).toEqual(Array(4).fill(mode === "same" ? 200 : 401));
        expect(seen.slice(0, 4)).toEqual(Array(4).fill("Bearer old"));
        expect(seen.slice(4)).toEqual(mode === "same" ? Array(4).fill("Bearer new") : []);
      }).pipe(Effect.provide(PrimaryEnvironmentHttpLayer.layerForCurrentOrigin()));
    },
  );

  it.effect(
    "retries desktop primary WS ticket 401 via withDesktopPrimaryBearerRetry without touching other origins",
    () => {
      let currentToken = "token-old";
      Object.defineProperty(globalThis, "window", {
        configurable: true,
        value: {
          location: { origin: "coop-code://app" },
          desktopBridge: {
            getLocalEnvironmentEnabled: () => true,
            getLocalEnvironmentBootstraps: () => [
              {
                id: PRIMARY_LOCAL_ENVIRONMENT_ID,
                label: "Local",
                httpBaseUrl: "http://127.0.0.1:3773",
                wsBaseUrl: "ws://127.0.0.1:3773",
              },
            ],
            getLocalEnvironmentBearerToken: async () => currentToken,
          } as unknown as DesktopBridge,
        },
      });

      const seen: Array<{ readonly url: string; readonly auth: string | undefined }> = [];
      const baseClient = HttpClient.make((request) =>
        Effect.sync(() => {
          const auth = request.headers.authorization;
          seen.push({ url: request.url, auth });
          if (request.url.includes(":3773") && auth === "Bearer token-old") {
            currentToken = "token-rotated";
            return HttpClientResponse.fromWeb(request, new Response(null, { status: 401 }));
          }
          if (request.url.includes(":3773") && auth === "Bearer token-rotated") {
            return HttpClientResponse.fromWeb(request, new Response(null, { status: 200 }));
          }
          return HttpClientResponse.fromWeb(request, new Response(null, { status: 401 }));
        }),
      );
      const client = PrimaryEnvironmentHttpLayer.withDesktopPrimaryBearerRetry(baseClient);

      return Effect.gen(function* () {
        yield* Effect.promise(readDesktopPrimaryBearerToken);
        const wsTicket = yield* client.execute(
          HttpClientRequest.post("http://127.0.0.1:3773/api/auth/websocket-ticket/rpc").pipe(
            HttpClientRequest.bearerToken("token-old"),
          ),
        );
        expect(wsTicket.status).toBe(200);

        const secondaryWsl = yield* client.execute(
          HttpClientRequest.post("http://127.0.0.1:4000/api/auth/websocket-ticket/rpc").pipe(
            HttpClientRequest.bearerToken("wsl-token"),
          ),
        );
        expect(secondaryWsl.status).toBe(401);
        expect(seen).toEqual([
          { url: "http://127.0.0.1:3773/api/auth/websocket-ticket/rpc", auth: "Bearer token-old" },
          {
            url: "http://127.0.0.1:3773/api/auth/websocket-ticket/rpc",
            auth: "Bearer token-rotated",
          },
          { url: "http://127.0.0.1:4000/api/auth/websocket-ticket/rpc", auth: "Bearer wsl-token" },
        ]);
      });
    },
  );
});
