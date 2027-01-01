import {
  MOBILE_ACCESS_ORIGIN_PATTERN,
  type AuthClientPresentationMetadata,
  type ExecutionEnvironmentDescriptor,
} from "@coop-code/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as HttpClient from "effect/http/HttpClient";
import { msg } from "gt-i18n";

import { appendClientConnectionParams } from "../authorization/remote.ts";
import * as RemoteEnvironmentAuthorization from "../authorization/service.ts";
import { translatableDetail } from "../errors/translatable.ts";
import * as ClientCapabilities from "../platform/capabilities.ts";
import {
  BearerConnectionCredential,
  SshConnectionProfile,
  type ConnectionCatalogEntry,
} from "./catalog.ts";
import * as ConnectionCredentialStore from "./credentialStore.ts";
import {
  credentialMissingError,
  environmentMismatchError,
  mapRemoteEnvironmentError,
} from "./errors.ts";
import type {
  BearerConnectionTarget,
  ConnectionTarget,
  PreparedConnection,
  PrimaryConnectionTarget,
  SshConnectionTarget,
} from "./model.ts";
import { ConnectionBlockedError, type ConnectionAttemptError } from "./model.ts";
import * as ConnectionProfileStore from "./profileStore.ts";
import { PullRequestRoutingPermissions } from "./pullRequestRoutingPermissions.ts";
import { credentialConnectionId, sshTargetKey } from "./routes.ts";
import {
  appendOrchestrationProtocol,
  orchestrationProtocolCompatibilityError,
} from "./compatibility.ts";
import { fetchRemoteEnvironmentDescriptor } from "../environment/descriptor.ts";

export class ConnectionResolver extends Context.Service<
  ConnectionResolver,
  {
    readonly prepare: (
      entry: ConnectionCatalogEntry,
    ) => Effect.Effect<PreparedConnection, ConnectionAttemptError>;
    /**
     * Authorizes a socket without the orchestration protocol gate, for hosts
     * too old to connect normally. Only update RPCs may run over it.
     */
    readonly prepareForUpdate: (entry: ConnectionCatalogEntry) => Effect.Effect<
      {
        readonly prepared: PreparedConnection;
        readonly descriptor: ExecutionEnvironmentDescriptor;
      },
      ConnectionAttemptError
    >;
  }
>()("@coop-code/client-runtime/connection/resolver/ConnectionResolver") {}

function localEndpoint(value: string): boolean {
  const url = URL.parse(value);
  return url !== null && ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname);
}

function isMobileAccessTarget(target: PrimaryConnectionTarget, origin: string | undefined) {
  return (
    origin !== undefined &&
    MOBILE_ACCESS_ORIGIN_PATTERN.test(origin) &&
    URL.parse(target.httpBaseUrl)?.origin === origin &&
    URL.parse(target.wsBaseUrl)?.origin === origin.replace(/^https:/u, "wss:")
  );
}

function primarySocketUrl(
  target: PrimaryConnectionTarget,
  clientMetadata: AuthClientPresentationMetadata | undefined,
): string {
  const url = new URL(target.wsBaseUrl);
  if (url.pathname === "" || url.pathname === "/") {
    url.pathname = "/ws";
  }
  appendClientConnectionParams(url, clientMetadata, "direct");
  return url.toString();
}

const makePrimaryBroker = Effect.fn("clientRuntime.connection.broker.makePrimary")(function* () {
  const auth = yield* ClientCapabilities.PrimaryEnvironmentAuth;
  const presentation = yield* ClientCapabilities.ClientPresentation;
  const remote = yield* RemoteEnvironmentAuthorization.RemoteEnvironmentAuthorization;

  return Effect.fn("clientRuntime.connection.broker.primary")(function* (
    target: PrimaryConnectionTarget,
  ) {
    const forTarget = auth.bearerTokenFor;
    const bearerToken = yield* forTarget?.(target) ?? auth.bearerToken;
    if (Option.isNone(bearerToken)) {
      return {
        environmentId: target.environmentId,
        label: target.label,
        httpBaseUrl: target.httpBaseUrl,
        socketUrl: primarySocketUrl(target, presentation.metadata),
        httpAuthorization: null,
        target,
      } satisfies PreparedConnection;
    }

    const authorize = (token: string) =>
      remote.authorizeBearer({
        expectedEnvironmentId: target.environmentId,
        httpBaseUrl: target.httpBaseUrl,
        wsBaseUrl: target.wsBaseUrl,
        bearerToken: token,
        connectionMethod: "direct",
      });
    const authorized = yield* forTarget
      ? authorize(bearerToken.value).pipe(
          Effect.catchIf(
            (error) => error._tag === "ConnectionBlockedError" && error.reason === "authentication",
            (error) =>
              Effect.flatMap(forTarget(target, bearerToken.value), (fresh) =>
                Option.isSome(fresh) ? authorize(fresh.value) : Effect.fail(error),
              ),
          ),
          Effect.provideService(ClientCapabilities.PrimaryBearerTarget, target),
        )
      : authorize(bearerToken.value);
    return {
      ...authorized,
      target,
    } satisfies PreparedConnection;
  });
});

function isSameOriginEndpointPair(httpBaseUrl: string, wsBaseUrl: string): boolean {
  const http = URL.parse(httpBaseUrl);
  const ws = URL.parse(wsBaseUrl);
  if (http === null || ws === null) return false;
  if (http.username || http.password || ws.username || ws.password) return false;
  if (http.protocol !== "http:" && http.protocol !== "https:") return false;
  const expectedWsProtocol = http.protocol === "https:" ? "wss:" : "ws:";
  return ws.protocol === expectedWsProtocol && ws.host === http.host;
}

function isAllowedPrimaryTarget(
  target: PrimaryConnectionTarget,
  mobileAccessOrigin: string | undefined,
): boolean {
  if (localEndpoint(target.httpBaseUrl) && localEndpoint(target.wsBaseUrl)) {
    return true;
  }
  if (mobileAccessOrigin !== undefined) {
    return isMobileAccessTarget(target, mobileAccessOrigin);
  }
  return isSameOriginEndpointPair(target.httpBaseUrl, target.wsBaseUrl);
}

function missingEndpointError(): ConnectionBlockedError {
  return new ConnectionBlockedError({
    reason: "configuration",
    ...translatableDetail(msg("This environment does not have a saved connection endpoint.")),
  });
}

function invalidEndpointUrlError(): ConnectionBlockedError {
  return new ConnectionBlockedError({
    reason: "configuration",
    ...translatableDetail(msg("The environment URL is invalid.")),
  });
}

/** @public */
export const make = Effect.gen(function* () {
  const primary = yield* makePrimaryBroker();
  const { mobileAccessOrigin } = yield* ClientCapabilities.PrimaryEnvironmentAuth;
  const remote = yield* RemoteEnvironmentAuthorization.RemoteEnvironmentAuthorization;
  const profileStore = yield* ConnectionProfileStore.ConnectionProfileStore;
  const credentialStore = yield* ConnectionCredentialStore.ConnectionCredentialStore;
  const ssh = yield* ClientCapabilities.SshEnvironmentGateway;
  const httpClient = yield* HttpClient.HttpClient;

  const authorizeBearerTarget = Effect.fn("clientRuntime.connection.broker.bearer")(function* (
    entry: ConnectionCatalogEntry,
    target: BearerConnectionTarget,
  ) {
    const inline = Option.getOrNull(entry.profile);
    const profile =
      inline?._tag === "BearerConnectionProfile"
        ? inline
        : Option.getOrNull(yield* profileStore.get(target.connectionId));
    if (profile?._tag !== "BearerConnectionProfile") {
      return yield* missingEndpointError();
    }
    if (!isSameOriginEndpointPair(profile.httpBaseUrl, profile.wsBaseUrl)) {
      return yield* invalidEndpointUrlError();
    }
    if (profile.authorization === "coop-connect") {
      const authorized = yield* remote.authorizeDpop({
        expectedEnvironmentId: target.environmentId,
        directEndpoint: {
          httpBaseUrl: profile.httpBaseUrl,
          wsBaseUrl: profile.wsBaseUrl,
        },
      });
      return { ...authorized, target } satisfies PreparedConnection;
    }
    const credentialId = credentialConnectionId(target.connectionId);
    const credential = yield* credentialStore.get(credentialId);
    if (Option.isNone(credential)) {
      return yield* credentialMissingError(credentialId);
    }
    if (credential.value._tag === "DpopConnectionCredential") {
      const authorized = yield* remote.authorizeDirectDpop({
        expectedEnvironmentId: target.environmentId,
        connectionId: credentialId,
        httpBaseUrl: profile.httpBaseUrl,
        wsBaseUrl: profile.wsBaseUrl,
      });
      return { ...authorized, target } satisfies PreparedConnection;
    }
    const authorized = yield* remote.authorizeBearer({
      expectedEnvironmentId: target.environmentId,
      httpBaseUrl: profile.httpBaseUrl,
      wsBaseUrl: profile.wsBaseUrl,
      bearerToken: credential.value.token,
      connectionMethod: "direct",
    });
    return { ...authorized, target } satisfies PreparedConnection;
  });

  const authorizeSshTarget = Effect.fn("clientRuntime.connection.broker.ssh")(function* (
    entry: ConnectionCatalogEntry,
    target: SshConnectionTarget,
  ) {
    const inline = Option.getOrNull(entry.profile);
    const profile =
      inline?._tag === "SshConnectionProfile"
        ? inline
        : Option.getOrNull(yield* profileStore.get(target.connectionId));
    if (profile?._tag !== "SshConnectionProfile") {
      return yield* missingEndpointError();
    }
    const savedCredential = yield* credentialStore.get(target.connectionId);
    const savedBearerToken =
      Option.isSome(savedCredential) && savedCredential.value._tag === "BearerConnectionCredential"
        ? savedCredential.value.token
        : undefined;
    const preparedSsh = yield* ssh.prepare({
      connectionId: target.connectionId,
      expectedEnvironmentId: target.environmentId,
      target: profile.target,
      ...(savedBearerToken !== undefined ? { bearerToken: savedBearerToken } : {}),
    });
    if (sshTargetKey(preparedSsh.bootstrap.target) !== sshTargetKey(profile.target)) {
      const permissions = yield* PullRequestRoutingPermissions;
      yield* permissions.forget(target.environmentId);
      yield* profileStore.put(
        new SshConnectionProfile({
          connectionId: profile.connectionId,
          environmentId: profile.environmentId,
          label: profile.label,
          target: preparedSsh.bootstrap.target,
        }),
      );
    }
    if (preparedSsh.bearerToken !== savedBearerToken) {
      yield* credentialStore.put(
        target.connectionId,
        new BearerConnectionCredential({ token: preparedSsh.bearerToken }),
      );
    }
    const authorized = yield* remote.authorizeBearer({
      expectedEnvironmentId: target.environmentId,
      httpBaseUrl: preparedSsh.bootstrap.httpBaseUrl,
      wsBaseUrl: preparedSsh.bootstrap.wsBaseUrl,
      bearerToken: preparedSsh.bearerToken,
      connectionMethod: "ssh",
    });
    return { ...authorized, target } satisfies PreparedConnection;
  });

  const authorize = Effect.fn("clientRuntime.connection.broker.authorize")(function* (
    entry: ConnectionCatalogEntry,
  ) {
    const target: ConnectionTarget = entry.target;
    yield* Effect.annotateCurrentSpan({
      "connection.environment.id": target.environmentId,
      "connection.target.kind": target._tag,
    });
    let prepared: PreparedConnection;
    switch (target._tag) {
      case "PrimaryConnectionTarget": {
        if (!isAllowedPrimaryTarget(target, mobileAccessOrigin)) {
          return yield* invalidEndpointUrlError();
        }
        prepared = yield* primary(target);
        break;
      }
      case "BearerConnectionTarget": {
        prepared = yield* authorizeBearerTarget(entry, target);
        break;
      }
      case "SshConnectionTarget": {
        prepared = yield* authorizeSshTarget(entry, target);
        break;
      }
      case "RelayConnectionTarget": {
        const authorized = yield* remote.authorizeDpop({
          expectedEnvironmentId: target.environmentId,
        });
        prepared = { ...authorized, target };
        break;
      }
    }
    const descriptor =
      prepared.descriptor ??
      (yield* fetchRemoteEnvironmentDescriptor({
        httpBaseUrl: prepared.httpBaseUrl,
      }).pipe(
        Effect.mapError(mapRemoteEnvironmentError),
        Effect.provideService(HttpClient.HttpClient, httpClient),
      ));
    if (descriptor.environmentId !== target.environmentId) {
      return yield* environmentMismatchError({
        expected: target.environmentId,
        actual: descriptor.environmentId,
      });
    }
    return { prepared, descriptor };
  });

  const prepare = Effect.fn("clientRuntime.connection.broker.prepare")(function* (
    entry: ConnectionCatalogEntry,
  ) {
    const { prepared, descriptor } = yield* authorize(entry);
    const compatibilityError = orchestrationProtocolCompatibilityError(descriptor);
    if (compatibilityError !== null) {
      return yield* compatibilityError;
    }
    return {
      ...prepared,
      descriptor,
      socketUrl: appendOrchestrationProtocol(prepared.socketUrl),
    };
  });

  return ConnectionResolver.of({ prepare, prepareForUpdate: authorize });
});

export const layer = Layer.effect(ConnectionResolver, make);
