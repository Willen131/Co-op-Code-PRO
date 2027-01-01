import { EnvironmentId, OrchestrationV2ShellSnapshotJson } from "@coop-code/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { HttpClient, HttpClientResponse } from "effect/http";

import * as RemoteEnvironmentAuthorization from "../authorization/service.ts";
import type { PreparedConnection } from "../connection/model.ts";
import * as ManagedRelay from "../relay/managedRelay.ts";
import { v2ShellSnapshot } from "./orchestrationV2TestFixtures.ts";
import { fetchEnvironmentShellSnapshot } from "./shellSnapshotHttp.ts";

const encodeShellJson = Schema.encodeSync(OrchestrationV2ShellSnapshotJson);

const prepared = (
  httpAuthorization: PreparedConnection["httpAuthorization"] = null,
): PreparedConnection =>
  ({
    environmentId: EnvironmentId.make("env-shell-http"),
    httpBaseUrl: "http://127.0.0.1:4100",
    wsBaseUrl: "ws://127.0.0.1:4100",
    httpAuthorization,
    target: { environmentId: EnvironmentId.make("env-shell-http") },
  }) as unknown as PreparedConnection;

describe("fetchEnvironmentShellSnapshot", () => {
  it.effect("pairs eventLogId with resumeFrom on request URL and DPoP proof", () =>
    Effect.gen(function* () {
      const seenUrls: Array<string> = [];
      const signedUrls: Array<string> = [];
      const httpClient = HttpClient.make((request, url) =>
        Effect.sync(() => {
          seenUrls.push(url.toString());
          return HttpClientResponse.fromWeb(
            request,
            new Response(JSON.stringify({ resumable: true }), {
              status: 200,
              headers: { "content-type": "application/json" },
            }),
          );
        }),
      );
      const signer = ManagedRelay.ManagedRelayDpopSigner.of({
        thumbprint: Effect.succeed("thumbprint-1"),
        createProof: ({ url }) =>
          Effect.sync(() => {
            signedUrls.push(url);
            return "dpop-proof";
          }),
      });
      const remoteAuthorization = RemoteEnvironmentAuthorization.RemoteEnvironmentAuthorization.of({
        authorizeBearer: () => Effect.die("Unexpected bearer auth"),
        authorizeDpop: () => Effect.die("Unexpected ws dpop auth"),
        authorizeDirectDpop: () => Effect.die("Unexpected direct ws dpop auth"),
        authorizeDirectDpopHttp: () => Effect.die("Unexpected direct http dpop auth"),
        authorizeDpopHttp: () =>
          Effect.succeed({
            environmentId: EnvironmentId.make("env-shell-http"),
            label: "Test",
            httpBaseUrl: "http://127.0.0.1:4100",
            httpAuthorization: {
              _tag: "Dpop" as const,
              accessToken: "token-1",
              expiresAtEpochMs: 3_600_000,
            },
          }),
        rememberCheckedDescriptor: () => Effect.void,
        renewDpopBeforeExpiry: () => Effect.die("Unexpected renew"),
      });

      const answer = yield* fetchEnvironmentShellSnapshot({
        prepared: prepared({ _tag: "Dpop", accessToken: "token-1", expiresAtEpochMs: 3_600_000 }),
        signer: Option.some(signer),
        remoteAuthorization: Option.some(remoteAuthorization),
        omitIdleSubagents: true,
        resumeFrom: 42,
        eventLogId: " log-abc ",
      }).pipe(Effect.provideService(HttpClient.HttpClient, httpClient));

      expect(answer).toEqual({ resumable: true });
      expect(seenUrls).toHaveLength(1);
      const parsed = new URL(seenUrls[0]!);
      expect(parsed.searchParams.get("omitIdleSubagents")).toBe("1");
      expect(parsed.searchParams.get("resumeFrom")).toBe("42");
      expect(parsed.searchParams.get("eventLogId")).toBe("log-abc");
      expect(signedUrls).toEqual([seenUrls[0]!]);
    }),
  );

  it.effect("omits eventLogId when resumeFrom is absent and decodes snapshot eventLogId", () =>
    Effect.gen(function* () {
      const seenUrls: Array<string> = [];
      const snapshotJson = encodeShellJson({
        ...v2ShellSnapshot,
        eventLogId: "log-server-2",
        snapshotSequence: 9,
      });
      const httpClient = HttpClient.make((request, url) =>
        Effect.sync(() => {
          seenUrls.push(url.toString());
          return HttpClientResponse.fromWeb(
            request,
            new Response(JSON.stringify(snapshotJson), {
              status: 200,
              headers: { "content-type": "application/json" },
            }),
          );
        }),
      );

      const answer = yield* fetchEnvironmentShellSnapshot({
        prepared: prepared(),
        signer: Option.none(),
        eventLogId: "stale-log",
      }).pipe(Effect.provideService(HttpClient.HttpClient, httpClient));

      expect(new URL(seenUrls[0]!).searchParams.has("eventLogId")).toBe(false);
      expect("resumable" in answer).toBe(false);
      if (!("resumable" in answer)) {
        expect(answer.eventLogId).toBe("log-server-2");
        expect(answer.snapshotSequence).toBe(9);
      }
    }),
  );
});
