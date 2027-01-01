import { ClientCapabilities } from "@coop-code/client-runtime/platform";
import { layerRemoteHttpClient } from "@coop-code/client-runtime/rpc";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import {
  FetchHttpClient,
  HttpClient,
  HttpClientError,
  HttpClientRequest,
  type HttpClientResponse,
} from "effect/http";

import {
  invalidateDesktopPrimaryBearerToken,
  matchesDesktopPrimary,
  peekCachedDesktopPrimaryBearerToken,
  readDesktopPrimaryBearerToken,
  refreshDesktopPrimaryBearerToken,
} from "./desktopAuth";
import { isLoopbackHostname, resolvePrimaryEnvironmentHttpUrl } from "./target";

function hasDesktopBridge(): boolean {
  return typeof window !== "undefined" && window.desktopBridge !== undefined;
}

function isSameOriginBrowserPrimary(): boolean {
  if (
    typeof window === "undefined" ||
    window.desktopBridge !== undefined ||
    !window.location.origin.startsWith("http")
  ) {
    return false;
  }

  return new URL(resolvePrimaryEnvironmentHttpUrl("/")).origin === window.location.origin;
}

function readRequestBearerToken(request: HttpClientRequest.HttpClientRequest): string | null {
  const header = request.headers.authorization;
  if (typeof header !== "string") {
    return null;
  }
  const match = /^Bearer\s+(\S+)$/iu.exec(header.trim());
  return match?.[1] ?? null;
}

function isReplayableRequest(request: HttpClientRequest.HttpClientRequest): boolean {
  return request.body._tag !== "Stream";
}

function verifyScopedEndpoint(request: HttpClientRequest.HttpClientRequest) {
  const url = URL.parse(request.url);
  if (!url || !isLoopbackHostname(url.hostname)) return false;
  const bridge = globalThis.window?.desktopBridge;
  // Legacy single-environment bridges have no topology snapshot.
  return !bridge?.getLocalEnvironmentBootstraps?.().length || matchesDesktopPrimary(url.href);
}

function retiredEndpoint(request: HttpClientRequest.HttpClientRequest) {
  return Effect.fail(
    new HttpClientError.HttpClientError({
      reason: new HttpClientError.TransportError({
        request,
        cause: new Error("Desktop endpoint changed."),
      }),
    }),
  );
}

function loadBearerTokenForRequest(
  request: HttpClientRequest.HttpClientRequest,
  load: () => Promise<string | null>,
): Effect.Effect<string | null, HttpClientError.HttpClientError> {
  return Effect.tryPromise({
    try: load,
    catch: (cause) =>
      new HttpClientError.HttpClientError({
        reason: new HttpClientError.TransportError({ request, cause }),
      }),
  });
}

const retryDesktopPrimary401 = Effect.fn("PrimaryEnvironmentHttpLayer.retryDesktopPrimary401")(
  function* (
    client: HttpClient.HttpClient,
    request: HttpClientRequest.HttpClientRequest,
    firstResponse: HttpClientResponse.HttpClientResponse,
    usedToken: string | null,
  ) {
    if (firstResponse.status !== 401 || !hasDesktopBridge() || !isReplayableRequest(request)) {
      return firstResponse;
    }
    const freshToken = yield* loadBearerTokenForRequest(request, () =>
      refreshDesktopPrimaryBearerToken(usedToken),
    ).pipe(Effect.orElseSucceed(() => null));
    if (
      freshToken === null ||
      freshToken !== peekCachedDesktopPrimaryBearerToken() ||
      !verifyScopedEndpoint(request)
    ) {
      invalidateDesktopPrimaryBearerToken(usedToken);
      return firstResponse;
    }
    const retryResponse = yield* client.execute(HttpClientRequest.bearerToken(request, freshToken));
    if (retryResponse.status === 401) {
      invalidateDesktopPrimaryBearerToken(freshToken);
    }
    return retryResponse;
  },
);

const passThroughRequest = (
  request: HttpClientRequest.HttpClientRequest,
): Effect.Effect<HttpClientRequest.HttpClientRequest, HttpClientError.HttpClientError> =>
  Effect.succeed(request);

function withPrimaryBearerToken(client: HttpClient.HttpClient): HttpClient.HttpClient {
  return HttpClient.makeWith(
    (requestEffect) =>
      Effect.flatMap(requestEffect, (request) =>
        Effect.gen(function* () {
          const usedToken = yield* loadBearerTokenForRequest(
            request,
            readDesktopPrimaryBearerToken,
          );
          if (
            usedToken &&
            (usedToken !== peekCachedDesktopPrimaryBearerToken() || !verifyScopedEndpoint(request))
          ) {
            return yield* retiredEndpoint(request);
          }
          const firstRequest = usedToken
            ? HttpClientRequest.bearerToken(request, usedToken)
            : request;
          const firstResponse = yield* client.execute(firstRequest);
          return yield* retryDesktopPrimary401(client, request, firstResponse, usedToken);
        }),
      ),
    passThroughRequest,
  );
}

/** Retries desktop primary HTTP requests (including WS ticket minting) once on 401 after refreshing the bearer token. */
export function withDesktopPrimaryBearerRetry(
  client: HttpClient.HttpClient,
): HttpClient.HttpClient {
  return HttpClient.makeWith(
    (requestEffect) =>
      Effect.flatMap(requestEffect, (request) =>
        Effect.gen(function* () {
          const target = yield* ClientCapabilities.PrimaryBearerTarget;
          const usedToken = readRequestBearerToken(request);
          if (target && usedToken) {
            // The resolver owns the one retry and updates the lease atomically.
            if (
              !matchesDesktopPrimary(request.url, target.wsBaseUrl) ||
              usedToken !== peekCachedDesktopPrimaryBearerToken()
            ) {
              return yield* retiredEndpoint(request);
            }
            const response = yield* client.execute(request);
            if (response.status === 401) invalidateDesktopPrimaryBearerToken(usedToken);
            return response;
          }
          if (
            usedToken !== null &&
            usedToken === peekCachedDesktopPrimaryBearerToken() &&
            !matchesDesktopPrimary(request.url)
          )
            return yield* retiredEndpoint(request);
          const firstResponse = yield* client.execute(request);
          if (
            firstResponse.status !== 401 ||
            !hasDesktopBridge() ||
            usedToken === null ||
            !matchesDesktopPrimary(request.url)
          )
            return firstResponse;
          return yield* retryDesktopPrimary401(client, request, firstResponse, usedToken);
        }),
      ),
    passThroughRequest,
  );
}

export function layerForCurrentOrigin() {
  return Layer.unwrap(
    Effect.sync(() => {
      const layerBase = layerRemoteHttpClient(globalThis.fetch);
      if (isSameOriginBrowserPrimary()) {
        return Layer.merge(
          layerBase,
          Layer.succeed(FetchHttpClient.RequestInit, { credentials: "include" }),
        );
      }

      const layerBearerClient = Layer.effect(
        HttpClient.HttpClient,
        Effect.map(HttpClient.HttpClient, withPrimaryBearerToken),
      ).pipe(Layer.provide(layerBase));

      return Layer.merge(
        layerBearerClient,
        Layer.succeed(FetchHttpClient.RequestInit, { credentials: "omit" }),
      );
    }),
  );
}

export const layer = layerForCurrentOrigin();
