import {
  EnvironmentId,
  ORCHESTRATION_PROTOCOL_VERSION,
  type DesktopSshEnvironmentTarget,
} from "@coop-code/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Ref from "effect/Ref";

import * as ConnectionResolver from "./resolver.ts";
import * as ClientCapabilities from "../platform/capabilities.ts";
import * as RemoteEnvironmentAuthorization from "../authorization/service.ts";
import {
  BearerConnectionCredential,
  BearerConnectionProfile,
  type ConnectionCatalogEntry,
  DpopConnectionCredential,
  SshConnectionProfile,
  type ConnectionCredential,
  type ConnectionProfile,
} from "./catalog.ts";
import * as ConnectionCredentialStore from "./credentialStore.ts";
import {
  BearerConnectionTarget,
  ConnectionTransientError,
  ConnectionBlockedError,
  PrimaryConnectionTarget,
  SshConnectionTarget,
  type ConnectionTarget,
} from "./model.ts";
import * as ConnectionProfileStore from "./profileStore.ts";
import * as RpcHttp from "../rpc/http.ts";
import {
  PullRequestRoutingPermissions,
  pullRequestRoutingConnectionKey,
  makePullRequestRoutingPermissions,
} from "./pullRequestRoutingPermissions.ts";

const ENVIRONMENT_ID = EnvironmentId.make("environment-1");
const ENDPOINT = {
  httpBaseUrl: "https://environment.example.test",
  wsBaseUrl: "wss://environment.example.test",
};
const SSH_TARGET: DesktopSshEnvironmentTarget = {
  alias: "development",
  hostname: "development.example.test",
  username: "developer",
  port: 22,
};

function catalogEntry(
  target: ConnectionTarget,
  profile: Option.Option<ConnectionProfile> = Option.none(),
): ConnectionCatalogEntry {
  return { target, profile, enabled: true };
}

const makeDependencies = Effect.fn("TestConnectionResolver.makeDependencies")((options?: {
  readonly profiles?: ReadonlyArray<ConnectionProfile>;
  readonly profileStore?: ConnectionProfileStore.ConnectionProfileStore["Service"];
  readonly credentials?: ReadonlyArray<readonly [string, ConnectionCredential]>;
  readonly authorizeBearer?: RemoteEnvironmentAuthorization.RemoteEnvironmentAuthorization["Service"]["authorizeBearer"];
  readonly authorizeDpop?: RemoteEnvironmentAuthorization.RemoteEnvironmentAuthorization["Service"]["authorizeDpop"];
  readonly authorizeDirectDpop?: RemoteEnvironmentAuthorization.RemoteEnvironmentAuthorization["Service"]["authorizeDirectDpop"];
  readonly primaryBearerToken?: string;
  readonly primaryBearerFor?: ClientCapabilities.PrimaryEnvironmentAuth["Service"]["bearerTokenFor"];
  readonly mobileAccessOrigin?: string;
  readonly prepareSsh?: ClientCapabilities.SshEnvironmentGateway["Service"]["prepare"];
  readonly descriptorProtocolVersion?: number | null | undefined;
}) => {
  const profiles = new Map(
    (options?.profiles ?? []).map((profile) => [profile.connectionId, profile]),
  );
  const credentials = new Map(options?.credentials ?? []);

  const profileStore = ConnectionProfileStore.ConnectionProfileStore.of({
    get: (connectionId) => Effect.succeed(Option.fromNullishOr(profiles.get(connectionId))),
    put: (profile) => Effect.sync(() => void profiles.set(profile.connectionId, profile)),
    remove: (connectionId) => Effect.sync(() => void profiles.delete(connectionId)),
  });
  const credentialStore = ConnectionCredentialStore.ConnectionCredentialStore.of({
    get: (connectionId) => Effect.succeed(Option.fromNullishOr(credentials.get(connectionId))),
    put: (connectionId, credential) =>
      Effect.sync(() => void credentials.set(connectionId, credential)),
    remove: (connectionId) => Effect.sync(() => void credentials.delete(connectionId)),
  });
  const remote = RemoteEnvironmentAuthorization.RemoteEnvironmentAuthorization.of({
    authorizeBearer:
      options?.authorizeBearer ??
      ((input) =>
        Effect.succeed({
          environmentId: input.expectedEnvironmentId,
          label: "Authorized bearer environment",
          httpBaseUrl: input.httpBaseUrl,
          socketUrl: "wss://authorized.example.test/ws?wsTicket=bearer",
          httpAuthorization: {
            _tag: "Bearer" as const,
            token: input.bearerToken,
          },
        })),
    authorizeDpop:
      options?.authorizeDpop ??
      ((input) =>
        Effect.succeed({
          environmentId: input.expectedEnvironmentId,
          label: "Authorized relay environment",
          httpBaseUrl: ENDPOINT.httpBaseUrl,
          socketUrl: "wss://authorized.example.test/ws?wsTicket=dpop",
          httpAuthorization: {
            _tag: "Dpop" as const,
            accessToken: "dpop-access-token",
            expiresAtEpochMs: Number.MAX_SAFE_INTEGER,
          },
        })),
    authorizeDpopHttp: () => Effect.die("unused"),
    authorizeDirectDpop: options?.authorizeDirectDpop ?? (() => Effect.die("unused")),
    authorizeDirectDpopHttp: () => Effect.die("unused"),
    rememberCheckedDescriptor: () => Effect.void,
    renewDpopBeforeExpiry: () => Effect.die("unused"),
  });
  const ssh = ClientCapabilities.SshEnvironmentGateway.of({
    provision: () => Effect.die("unused"),
    prepare:
      options?.prepareSsh ??
      (() =>
        Effect.succeed({
          bootstrap: {
            target: SSH_TARGET,
            httpBaseUrl: "http://127.0.0.1:4010",
            wsBaseUrl: "ws://127.0.0.1:4010",
            pairingToken: null,
          },
          bearerToken: "ssh-bearer",
        })),
    disconnect: () => Effect.void,
  });

  const layerDependencies = Layer.mergeAll(
    RpcHttp.layerRemoteHttpClient((() =>
      Promise.resolve(
        Response.json({
          environmentId: ENVIRONMENT_ID,
          label: "Compatible environment",
          platform: { os: "linux", arch: "x64" },
          serverVersion: "0.0.0-test",
          ...(options?.descriptorProtocolVersion === undefined
            ? { orchestrationProtocolVersion: ORCHESTRATION_PROTOCOL_VERSION }
            : options.descriptorProtocolVersion === null
              ? {}
              : { orchestrationProtocolVersion: options.descriptorProtocolVersion }),
          capabilities: { repositoryIdentity: true },
        }),
      )) satisfies typeof fetch),
    Layer.succeed(
      ConnectionProfileStore.ConnectionProfileStore,
      options?.profileStore ?? profileStore,
    ),
    Layer.succeed(ConnectionCredentialStore.ConnectionCredentialStore, credentialStore),
    Layer.succeed(
      ClientCapabilities.PrimaryEnvironmentAuth,
      ClientCapabilities.PrimaryEnvironmentAuth.of({
        bearerToken: Effect.succeed(Option.fromNullishOr(options?.primaryBearerToken)),
        ...(options?.primaryBearerFor ? { bearerTokenFor: options.primaryBearerFor } : {}),
        ...(options?.mobileAccessOrigin ? { mobileAccessOrigin: options.mobileAccessOrigin } : {}),
      }),
    ),
    Layer.succeed(
      ClientCapabilities.ClientPresentation,
      ClientCapabilities.ClientPresentation.of({
        metadata: { label: "Test Client", deviceType: "desktop", surface: "web" },
      }),
    ),
    Layer.succeed(RemoteEnvironmentAuthorization.RemoteEnvironmentAuthorization, remote),
    Layer.succeed(ClientCapabilities.SshEnvironmentGateway, ssh),
  );

  return Effect.succeed(ConnectionResolver.layer.pipe(Layer.provide(layerDependencies)));
});

describe("ConnectionResolver", () => {
  it.effect.each(["success", "authentication", "permission"] as const)(
    "keeps the prepared lease and ticket on the same credential after %s",
    (outcome) =>
      Effect.gen(function* () {
        const target = new PrimaryConnectionTarget({
          environmentId: ENVIRONMENT_ID,
          label: "Primary",
          httpBaseUrl: "http://127.0.0.1:3777",
          wsBaseUrl: "ws://127.0.0.1:3777",
        });
        const reads: (string | undefined)[] = [];
        const offered: string[] = [];
        const dependencies = yield* makeDependencies({
          primaryBearerFor: (requested, rejected) =>
            Effect.sync(() => {
              expect(requested).toBe(target);
              reads.push(rejected);
              return Option.some(rejected === undefined ? "old" : "new");
            }),
          authorizeBearer: ({ bearerToken }) => {
            offered.push(bearerToken);
            if (outcome === "success" && bearerToken === "new") {
              return Effect.succeed({
                environmentId: target.environmentId,
                label: target.label,
                httpBaseUrl: target.httpBaseUrl,
                socketUrl: target.wsBaseUrl + "/ws?wsTicket=new",
                httpAuthorization: { _tag: "Bearer" as const, token: bearerToken },
              });
            }
            return Effect.fail(
              new ConnectionBlockedError({
                reason: outcome === "permission" ? "permission" : "authentication",
                detail: "refused",
              }),
            );
          },
        });
        const resolver = yield* ConnectionResolver.ConnectionResolver.pipe(
          Effect.provide(dependencies),
        );
        const result = yield* Effect.result(resolver.prepare(catalogEntry(target)));
        if (outcome === "success") {
          expect(result).toMatchObject({
            _tag: "Success",
            success: {
              httpAuthorization: { _tag: "Bearer", token: "new" },
              socketUrl: expect.stringContaining("wsTicket=new"),
            },
          });
        } else {
          expect(result).toMatchObject({ _tag: "Failure", failure: { reason: outcome } });
        }
        expect(reads).toEqual(outcome === "permission" ? [undefined] : [undefined, "old"]);
        expect(offered).toEqual(outcome === "permission" ? ["old"] : ["old", "new"]);
      }),
  );

  it.effect("blocks an old host during discovery before opening orchestration RPC", () =>
    Effect.gen(function* () {
      const layerBroker = yield* makeDependencies({ descriptorProtocolVersion: null });
      const broker = yield* ConnectionResolver.ConnectionResolver.pipe(Effect.provide(layerBroker));
      const target = new PrimaryConnectionTarget({
        environmentId: ENVIRONMENT_ID,
        label: "Primary",
        httpBaseUrl: "http://127.0.0.1:3777",
        wsBaseUrl: "ws://127.0.0.1:3777",
      });

      const error = yield* Effect.flip(broker.prepare(catalogEntry(target)));

      expect(error).toMatchObject({ reason: "unsupported" });
      expect(error.message).toContain("Update Co-op Code on Compatible environment");
    }),
  );

  it.effect("prepares a primary environment without remote capabilities", () =>
    Effect.gen(function* () {
      const layerBroker = yield* makeDependencies();
      const broker = yield* ConnectionResolver.ConnectionResolver.pipe(Effect.provide(layerBroker));
      const target = new PrimaryConnectionTarget({
        environmentId: ENVIRONMENT_ID,
        label: "Primary",
        httpBaseUrl: "http://127.0.0.1:3777",
        wsBaseUrl: "ws://127.0.0.1:3777",
      });

      expect(yield* broker.prepare(catalogEntry(target))).toEqual({
        environmentId: ENVIRONMENT_ID,
        label: "Primary",
        httpBaseUrl: "http://127.0.0.1:3777",
        socketUrl:
          "ws://127.0.0.1:3777/ws?clientSurface=web&clientDeviceType=desktop&connectionMethod=direct&orchestrationProtocol=2&clientCapabilities=settingsSecretReferences",
        httpAuthorization: null,
        target,
        // The shell reads the server's build and shell flags here before the socket opens.
        descriptor: {
          environmentId: ENVIRONMENT_ID,
          label: "Compatible environment",
          platform: { os: "linux", arch: "x64" },
          serverVersion: "0.0.0-test",
          orchestrationProtocolVersion: ORCHESTRATION_PROTOCOL_VERSION,
          capabilities: { repositoryIdentity: true },
        },
      });
    }),
  );

  it.effect("prepares the mobile browser's same-origin secure socket and rejects other hosts", () =>
    Effect.gen(function* () {
      const origin = "https://computer.example.ts.net";
      const layerBroker = yield* makeDependencies({ mobileAccessOrigin: origin });
      const broker = yield* ConnectionResolver.ConnectionResolver.pipe(Effect.provide(layerBroker));
      const target = new PrimaryConnectionTarget({
        environmentId: ENVIRONMENT_ID,
        label: "Primary",
        httpBaseUrl: origin,
        wsBaseUrl: "wss://computer.example.ts.net/",
      });

      const prepared = yield* broker.prepare(catalogEntry(target));
      expect(new URL(prepared.socketUrl).origin).toBe("wss://computer.example.ts.net");
      expect(prepared.httpAuthorization).toBeNull();
      for (const wsBaseUrl of ["ws://computer.example.ts.net/", "wss://other.example.ts.net/"]) {
        const other = new PrimaryConnectionTarget({ ...target, wsBaseUrl });
        const error = yield* Effect.flip(broker.prepare(catalogEntry(other)));
        expect(error.reason).toBe("configuration");
      }
    }),
  );

  it.effect("offers and updates a saved SSH bearer token across prepare and prepareForUpdate", () =>
    Effect.gen(function* () {
      const offeredTokens = yield* Ref.make<ReadonlyArray<string | undefined>>([]);
      const target = new SshConnectionTarget({
        environmentId: ENVIRONMENT_ID,
        label: "SSH",
        connectionId: "ssh-1",
      });
      const profile = new SshConnectionProfile({
        connectionId: "ssh-1",
        environmentId: ENVIRONMENT_ID,
        label: "SSH",
        target: SSH_TARGET,
      });
      const layerBroker = yield* makeDependencies({
        credentials: [["ssh-1", new BearerConnectionCredential({ token: "revoked-token" })]],
        // The host accepts only the token it paired last; anything else pairs again.
        prepareSsh: (input) =>
          Ref.update(offeredTokens, (tokens) => [...tokens, input.bearerToken]).pipe(
            Effect.as({
              bootstrap: {
                target: input.target,
                httpBaseUrl: "http://127.0.0.1:4010",
                wsBaseUrl: "ws://127.0.0.1:4010",
                pairingToken: null,
              },
              bearerToken: "paired-token",
            }),
          ),
      });
      const broker = yield* ConnectionResolver.ConnectionResolver.pipe(Effect.provide(layerBroker));
      const entry = catalogEntry(target, Option.some(profile));

      const prepared = yield* broker.prepare(entry);
      expect(prepared).toMatchObject({
        environmentId: ENVIRONMENT_ID,
        httpBaseUrl: "http://127.0.0.1:4010",
        httpAuthorization: { _tag: "Bearer", token: "paired-token" },
        target,
      });
      const forUpdate = yield* broker.prepareForUpdate(entry);
      expect(forUpdate.prepared.httpAuthorization).toEqual({
        _tag: "Bearer",
        token: "paired-token",
      });
      expect(yield* Ref.get(offeredTokens)).toEqual(["revoked-token", "paired-token"]);
    }),
  );

  it.effect.each(["unchanged", "changed", "revocation-failed"] as const)(
    "handles %s SSH routing consent before updating the saved profile",
    (scenario) =>
      Effect.gen(function* () {
        const calls: string[] = [];
        const target = new SshConnectionTarget({
          environmentId: ENVIRONMENT_ID,
          label: "SSH",
          connectionId: "ssh-1",
        });
        const profile = new SshConnectionProfile({
          connectionId: target.connectionId,
          environmentId: ENVIRONMENT_ID,
          label: "SSH",
          target: SSH_TARGET,
        });
        const entry = catalogEntry(target, Option.some(profile));
        const preparedTarget =
          scenario === "unchanged"
            ? SSH_TARGET
            : { ...SSH_TARGET, hostname: "replacement.example.test" };
        const failure = new ConnectionTransientError({
          reason: "remote-unavailable",
          detail: "Could not persist routing consent.",
        });
        const permissions = yield* makePullRequestRoutingPermissions({
          read: Effect.succeed([
            {
              environmentId: ENVIRONMENT_ID,
              connectionKey: pullRequestRoutingConnectionKey(entry)!,
              permission: "read-write",
            },
          ]),
          write: () =>
            Effect.sync(() => {
              calls.push("revoke");
            }).pipe(
              Effect.andThen(scenario === "revocation-failed" ? Effect.fail(failure) : Effect.void),
            ),
        });
        let savedProfile: ConnectionProfile = profile;
        const layerBroker = yield* makeDependencies({
          profileStore: {
            get: () => Effect.sync(() => Option.some(savedProfile)),
            put: (value) =>
              Effect.sync(() => {
                calls.push("profile");
                savedProfile = value;
              }),
            remove: () => Effect.die("unused"),
          },
          prepareSsh: () =>
            Effect.succeed({
              bootstrap: {
                target: preparedTarget,
                httpBaseUrl: "http://127.0.0.1:4010",
                wsBaseUrl: "ws://127.0.0.1:4010",
                pairingToken: null,
              },
              bearerToken: "ssh-bearer",
            }),
          authorizeBearer: (input) =>
            Effect.sync(() => {
              calls.push("authorize");
              return {
                environmentId: input.expectedEnvironmentId,
                label: "SSH",
                httpBaseUrl: input.httpBaseUrl,
                socketUrl: "ws://127.0.0.1:4010/ws?wsTicket=ssh",
                httpAuthorization: { _tag: "Bearer" as const, token: input.bearerToken },
              };
            }),
        });
        const broker = yield* ConnectionResolver.ConnectionResolver.pipe(
          Effect.provide(layerBroker),
        );
        const prepare = broker
          .prepare(entry)
          .pipe(Effect.provideService(PullRequestRoutingPermissions, permissions));
        if (scenario === "revocation-failed") {
          expect(yield* Effect.flip(prepare)).toBe(failure);
          expect(savedProfile).toBe(profile);
          expect(calls).toEqual(["revoke"]);
          expect(yield* permissions.get(entry)).toBe("read-write");
        } else if (scenario === "changed") {
          yield* prepare;
          expect(savedProfile).toEqual(
            new SshConnectionProfile({ ...profile, target: preparedTarget }),
          );
          expect(calls).toEqual(["revoke", "profile", "authorize"]);
          expect(yield* permissions.get(entry)).toBe("off");
        } else {
          yield* prepare;
          expect(savedProfile).toBe(profile);
          expect(calls).toEqual(["authorize"]);
          expect(yield* permissions.get(entry)).toBe("read-write");
        }
      }),
  );

  it.effect("prepares LAN and custom domain bearer and direct DPoP targets", () =>
    Effect.gen(function* () {
      const lanTarget = new BearerConnectionTarget({
        environmentId: ENVIRONMENT_ID,
        label: "Office LAN",
        connectionId: "bearer:lan",
      });
      const lanProfile = new BearerConnectionProfile({
        connectionId: lanTarget.connectionId,
        environmentId: ENVIRONMENT_ID,
        label: "Office LAN",
        httpBaseUrl: "http://192.168.1.42:3773/",
        wsBaseUrl: "ws://192.168.1.42:3773/",
      });
      const learnedLanTarget = new BearerConnectionTarget({
        environmentId: ENVIRONMENT_ID,
        label: "Office LAN",
        connectionId: `learned:${ENVIRONMENT_ID}:http://192.168.1.43:3773@${lanTarget.connectionId}`,
      });
      const learnedLanProfile = new BearerConnectionProfile({
        connectionId: learnedLanTarget.connectionId,
        environmentId: ENVIRONMENT_ID,
        label: "Office LAN",
        httpBaseUrl: "http://192.168.1.43:3773/",
        wsBaseUrl: "ws://192.168.1.43:3773/",
        learned: true,
      });
      const domainTarget = new BearerConnectionTarget({
        environmentId: ENVIRONMENT_ID,
        label: "Custom Domain",
        connectionId: "bearer:domain",
      });
      const domainProfile = new BearerConnectionProfile({
        connectionId: domainTarget.connectionId,
        environmentId: ENVIRONMENT_ID,
        label: "Custom Domain",
        httpBaseUrl: "https://coop.example.com/",
        wsBaseUrl: "wss://coop.example.com/",
      });
      const directDpopCalls: Array<{
        readonly connectionId: string;
        readonly httpBaseUrl: string;
      }> = [];
      const layerBroker = yield* makeDependencies({
        profiles: [lanProfile, domainProfile],
        credentials: [
          [lanTarget.connectionId, new BearerConnectionCredential({ token: "lan-token" })],
          [
            domainTarget.connectionId,
            new DpopConnectionCredential({
              accessToken: "domain-dpop",
              expiresAtEpochMs: Number.MAX_SAFE_INTEGER,
            }),
          ],
        ],
        authorizeDirectDpop: (input) => {
          directDpopCalls.push({
            connectionId: input.connectionId,
            httpBaseUrl: input.httpBaseUrl,
          });
          return Effect.succeed({
            environmentId: input.expectedEnvironmentId,
            label: "Domain Host",
            httpBaseUrl: input.httpBaseUrl,
            socketUrl: `${input.wsBaseUrl}ws?wsTicket=dpop`,
            httpAuthorization: {
              _tag: "Dpop" as const,
              accessToken: "domain-dpop",
              expiresAtEpochMs: Number.MAX_SAFE_INTEGER,
              directConnection: {
                connectionId: input.connectionId,
                httpBaseUrl: input.httpBaseUrl,
              },
            },
          });
        },
      });
      const broker = yield* ConnectionResolver.ConnectionResolver.pipe(Effect.provide(layerBroker));

      const lanPrepared = yield* broker.prepare(catalogEntry(lanTarget));
      expect(lanPrepared.httpBaseUrl).toBe("http://192.168.1.42:3773/");
      expect(lanPrepared.httpAuthorization).toEqual({ _tag: "Bearer", token: "lan-token" });

      const learnedPrepared = yield* broker.prepare(
        catalogEntry(learnedLanTarget, Option.some(learnedLanProfile)),
      );
      expect(learnedPrepared.httpBaseUrl).toBe("http://192.168.1.43:3773/");
      expect(learnedPrepared.httpAuthorization).toEqual({ _tag: "Bearer", token: "lan-token" });

      const domainPrepared = yield* broker.prepare(catalogEntry(domainTarget));
      expect(domainPrepared.httpBaseUrl).toBe("https://coop.example.com/");
      expect(domainPrepared.httpAuthorization).toMatchObject({
        _tag: "Dpop",
        accessToken: "domain-dpop",
      });
      expect(directDpopCalls).toEqual([
        { connectionId: "bearer:domain", httpBaseUrl: "https://coop.example.com/" },
      ]);

      const missingCredTarget = new BearerConnectionTarget({
        environmentId: ENVIRONMENT_ID,
        label: "Missing Cred",
        connectionId: "bearer:missing-cred",
      });
      const missingCredProfile = new BearerConnectionProfile({
        connectionId: missingCredTarget.connectionId,
        environmentId: ENVIRONMENT_ID,
        label: "Missing Cred",
        httpBaseUrl: "https://missing.example.com/",
        wsBaseUrl: "wss://missing.example.com/",
      });
      expect(
        yield* Effect.flip(
          broker.prepare(catalogEntry(missingCredTarget, Option.some(missingCredProfile))),
        ),
      ).toMatchObject({ reason: "authentication" });
    }),
  );

  it.effect(
    "prepares same-origin LAN and custom domain primary targets and rejects mismatched sockets",
    () =>
      Effect.gen(function* () {
        const layerBroker = yield* makeDependencies();
        const broker = yield* ConnectionResolver.ConnectionResolver.pipe(
          Effect.provide(layerBroker),
        );
        const lanPrimary = new PrimaryConnectionTarget({
          environmentId: ENVIRONMENT_ID,
          label: "LAN Primary",
          httpBaseUrl: "http://192.168.1.20:3773",
          wsBaseUrl: "ws://192.168.1.20:3773",
        });
        const domainPrimary = new PrimaryConnectionTarget({
          environmentId: ENVIRONMENT_ID,
          label: "Domain Primary",
          httpBaseUrl: "https://coop.example.com",
          wsBaseUrl: "wss://coop.example.com",
        });

        expect(new URL((yield* broker.prepare(catalogEntry(lanPrimary))).socketUrl).origin).toBe(
          "ws://192.168.1.20:3773",
        );
        expect(new URL((yield* broker.prepare(catalogEntry(domainPrimary))).socketUrl).origin).toBe(
          "wss://coop.example.com",
        );
        for (const bad of [
          new PrimaryConnectionTarget({ ...domainPrimary, wsBaseUrl: "ws://coop.example.com" }),
          new PrimaryConnectionTarget({ ...domainPrimary, wsBaseUrl: "wss://evil.example.com" }),
        ]) {
          expect(yield* Effect.flip(broker.prepare(catalogEntry(bad)))).toMatchObject({
            reason: "configuration",
          });
        }
      }),
  );
});
