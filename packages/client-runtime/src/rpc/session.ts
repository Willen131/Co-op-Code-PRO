import { msg } from "gt-i18n";
import { isLoopbackHostname } from "@coop-code/shared/hostClassification";
import { translatableDetail } from "../errors/translatable.ts";
import {
  type ServerConfig,
  type ServerConfigStreamEvent,
  WsSubscribeServerConfigRpc,
  WS_METHODS,
} from "@coop-code/contracts";
import {
  joinSocketFrameParts,
  SOCKET_FRAME_PARTS_QUERY_PARAM,
} from "@coop-code/shared/socketFrameParts";
import * as Cause from "effect/Cause";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Equal from "effect/Equal";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Ref from "effect/Ref";
import * as Schedule from "effect/Schedule";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import type * as Rpc from "effect/rpc/Rpc";
import * as RpcClient from "effect/rpc/RpcClient";
import * as RpcClientError from "effect/rpc/RpcClientError";
import * as RpcSerialization from "effect/rpc/RpcSerialization";
import * as Socket from "effect/socket/Socket";

import { makeSessionHeartbeat, PING_FRAME } from "./heartbeat.ts";
import { makeWsRpcProtocolClient, PING_TIMEOUT, type WsRpcProtocolClient } from "./protocol.ts";
import { NETWORK_BLOCKING_HINT, UNRESPONSIVE_HOST_HINT } from "../errors/network.ts";
import * as ClientCapabilities from "../platform/capabilities.ts";
import type {
  ConnectionAttemptError,
  ConnectionTransientError,
  PreparedConnection,
} from "../connection/model.ts";
import {
  ConnectionBlockedError,
  ConnectionTransientError as ConnectionTransientErrorClass,
} from "../connection/model.ts";
import {
  applyServerConfigProjection,
  type ServerConfigProjection,
  withoutEnvironmentThemes,
} from "../state/serverConfigProjection.ts";
import { environmentMismatchError } from "../connection/errors.ts";
import { recordServerClock } from "../clock.ts";

const SOCKET_OPEN_TIMEOUT = "15 seconds";

export function makeFrameSignal() {
  let count = 0;
  const waiting = new Set<() => void>();
  const sample = Effect.sync(() => {
    const before = count;
    const next = Effect.callback<void>((resume) => {
      const wake = () => resume(Effect.void);
      // The socket can deliver a frame between sampling and starting the race.
      if (before !== count) return wake();
      waiting.add(wake);
      return Effect.sync(() => {
        waiting.delete(wake);
      });
    });
    return { count: before, next };
  });
  const receive = () => {
    count++;
    for (const wake of waiting) {
      waiting.delete(wake);
      wake();
    }
  };
  return { sample, receive };
}

export interface RpcSession {
  readonly client: WsRpcProtocolClient;
  readonly initialConfig: Effect.Effect<ServerConfig, ConnectionAttemptError>;
  readonly subscribeServerConfig: (
    input?: ServerConfigSubscriptionInput,
  ) => ServerConfigSubscription;
  readonly ready: Effect.Effect<void, ConnectionAttemptError>;
  readonly probe: Effect.Effect<void, ConnectionAttemptError>;
  /** Frames received so far: proof the socket is alive that needs no reply. */
  readonly inboundFrames: ReturnType<typeof makeFrameSignal>["sample"];
  readonly closed: Effect.Effect<never, ConnectionAttemptError>;
}

export interface RpcSessionOptions {
  readonly environmentThemes?: boolean;
  readonly usageLimitSources?: boolean;
  readonly usageLimitsCommand?: boolean;
  readonly providerCatalogsOnDemand?: boolean;
  readonly providerCatalogDigests?: boolean;
  readonly providerStatusDeltas?: boolean;
  readonly quietLocal?: boolean;
}

function shouldUseQuietLocal(input: {
  readonly targetTag: PreparedConnection["target"]["_tag"];
  readonly socketUrl: URL;
  readonly clientSurface: string | undefined;
  readonly quietLocalOption: boolean | undefined;
}): boolean {
  const isLoopbackPrimary =
    input.targetTag === "PrimaryConnectionTarget" && isLoopbackHostname(input.socketUrl.hostname);
  if (!isLoopbackPrimary) return false;
  if (input.quietLocalOption === false) return false;
  const surface = input.clientSurface ?? input.socketUrl.searchParams.get("clientSurface");
  return (
    surface === "desktop" &&
    (input.socketUrl.searchParams.get("connectionMethod") ?? "direct") === "direct"
  );
}

export class RpcSessionFactory extends Context.Service<
  RpcSessionFactory,
  {
    readonly connect: (
      connection: PreparedConnection,
    ) => Effect.Effect<RpcSession, ConnectionAttemptError, Scope.Scope>;
  }
>()("@coop-code/client-runtime/rpc/session/RpcSessionFactory") {}

type ProbeError = Effect.Error<ReturnType<WsRpcProtocolClient[typeof WS_METHODS.serverProbe]>>;
type ServerConfigSubscriptionError =
  | Rpc.ErrorExit<typeof WsSubscribeServerConfigRpc>
  | RpcClientError.RpcClientError;
type InitialConfigError = ServerConfigSubscriptionError;
type ServerConfigSubscription = Stream.Stream<
  ServerConfigStreamEvent,
  ServerConfigSubscriptionError
>;
type ServerConfigSubscriptionInput = Parameters<
  WsRpcProtocolClient[typeof WS_METHODS.subscribeServerConfig]
>[0];
type EnvironmentThemesUpdatedEvent = Extract<
  ServerConfigStreamEvent,
  { readonly type: "environmentThemesUpdated" }
>;
type UsageLimitSourcesUpdatedEvent = Extract<
  ServerConfigStreamEvent,
  { readonly type: "usageLimitSourcesUpdated" }
>;

interface ServerConfigReplayState {
  readonly projection: ServerConfigProjection;
  readonly revision: number;
  readonly themesEvent: EnvironmentThemesUpdatedEvent | undefined;
  readonly sourcesEvent: UsageLimitSourcesUpdatedEvent | undefined;
}

interface BufferedServerConfigEvent {
  readonly event: ServerConfigStreamEvent;
  readonly replay: ServerConfigReplayState;
  readonly revision: number;
}

function serverConfigReplayEvents(
  state: ServerConfigReplayState,
): ReadonlyArray<ServerConfigStreamEvent> {
  const snapshot = {
    version: 1 as const,
    type: "snapshot" as const,
    config: withoutEnvironmentThemes(state.projection.config),
  };
  return [
    snapshot,
    ...(state.themesEvent === undefined ? [] : [state.themesEvent]),
    ...(state.sourcesEvent === undefined ? [] : [state.sourcesEvent]),
  ];
}

const isSocketErrorReason = Schema.is(Socket.SocketErrorReason);
const PING_TIMEOUT_SECONDS = Duration.toSeconds(PING_TIMEOUT);

function mapSessionRpcError(
  error: InitialConfigError | ProbeError | ServerConfigSubscriptionError,
  networkHint: string,
  via: "relay" | "direct",
): ConnectionAttemptError {
  switch (error._tag) {
    case "EnvironmentAuthorizationError":
      return new ConnectionBlockedError({
        reason: "permission",
        detail: error.message,
        hop: "server",
        via,
      });
    case "KeybindingsConfigParseError":
    case "ServerSettingsError":
      return new ConnectionTransientErrorClass({
        reason: "remote-unavailable",
        detail: error.message,
        hop: "server",
        via,
      });
    case "RpcClientError":
      return new ConnectionTransientErrorClass({
        reason: "transport",
        detail: `${error.message}${isSocketErrorReason(error.reason) ? networkHint : ""}`,
        ...socketFailureLocation(via),
      });
  }
}

/** Over Coop Connect the relay already reached the host, so a socket that drops failed between this device and the tunnel. */
function socketFailureLocation(via: "relay" | "direct") {
  return { hop: via === "relay" ? "tunnel" : "server", via } as const;
}

/** @public */
export const make = Effect.fn("RpcSessionFactory.make")(function* (
  options: RpcSessionOptions = {},
) {
  const webSocketConstructor = yield* Socket.WebSocketConstructor;
  const clientPresentation = yield* Effect.serviceOption(ClientCapabilities.ClientPresentation);
  const clientSurface = Option.getOrUndefined(clientPresentation)?.metadata.surface;
  const serverConfigInput: ServerConfigSubscriptionInput = {
    ...(options.environmentThemes === true ? { environmentThemes: true } : {}),
    ...(options.usageLimitSources === true ? { usageLimitSources: true } : {}),
    ...(options.usageLimitsCommand === true ? { usageLimitsCommand: true } : {}),
    ...(options.providerCatalogsOnDemand === true ? { providerCatalogsOnDemand: true } : {}),
    ...(options.providerCatalogDigests === true ? { providerCatalogDigests: true } : {}),
    ...(options.providerStatusDeltas === true ? { providerStatusDeltas: true } : {}),
  };
  // Config state merges the snapshots it fetches back in, so no subscriber needs them broadcast.
  const onDemandSnapshots = (input: ServerConfigSubscriptionInput) => ({
    ...input,
    workspaceSnapshotsOnDemand: true,
  });

  const connect = Effect.fnUntraced(function* (connection: PreparedConnection) {
    const via = connection.target._tag === "RelayConnectionTarget" ? "relay" : "direct";
    const networkHint = via === "relay" ? ` ${NETWORK_BLOCKING_HINT}` : "";
    const mapRpcError = (error: Parameters<typeof mapSessionRpcError>[0]) =>
      mapSessionRpcError(error, networkHint, via);
    yield* Effect.annotateCurrentSpan({
      "connection.environment.id": connection.environmentId,
    });

    const sessionScope = yield* Scope.Scope;
    const connected = yield* Deferred.make<void>();
    const disconnected = yield* Deferred.make<never, ConnectionTransientError>();
    const pingTimedOut = yield* Ref.make(false);
    const makePingTimeoutError = () =>
      new ConnectionTransientErrorClass({
        reason: "transport",
        ...translatableDetail(
          msg("{host} stopped responding for {seconds}s.", {
            host: connection.label,
            seconds: String(PING_TIMEOUT_SECONDS),
          }),
          UNRESPONSIVE_HOST_HINT,
        ),
        ...socketFailureLocation(via),
      });
    const socketUrl = new URL(connection.socketUrl);
    const quietLocal = shouldUseQuietLocal({
      targetTag: connection.target._tag,
      socketUrl,
      clientSurface,
      quietLocalOption: options.quietLocal,
    });
    if (quietLocal) socketUrl.searchParams.set("quietLocal", "1");
    else socketUrl.searchParams.delete("quietLocal");
    socketUrl.searchParams.set(SOCKET_FRAME_PARTS_QUERY_PARAM, "1");
    let activeSocket: ReturnType<typeof webSocketConstructor> | undefined;
    const heartbeat = yield* makeSessionHeartbeat({
      enabled: !quietLocal,
      sendPing: Effect.sync(() => {
        if (
          activeSocket === undefined ||
          activeSocket.readyState !== 1 ||
          Deferred.isDoneUnsafe(disconnected)
        ) {
          return false;
        }
        try {
          activeSocket.send(PING_FRAME);
          return true;
        } catch {
          return false;
        }
      }),
      onPingTimeout: Ref.set(pingTimedOut, true).pipe(
        Effect.andThen(Deferred.fail(disconnected, makePingTimeoutError())),
        Effect.andThen(
          Effect.sync(() => {
            try {
              activeSocket?.close(4000, "ping timeout");
            } catch {
              // Ignore close errors on an already broken socket.
            }
          }),
        ),
        Effect.asVoid,
      ),
    });
    const hooks = RpcClient.ConnectionHooks.of({
      onConnect: Deferred.succeed(connected, undefined).pipe(
        Effect.andThen(heartbeat.start(sessionScope)),
        Effect.asVoid,
      ),
      onDisconnect: heartbeat.stop.pipe(
        Effect.andThen(Effect.all([Deferred.isDone(connected), Ref.get(pingTimedOut)])),
        Effect.flatMap(([wasConnected, timedOut]) =>
          Deferred.fail(
            disconnected,
            !wasConnected
              ? new ConnectionTransientErrorClass({
                  reason: "transport",
                  // The network hint only fits a socket that never opened. Once it
                  // opened, the path worked, and a host that goes quiet is more
                  // often overloaded or asleep than blocked.
                  ...translatableDetail(
                    msg("{host} could not establish a WebSocket connection.", {
                      host: connection.label,
                    }),
                    ...(via === "relay" ? [NETWORK_BLOCKING_HINT] : []),
                  ),
                  ...socketFailureLocation(via),
                })
              : timedOut
                ? makePingTimeoutError()
                : new ConnectionTransientErrorClass({
                    reason: "transport",
                    ...translatableDetail(msg("{host} disconnected.", { host: connection.label })),
                    ...socketFailureLocation(via),
                  }),
          ),
        ),
        Effect.asVoid,
      ),
    });
    // The protocol never reopens its socket, so every frame counted here came
    // from this session's one socket.
    const frames = makeFrameSignal();
    const countingWebSocketConstructor: typeof webSocketConstructor = (url, options) => {
      const socket = webSocketConstructor(url, options);
      activeSocket = socket;
      const onMessage = () => {
        frames.receive();
        heartbeat.onInboundFrame();
      };
      const onClose = () => {
        if (activeSocket === socket) activeSocket = undefined;
        socket.removeEventListener("message", onMessage);
        socket.removeEventListener("close", onClose);
      };
      socket.addEventListener("message", onMessage);
      socket.addEventListener("close", onClose);
      return socket;
    };
    const layerSocket = Layer.effect(
      Socket.Socket,
      Effect.map(Effect.service(Socket.Socket), joinSocketFrameParts),
    ).pipe(
      Layer.provide(
        Socket.layerWebSocket(socketUrl.toString(), {
          openTimeout: SOCKET_OPEN_TIMEOUT,
        }),
      ),
      Layer.provide(Layer.succeed(Socket.WebSocketConstructor, countingWebSocketConstructor)),
    );
    let retireRequests: Effect.Effect<void> = Effect.void;
    const layerProtocol = Layer.effect(
      RpcClient.Protocol,
      RpcClient.makeProtocolSocket({
        pingTimeout: PING_TIMEOUT,
        pingInterval: "Infinity",
        retryTransientErrors: false,
        retryPolicy: Schedule.recurs(0),
        onPingTimeout: Ref.set(pingTimedOut, true),
      }).pipe(
        // Teardown sends an interrupt per open stream, and a write to a closed
        // socket waits out the client's 1s interrupt timeout before reconnecting.
        // Requests still go through, so they fail with the protocol error.
        Effect.map((protocol) => ({
          ...protocol,
          run: (clientId, receive) => {
            // Closing a healthy client scope interrupts its pending RPCs. A durable
            // subscriber would treat that as its own cancellation and never follow
            // the replacement. Drain requests as a transport failure first.
            retireRequests = Effect.suspend(() =>
              receive({
                _tag: "ClientProtocolError",
                error: new RpcClientError.RpcClientError({
                  reason: new Socket.SocketReadError({ cause: new Error("Session retired") }),
                }),
              }),
            );
            return protocol.run(clientId, receive);
          },
          send: (clientId, request, transferables) => {
            if (request._tag === "Request") {
              heartbeat.onOutboundRequest();
            }
            return request._tag !== "Request" && Deferred.isDoneUnsafe(disconnected)
              ? Effect.void
              : protocol.send(clientId, request, transferables);
          },
        })),
      ),
    ).pipe(
      Layer.provide(
        Layer.mergeAll(
          layerSocket,
          RpcSerialization.layerJson,
          Layer.succeed(RpcClient.ConnectionHooks, hooks),
        ),
      ),
    );
    const protocolContext = yield* Layer.build(layerProtocol).pipe(
      Effect.withSpan("environment.websocket.connect"),
    );
    // Building the protocol only starts the socket; this span times the
    // handshake up to the first open, without making `connect` wait for it.
    yield* Deferred.await(connected).pipe(
      Effect.raceFirst(Deferred.await(disconnected)),
      Effect.withSpan("environment.websocket.open"),
      Effect.ignore,
      Effect.forkScoped,
    );
    const protocolClient = yield* makeWsRpcProtocolClient.pipe(Effect.provide(protocolContext));
    yield* Effect.addFinalizer(() => retireRequests);
    const initialConfigDeferred = yield* Deferred.make<ServerConfig>();
    const serverConfigExit = yield* Deferred.make<void, ServerConfigSubscriptionError>();
    const configSubscriptionClosed = yield* Deferred.make<never, ConnectionAttemptError>();
    const serverConfigState = yield* Ref.make(Option.none<ServerConfigReplayState>());
    const serverConfigUpdates = yield* PubSub.sliding<BufferedServerConfigEvent>(64);
    yield* Effect.addFinalizer(() => PubSub.shutdown(serverConfigUpdates));
    const configSubscriptionEndedError = new ConnectionTransientErrorClass({
      reason: "remote-unavailable",
      detail: `${connection.label} config subscription ended.`,
    });
    const serverConfigEndedError = new RpcClientError.RpcClientError({
      reason: new RpcClientError.RpcClientDefect({
        message: `${connection.label} config subscription ended.`,
        cause: configSubscriptionEndedError,
      }),
    });
    const awaitServerConfigTerminal = Deferred.await(serverConfigExit).pipe(
      Effect.flatMap(() => Effect.fail(serverConfigEndedError)),
    );
    const configRequestedAtMs = yield* Clock.currentTimeMillis;
    const serverConfigSource = protocolClient[WS_METHODS.subscribeServerConfig](
      onDemandSnapshots(serverConfigInput),
    ).pipe(
      Stream.runForEach((event) =>
        Effect.gen(function* () {
          const buffered = yield* Ref.modify(serverConfigState, (current) => {
            const projection = applyServerConfigProjection(
              Option.map(current, (state) => state.projection),
              event,
            );
            if (Option.isNone(projection)) {
              return [Option.none<BufferedServerConfigEvent>(), current] as const;
            }
            const next = {
              projection: projection.value,
              revision: Option.match(current, {
                onNone: () => 1,
                onSome: (state) => state.revision + 1,
              }),
              themesEvent:
                event.type === "environmentThemesUpdated"
                  ? event
                  : Option.getOrUndefined(current)?.themesEvent,
              sourcesEvent:
                event.type === "usageLimitSourcesUpdated"
                  ? event
                  : Option.getOrUndefined(current)?.sourcesEvent,
            } satisfies ServerConfigReplayState;
            return [
              Option.some({ event, replay: next, revision: next.revision }),
              Option.some(next),
            ] as const;
          });
          if (Option.isSome(buffered)) {
            yield* PubSub.publish(serverConfigUpdates, buffered.value);
          }
          if (event.type === "snapshot") {
            // Later snapshots may repeat the first one's serverTime. Record
            // before readiness so the first timers already use its clock.
            if (!(yield* Deferred.isDone(initialConfigDeferred))) {
              const { serverTime } = event.config;
              recordServerClock(connection.environmentId, {
                serverTimeMs: serverTime === undefined ? undefined : Date.parse(serverTime),
                requestedAtMs: configRequestedAtMs,
                receivedAtMs: yield* Clock.currentTimeMillis,
              });
            }
            yield* Deferred.succeed(initialConfigDeferred, event.config);
          }
        }),
      ),
      Effect.onExit((exit) => {
        if (Exit.isSuccess(exit)) {
          return Effect.all([
            Deferred.succeed(serverConfigExit, undefined),
            Deferred.fail(configSubscriptionClosed, configSubscriptionEndedError),
          ]).pipe(Effect.asVoid);
        }
        if (Cause.hasInterruptsOnly(exit.cause)) {
          return Effect.void;
        }
        return Effect.all([
          Deferred.failCause(serverConfigExit, exit.cause),
          Deferred.failCause(configSubscriptionClosed, Cause.map(exit.cause, mapRpcError)),
        ]).pipe(Effect.asVoid);
      }),
    );
    yield* serverConfigSource.pipe(Effect.forkScoped);
    const initialConfig = Effect.raceFirst(
      Deferred.await(initialConfigDeferred),
      Deferred.await(serverConfigExit).pipe(
        Effect.mapError(mapRpcError),
        Effect.flatMap(() => Effect.fail(configSubscriptionEndedError)),
      ),
    ).pipe(
      Effect.filterOrElse(
        (config) => config.environment.environmentId === connection.environmentId,
        (config) =>
          environmentMismatchError({
            expected: connection.environmentId,
            actual: config.environment.environmentId,
          }),
      ),
      Effect.withSpan("environment.initialSync"),
    );
    const serverConfigEvents = Stream.unwrap(
      Effect.gen(function* () {
        if (yield* Deferred.isDone(serverConfigExit)) {
          return Stream.fromEffect(awaitServerConfigTerminal).pipe(Stream.drain);
        }
        if (yield* PubSub.isShutdown(serverConfigUpdates)) {
          return Stream.fail(serverConfigEndedError);
        }
        const subscription = yield* PubSub.subscribe(serverConfigUpdates);
        const snapshot = yield* Ref.get(serverConfigState);
        if (Option.isNone(snapshot)) {
          return Stream.empty;
        }
        const updates = Stream.fromSubscription(subscription).pipe(
          Stream.filter((buffered) => buffered.revision > snapshot.value.revision),
          Stream.mapAccum(
            () => snapshot.value.revision,
            (revision, buffered) => [
              buffered.revision,
              buffered.revision === revision + 1
                ? [buffered.event]
                : serverConfigReplayEvents(buffered.replay),
            ],
          ),
        );
        const terminal = Stream.fromEffect(awaitServerConfigTerminal).pipe(Stream.drain);
        return Stream.concat(
          Stream.fromIterable(serverConfigReplayEvents(snapshot.value)),
          Stream.merge(updates, terminal, { haltStrategy: "either" }),
        );
      }),
    );
    const validatedInitialConfig = initialConfig.pipe(
      Effect.mapError(
        (cause) =>
          new RpcClientError.RpcClientError({
            reason: new RpcClientError.RpcClientDefect({
              message: `${connection.label} config subscription failed.`,
              cause,
            }),
          }),
      ),
    );
    const subscribeServerConfig = (input: ServerConfigSubscriptionInput = serverConfigInput) =>
      Stream.unwrap(
        validatedInitialConfig.pipe(
          Effect.as(
            Equal.equals(input, serverConfigInput)
              ? serverConfigEvents
              : protocolClient[WS_METHODS.subscribeServerConfig](onDemandSnapshots(input)),
          ),
        ),
      );
    const probe = initialConfig.pipe(
      Effect.flatMap(() =>
        protocolClient[WS_METHODS.serverProbe]({}).pipe(Effect.mapError(mapRpcError)),
      ),
      Effect.asVoid,
      Effect.withSpan("clientRuntime.connection.rpcSession.probe"),
    );

    return {
      client: protocolClient,
      initialConfig,
      subscribeServerConfig,
      ready: Deferred.await(connected).pipe(
        Effect.andThen(initialConfig),
        Effect.asVoid,
        Effect.raceFirst(Deferred.await(disconnected)),
      ),
      probe,
      inboundFrames: frames.sample,
      closed: Effect.raceFirst(
        Deferred.await(disconnected),
        Deferred.await(configSubscriptionClosed),
      ),
    } satisfies RpcSession;
  });

  return RpcSessionFactory.of({ connect });
});

export const layer = (options: RpcSessionOptions) => Layer.effect(RpcSessionFactory, make(options));
