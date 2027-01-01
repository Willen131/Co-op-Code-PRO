import {
  DEFAULT_SERVER_SETTINGS,
  EnvironmentId,
  ORCHESTRATION_V2_WS_METHODS,
  OrchestrationV2ShellStreamItem,
  type OrchestrationV2ShellStreamItem as OrchestrationV2ShellStreamItemType,
  OrchestrationV2ThreadStreamItem,
  type OrchestrationV2ThreadStreamItem as OrchestrationV2ThreadStreamItemType,
  ServerConfig,
  type ServerConfig as ServerConfigType,
  ServerConfigStreamEvent,
  type ServerConfigStreamEvent as ServerConfigStreamEventType,
  ServerProvider,
  WS_METHODS,
  UsageLimitSourceId,
} from "@coop-code/contracts";
import { splitSocketFrame } from "@coop-code/shared/socketFrameParts";
import { describe, expect, it } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as Socket from "effect/socket/Socket";
import * as TestClock from "effect/testing/TestClock";

import {
  AVAILABLE_CONNECTION_STATE,
  BearerConnectionTarget,
  ConnectionBlockedError,
  ConnectionTransientError,
  PrimaryConnectionTarget,
  type PreparedConnection,
} from "../connection/model.ts";
import * as EnvironmentSupervisor from "../connection/supervisor.ts";
import * as ClientCapabilities from "../platform/capabilities.ts";
import * as Persistence from "../platform/persistence.ts";
import * as RpcSession from "./session.ts";
import { subscribe } from "./client.ts";
import { toServerClock } from "../clock.ts";
import { makeEnvironmentServerConfigState } from "../state/server.ts";
import { applyServerConfigProjection } from "../state/serverConfigProjection.ts";
import {
  v2Projection,
  v2ShellSnapshot,
  v2ThreadId,
  v2ThreadShell,
} from "../state/orchestrationV2TestFixtures.ts";

type SocketEventType = "open" | "message" | "close" | "error";
type SocketEvent = {
  readonly code?: number;
  readonly data?: unknown;
  readonly reason?: string;
  readonly type: SocketEventType;
};
type SocketListener = (event: SocketEvent) => void;

class TestWebSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  readyState = TestWebSocket.CONNECTING;
  readonly sent: string[] = [];
  readonly url: string;
  readonly sentChanges: Queue.Queue<void>;
  private readonly listeners = new Map<SocketEventType, Set<SocketListener>>();

  constructor(url: string, sentChanges: Queue.Queue<void>) {
    this.url = url;
    this.sentChanges = sentChanges;
  }

  addEventListener(type: SocketEventType, listener: SocketListener) {
    const listeners = this.listeners.get(type) ?? new Set<SocketListener>();
    listeners.add(listener);
    this.listeners.set(type, listeners);
  }

  removeEventListener(type: SocketEventType, listener: SocketListener) {
    this.listeners.get(type)?.delete(listener);
  }

  send(data: string) {
    this.sent.push(data);
    Queue.offerUnsafe(this.sentChanges, undefined);
  }

  close(code = 1000, reason = "") {
    if (this.readyState === TestWebSocket.CLOSED) {
      return;
    }
    this.readyState = TestWebSocket.CLOSED;
    this.emit("close", { code, reason, type: "close" });
  }

  open() {
    this.readyState = TestWebSocket.OPEN;
    this.emit("open", { type: "open" });
  }

  serverMessage(data: string) {
    this.emit("message", { data, type: "message" });
  }

  private emit(type: SocketEventType, event: SocketEvent) {
    for (const listener of this.listeners.get(type) ?? []) {
      listener(event);
    }
  }
}

const TARGET = new PrimaryConnectionTarget({
  environmentId: EnvironmentId.make("environment-1"),
  label: "Test environment",
  httpBaseUrl: "https://environment.example.test",
  wsBaseUrl: "wss://environment.example.test",
});

const PREPARED: PreparedConnection = {
  environmentId: TARGET.environmentId,
  label: TARGET.label,
  httpBaseUrl: TARGET.httpBaseUrl,
  socketUrl: "wss://environment.example.test/ws?wsTicket=test",
  httpAuthorization: null,
  target: TARGET,
};

const SERVER_CONFIG: ServerConfigType = {
  environment: {
    environmentId: TARGET.environmentId,
    label: TARGET.label,
    platform: {
      os: "darwin",
      arch: "arm64",
    },
    serverVersion: "0.0.0-test",
    capabilities: {
      repositoryIdentity: true,
      connectionProbe: true,
    },
  },
  auth: {
    policy: "loopback-browser",
    bootstrapMethods: ["one-time-token"],
    sessionMethods: ["browser-session-cookie", "bearer-access-token"],
    sessionCookieName: "coop_session",
  },
  cwd: "/tmp/workspace",
  keybindingsConfigPath: "/tmp/workspace/keybindings.json",
  keybindings: [],
  issues: [],
  providers: [],
  availableEditors: [],
  observability: {
    logsDirectoryPath: "/tmp/logs",
    localTracingEnabled: false,
    otlpTracesEnabled: false,
    otlpMetricsEnabled: false,
    otlpLogsEnabled: false,
  },
  settings: DEFAULT_SERVER_SETTINGS,
};

const RpcRequest = Schema.TaggedStruct("Request", {
  id: Schema.Union([Schema.String, Schema.Number]),
  payload: Schema.Unknown,
  tag: Schema.String,
});
const decodeJson = Schema.decodeUnknownSync(Schema.fromJsonString(Schema.Unknown));
const isRpcRequest = Schema.is(RpcRequest);
const encodeJson = Schema.encodeUnknownSync(Schema.fromJsonString(Schema.Unknown));
const encodeServerConfig = Schema.encodeSync(ServerConfig);
const encodeServerConfigStreamEvent = Schema.encodeSync(ServerConfigStreamEvent);
const decodeShellItem = Schema.decodeUnknownSync(
  Schema.toCodecJson(OrchestrationV2ShellStreamItem),
);
const encodeShellStreamItem = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ShellStreamItem));
const encodeThreadStreamItem = Schema.encodeSync(
  Schema.toCodecJson(OrchestrationV2ThreadStreamItem),
);
const encodeDefect = Schema.encodeSync(Schema.Defect());
const ENCODED_SERVER_CONFIG = encodeServerConfig(SERVER_CONFIG);
const THEME_SERVER_CONFIG: ServerConfigType = {
  ...SERVER_CONFIG,
  environment: {
    ...SERVER_CONFIG.environment,
    capabilities: {
      ...SERVER_CONFIG.environment.capabilities,
      environmentThemes: true,
    },
  },
};
const ENCODED_THEME_SERVER_CONFIG = encodeServerConfig(THEME_SERVER_CONFIG);
const SOURCE_SERVER_CONFIG: ServerConfigType = {
  ...THEME_SERVER_CONFIG,
  environment: {
    ...THEME_SERVER_CONFIG.environment,
    capabilities: { ...THEME_SERVER_CONFIG.environment.capabilities, usageLimitSources: true },
  },
};
const PROVIDER = Schema.decodeSync(ServerProvider)({
  instanceId: "codex",
  driver: "codex",
  enabled: true,
  installed: true,
  version: "1.0.0",
  status: "ready",
  auth: { status: "authenticated" },
  checkedAt: "2026-04-10T00:00:00.000Z",
  models: [{ slug: "gpt", name: "GPT", isCustom: false, capabilities: null }],
  slashCommands: [{ name: "compact" }],
});
const SOURCE_EVENT: ServerConfigStreamEventType = {
  version: 1,
  type: "usageLimitSourcesUpdated",
  payload: {
    sources: [
      {
        id: UsageLimitSourceId.make("proxy"),
        kind: "cliproxy",
        label: "Proxy",
        checkedAt: "2026-09-04T00:00:00Z",
        accounts: [],
      },
    ],
  },
};

const makeFactory = Effect.fn("TestRpcSessionFactory.make")(function* (
  options: RpcSession.RpcSessionOptions = {},
  surface?: "desktop" | "web" | "mobile" | "cli",
) {
  const sentChanges = yield* Queue.unbounded<void>();
  const sockets = Object.assign([] as TestWebSocket[], { changes: yield* Queue.unbounded<void>() });
  const layerConstructor = Layer.succeed(Socket.WebSocketConstructor, (url) => {
    const socket = new TestWebSocket(url, sentChanges);
    sockets.push(socket);
    Queue.offerUnsafe(sockets.changes, undefined);
    return socket as unknown as globalThis.WebSocket;
  });
  const baseLayer =
    surface === undefined
      ? layerConstructor
      : Layer.mergeAll(
          layerConstructor,
          Layer.succeed(
            ClientCapabilities.ClientPresentation,
            ClientCapabilities.ClientPresentation.of({
              metadata: { label: "Test Client", deviceType: "desktop", surface },
            }),
          ),
        );
  const layer = RpcSession.layer(options).pipe(Layer.provide(baseLayer));
  const factory = yield* RpcSession.RpcSessionFactory.pipe(Effect.provide(layer));
  return { factory, sockets };
});

const awaitSocket = Effect.fn("TestRpcSessionFactory.awaitSocket")(function* (
  sockets: ReadonlyArray<TestWebSocket> & { readonly changes: Queue.Queue<void> },
  index = 0,
) {
  for (;;) {
    const socket = sockets[index];
    if (socket) {
      return socket;
    }
    yield* Queue.take(sockets.changes);
  }
});

const awaitRequest = Effect.fn("TestRpcSessionFactory.awaitRequest")(function* (
  socket: TestWebSocket,
  index = 0,
) {
  for (;;) {
    const request = socket.sent.map((message) => decodeJson(message)).filter(isRpcRequest)[index];
    if (request) {
      return request;
    }
    yield* Queue.take(socket.sentChanges);
  }
});

const completeInitialConfig = Effect.fn("TestRpcSessionFactory.completeInitialConfig")(function* (
  socket: TestWebSocket,
  config: unknown = ENCODED_SERVER_CONFIG,
  payload: unknown = {},
) {
  const request = yield* awaitRequest(socket);
  expect(request).toMatchObject({
    _tag: "Request",
    tag: WS_METHODS.subscribeServerConfig,
    payload,
  });
  socket.serverMessage(
    encodeJson({
      _tag: "Chunk",
      requestId: request.id,
      values: [{ version: 1, type: "snapshot", config }],
    }),
  );
});

const publishConfigEvents = Effect.fn("TestRpcSessionFactory.publishConfigEvents")(function* (
  socket: TestWebSocket,
  events: ReadonlyArray<ServerConfigStreamEventType>,
) {
  const request = yield* awaitRequest(socket);
  socket.serverMessage(
    encodeJson({
      _tag: "Chunk",
      requestId: request.id,
      values: events.map((event) => encodeServerConfigStreamEvent(event)),
    }),
  );
});

describe("RpcSessionFactory", () => {
  it.effect("connects while a large config snapshot downloads at 4000 bytes per second", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      const request = yield* awaitRequest(socket);
      // Multi-byte text, so parts must be sized in UTF-8 bytes and never split a surrogate pair.
      const config = { ...SERVER_CONFIG, cwd: "/" + "é€😀x".repeat(32 * 1024) };
      const frame = encodeJson({
        _tag: "Chunk",
        requestId: request.id,
        values: [{ version: 1, type: "snapshot", config: encodeServerConfig(config) }],
      });
      const parts = new URL(socket.url).searchParams.has("frameParts")
        ? splitSocketFrame(frame)
        : [frame];

      for (const part of parts) {
        const bytes = new TextEncoder().encode(part);
        yield* TestClock.adjust((bytes.length / 4000) * 1000);
        socket.serverMessage(new TextDecoder().decode(bytes));
      }
      yield* Fiber.join(readyFiber);

      expect(yield* session.initialConfig).toEqual(config);
    }),
  );

  it.effect("owns one scoped websocket attempt and exposes readiness and closure", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);

      expect(socket.url).toBe(`${PREPARED.socketUrl}&frameParts=1`);
      socket.open();
      yield* completeInitialConfig(socket);
      yield* Fiber.join(readyFiber);

      const config = yield* session.initialConfig;
      expect(config).toEqual(SERVER_CONFIG);
      expect(socket.sent.map((message) => decodeJson(message)).filter(isRpcRequest)).toHaveLength(
        1,
      );

      const probeFiber = yield* Effect.forkChild(session.probe);
      const probeRequest = yield* awaitRequest(socket, 1);
      expect(probeRequest).toMatchObject({
        _tag: "Request",
        tag: WS_METHODS.serverProbe,
        payload: {},
      });
      socket.serverMessage(
        encodeJson({
          _tag: "Exit",
          requestId: probeRequest.id,
          exit: {
            _tag: "Success",
            value: {},
          },
        }),
      );
      yield* Fiber.join(probeFiber);

      expect(
        socket.sent
          .map((message) => decodeJson(message))
          .filter(isRpcRequest)
          .map((request) => request.tag),
      ).toEqual([WS_METHODS.subscribeServerConfig, WS_METHODS.serverProbe]);

      socket.close(1012, "service restart");
      const error = yield* Effect.flip(session.closed);
      const configStreamError = yield* session
        .subscribeServerConfig({})
        .pipe(Stream.runDrain, Effect.flip);

      expect(error).toBeInstanceOf(ConnectionTransientError);
      expect(error).toMatchObject({
        reason: "transport",
        message: "Test environment disconnected.",
      });
      expect(configStreamError).toMatchObject({ _tag: "RpcClientError" });
      yield* Effect.yieldNow;
      expect(sockets).toHaveLength(1);
    }),
  );

  it.effect("counts every inbound frame, including ones that answer no request", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(socket);
      yield* Fiber.join(readyFiber);
      const before = yield* session.inboundFrames;

      socket.serverMessage(encodeJson({ _tag: "Pong" }));

      yield* before.next;
      expect((yield* session.inboundFrames).count).toBe(before.count + 1);
    }),
  );

  it.effect("closes the websocket when the session scope is released", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();

      yield* Effect.scoped(
        Effect.gen(function* () {
          const session = yield* factory.connect(PREPARED);
          const readyFiber = yield* Effect.forkChild(session.ready);
          const socket = yield* awaitSocket(sockets);
          socket.open();
          yield* completeInitialConfig(socket);
          yield* Fiber.join(readyFiber);
        }),
      );

      expect(sockets[0]?.readyState).toBe(TestWebSocket.CLOSED);
    }),
  );

  it.effect("ends a stream at once when its socket closes", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(socket);
      yield* Fiber.join(readyFiber);
      // Like the supervisor: the closed session interrupts its streams, and a
      // stream interrupt must not wait for a socket that is gone.
      const ended = yield* Effect.forkChild(
        Effect.raceFirst(
          Effect.flip(session.closed),
          session.client[WS_METHODS.subscribeServerLifecycle]({}).pipe(
            Stream.runDrain,
            Effect.andThen(Effect.never),
          ),
        ),
      );
      yield* awaitRequest(socket, 1);
      socket.close(1006);
      yield* TestClock.adjust("999 millis");

      expect(ended.pollUnsafe()).toBeDefined();
      // A request made after the close still fails instead of waiting forever.
      const lateProbe = yield* Effect.forkChild(session.probe);
      yield* TestClock.adjust("999 millis");
      expect(lateProbe.pollUnsafe()?._tag).toBe("Failure");
    }).pipe(Effect.scoped, Effect.provide(TestClock.layer())),
  );

  it.effect("replays current config and broadcasts updates to every subscriber", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(socket);
      yield* Fiber.join(readyFiber);

      const collectTwo = session.subscribeServerConfig({}).pipe(Stream.take(2), Stream.runCollect);
      const firstSubscriber = yield* Effect.forkChild(collectTwo);
      const secondSubscriber = yield* Effect.forkChild(collectTwo);
      yield* Effect.yieldNow;

      const shortcut = {
        key: "k",
        metaKey: false,
        ctrlKey: false,
        shiftKey: false,
        altKey: false,
        modKey: true,
      };
      const request = yield* awaitRequest(socket);
      socket.serverMessage(
        encodeJson({
          _tag: "Chunk",
          requestId: request.id,
          values: [
            {
              version: 1,
              type: "keybindingsUpdated",
              payload: {
                keybindings: [{ command: "terminal.toggle", shortcut }],
                issues: [],
              },
            },
          ],
        }),
      );

      const firstEvents = Array.from(yield* Fiber.join(firstSubscriber));
      const secondEvents = Array.from(yield* Fiber.join(secondSubscriber));
      expect(firstEvents.map((event) => event.type)).toEqual(["snapshot", "keybindingsUpdated"]);
      expect(secondEvents).toEqual(firstEvents);

      const replay = yield* session.subscribeServerConfig({}).pipe(Stream.runHead);
      expect(replay).toMatchObject({
        _tag: "Some",
        value: {
          type: "snapshot",
          config: { keybindings: [{ command: "terminal.toggle", shortcut }] },
        },
      });
    }),
  );

  it.effect.each([
    { usageLimitSources: true },
    { environmentThemes: true, usageLimitSources: true },
  ])("replays usage sources and removal with %j", (options) =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory(options);
      const session = yield* factory.connect(PREPARED);
      const ready = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(socket, encodeServerConfig(SOURCE_SERVER_CONFIG), options);
      yield* Fiber.join(ready);
      const observed = yield* Queue.unbounded<ServerConfigStreamEventType>();
      yield* session.subscribeServerConfig().pipe(
        Stream.runForEach((event) => Queue.offer(observed, event)),
        Effect.forkChild,
      );
      expect((yield* Queue.take(observed)).type).toBe("snapshot");
      const themes: ServerConfigStreamEventType[] = options.environmentThemes
        ? [{ version: 1, type: "environmentThemesUpdated", payload: { themes: [] } }]
        : [];
      for (const event of themes) {
        yield* publishConfigEvents(socket, [event]);
        expect(yield* Queue.take(observed)).toEqual(event);
      }
      const events: ServerConfigStreamEventType[] = [
        SOURCE_EVENT,
        { version: 1, type: "usageLimitSourcesUpdated", payload: { sources: [] } },
        SOURCE_EVENT,
      ];
      for (const event of events) {
        yield* publishConfigEvents(socket, [event]);
        expect(yield* Queue.take(observed)).toEqual(event);
        const started = yield* Deferred.make<void>();
        const replay = yield* session.subscribeServerConfig(options).pipe(
          Stream.tap(() => Deferred.succeed(started, undefined)),
          Stream.takeUntil((item) => item.type === "keybindingsUpdated"),
          Stream.runCollect,
          Effect.forkChild,
        );
        yield* Deferred.await(started);
        const marker: ServerConfigStreamEventType = {
          version: 1,
          type: "keybindingsUpdated",
          payload: { keybindings: [], issues: [] },
        };
        yield* publishConfigEvents(socket, [marker]);
        expect(yield* Queue.take(observed)).toEqual(marker);
        const replayed = Array.from(yield* Fiber.join(replay));
        expect(replayed.slice(1)).toEqual([...themes, event, marker]);
        let projection = applyServerConfigProjection(Option.none(), {
          version: 1,
          type: "snapshot",
          config: SOURCE_SERVER_CONFIG,
        });
        projection = applyServerConfigProjection(projection, SOURCE_EVENT);
        for (const item of replayed) projection = applyServerConfigProjection(projection, item);
        expect(Option.getOrThrow(projection).config.usageLimitSources).toEqual(
          event.type === "usageLimitSourcesUpdated" && event.payload.sources.length > 0
            ? event.payload.sources
            : undefined,
        );
      }
      expect(socket.sent.map((message) => decodeJson(message)).filter(isRpcRequest)).toHaveLength(
        1,
      );
    }),
  );

  it.effect("replays theme updates and deletion as authoritative events", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory({ environmentThemes: true });
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(socket, ENCODED_THEME_SERVER_CONFIG, {
        environmentThemes: true,
      });
      yield* Fiber.join(readyFiber);

      const firstThemes = [
        {
          id: "nightfall",
          name: "Nightfall",
          appearance: "dark" as const,
          canvas: "#1a1b26",
          accent: "#7aa2f7",
        },
      ];
      const replacementThemes = [
        {
          id: "midnight",
          name: "Midnight",
          appearance: "dark" as const,
          canvas: "#000000",
          accent: "#ffffff",
        },
      ];
      const subscriberStarted = yield* Deferred.make<void>();
      const subscriber = yield* session.subscribeServerConfig({ environmentThemes: true }).pipe(
        Stream.mapEffect((event) =>
          Deferred.succeed(subscriberStarted, undefined).pipe(Effect.as(event)),
        ),
        Stream.take(4),
        Stream.runCollect,
        Effect.forkChild,
      );
      yield* Deferred.await(subscriberStarted);
      yield* publishConfigEvents(socket, [
        {
          version: 1,
          type: "environmentThemesUpdated",
          payload: { themes: firstThemes },
        },
        {
          version: 1,
          type: "environmentThemesUpdated",
          payload: { themes: replacementThemes },
        },
        {
          version: 1,
          type: "environmentThemesUpdated",
          payload: { themes: [] },
        },
      ]);

      const liveEvents = Array.from(yield* Fiber.join(subscriber));
      expect(liveEvents.map((event) => event.type)).toEqual([
        "snapshot",
        "environmentThemesUpdated",
        "environmentThemesUpdated",
        "environmentThemesUpdated",
      ]);
      expect(liveEvents[2]).toMatchObject({ payload: { themes: replacementThemes } });

      const replay = Array.from(
        yield* session
          .subscribeServerConfig({ environmentThemes: true })
          .pipe(Stream.take(2), Stream.runCollect),
      );
      expect(replay.map((event) => event.type)).toEqual(["snapshot", "environmentThemesUpdated"]);
      expect(replay[1]).toMatchObject({ payload: { themes: [] } });

      let projection = applyServerConfigProjection(Option.none(), {
        version: 1,
        type: "snapshot",
        config: THEME_SERVER_CONFIG,
      });
      projection = applyServerConfigProjection(projection, {
        version: 1,
        type: "environmentThemesUpdated",
        payload: { themes: firstThemes },
      });
      for (const event of replay) {
        projection = applyServerConfigProjection(projection, event);
      }
      expect(Option.getOrThrow(projection).config.environmentThemes).toEqual([]);
    }),
  );

  it.effect("recovers a slow subscriber after it misses theme and usage-source deletion", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory({
        environmentThemes: true,
        usageLimitSources: true,
      });
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(
        socket,
        encodeServerConfig({ ...SOURCE_SERVER_CONFIG, providers: [PROVIDER] }),
        { environmentThemes: true, usageLimitSources: true },
      );
      yield* Fiber.join(readyFiber);

      const slowSubscriberStarted = yield* Deferred.make<void>();
      const releaseSlowSubscriber = yield* Deferred.make<void>();
      let firstEvent = true;
      const slowSubscriber = yield* session
        .subscribeServerConfig({ environmentThemes: true, usageLimitSources: true })
        .pipe(
          Stream.mapEffect((event) => {
            if (!firstEvent) return Effect.succeed(event);
            firstEvent = false;
            return Deferred.succeed(slowSubscriberStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseSlowSubscriber)),
              Effect.as(event),
            );
          }),
          Stream.take(4),
          Stream.runCollect,
          Effect.forkChild,
        );
      yield* Deferred.await(slowSubscriberStarted);

      const firstThemes = [
        {
          id: "nightfall",
          name: "Nightfall",
          appearance: "dark" as const,
          canvas: "#1a1b26",
          accent: "#7aa2f7",
        },
      ];
      const themeEvents: ServerConfigStreamEventType[] = [
        {
          version: 1,
          type: "environmentThemesUpdated",
          payload: { themes: firstThemes },
        },
        {
          version: 1,
          type: "environmentThemesUpdated",
          payload: {
            themes: [{ ...firstThemes[0]!, name: "Nightfall 2" }],
          },
        },
        {
          version: 1,
          type: "environmentThemesUpdated",
          payload: { themes: [] },
        },
      ];
      const settingsEvents = Array.from({ length: 65 }, (): ServerConfigStreamEventType => ({
        version: 1,
        type: "settingsUpdated",
        payload: { settings: DEFAULT_SERVER_SETTINGS },
      }));
      const sourceEvents: ServerConfigStreamEventType[] = [
        SOURCE_EVENT,
        { version: 1, type: "usageLimitSourcesUpdated", payload: { sources: [] } },
      ];
      // A delta carries no lists; a subscriber that misses it must still get its result.
      const { models: _models, slashCommands: _commands, skills: _skills, ...status } = PROVIDER;
      const providerEvent: ServerConfigStreamEventType = {
        version: 1,
        type: "providerStatusDeltas",
        payload: {
          providers: [{ ...status, checkedAt: "2026-04-10T00:05:00.000Z", message: "Checked" }],
        },
      };
      const allEvents = [providerEvent, ...themeEvents, ...sourceEvents, ...settingsEvents];
      const observedByFastSubscriber = yield* Queue.unbounded<ServerConfigStreamEventType>();
      yield* session
        .subscribeServerConfig({ environmentThemes: true, usageLimitSources: true })
        .pipe(
          Stream.runForEach((event) => Queue.offer(observedByFastSubscriber, event)),
          Effect.forkChild,
        );
      expect((yield* Queue.take(observedByFastSubscriber)).type).toBe("snapshot");
      for (const event of allEvents) {
        yield* publishConfigEvents(socket, [event]);
        expect(yield* Queue.take(observedByFastSubscriber)).toEqual(event);
      }
      yield* Deferred.succeed(releaseSlowSubscriber, undefined);

      const recovered = Array.from(yield* Fiber.join(slowSubscriber));
      expect(recovered.map((event) => event.type)).toEqual([
        "snapshot",
        "snapshot",
        "environmentThemesUpdated",
        "usageLimitSourcesUpdated",
      ]);
      expect(recovered[1]).toMatchObject({
        config: {
          providers: [{ ...PROVIDER, checkedAt: "2026-04-10T00:05:00.000Z", message: "Checked" }],
        },
      });
      expect(recovered[2]).toMatchObject({ payload: { themes: [] } });
      expect(recovered[3]).toMatchObject({ payload: { sources: [] } });

      let projection = applyServerConfigProjection(Option.none(), {
        version: 1,
        type: "snapshot",
        config: SOURCE_SERVER_CONFIG,
      });
      projection = applyServerConfigProjection(projection, themeEvents[0]!);
      projection = applyServerConfigProjection(projection, SOURCE_EVENT);
      for (const event of recovered.slice(1)) {
        projection = applyServerConfigProjection(projection, event);
      }
      expect(Option.getOrThrow(projection).config.environmentThemes).toEqual([]);
      expect(Option.getOrThrow(projection).config.usageLimitSources).toBeUndefined();
    }),
  );

  it.effect("closes the session when the config source dies", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(socket);
      yield* Fiber.join(readyFiber);

      const closedFiber = yield* session.closed.pipe(Effect.exit, Effect.forkChild);
      socket.serverMessage(
        encodeJson({
          _tag: "Defect",
          defect: encodeDefect(new Error("config stream died")),
        }),
      );

      const closed = yield* Fiber.join(closedFiber);
      expect(Exit.isFailure(closed)).toBe(true);
      if (Exit.isFailure(closed)) {
        expect(Cause.hasDies(closed.cause)).toBe(true);
      }
    }),
  );

  it.effect.each([{ failure: "defect" as const }, { failure: "typed" as const }])(
    "keeps durable config state alive after an owned $failure failure",
    ({ failure }) =>
      Effect.gen(function* () {
        const { factory, sockets } = yield* makeFactory({ environmentThemes: true });
        const firstSession = yield* factory.connect(PREPARED);
        const firstReady = yield* Effect.forkChild(firstSession.ready);
        const firstSocket = yield* awaitSocket(sockets);
        firstSocket.open();
        yield* completeInitialConfig(firstSocket, ENCODED_THEME_SERVER_CONFIG, {
          environmentThemes: true,
        });
        yield* Fiber.join(firstReady);

        const activeSession = yield* SubscriptionRef.make(Option.some(firstSession));
        const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
          target: TARGET,
          state: yield* SubscriptionRef.make(AVAILABLE_CONNECTION_STATE),
          session: activeSession,
          prepared: yield* SubscriptionRef.make(Option.some(PREPARED)),
          connect: Effect.void,
          disconnect: Effect.void,
          retryNow: Effect.void,
        } satisfies EnvironmentSupervisor.EnvironmentSupervisor["Service"]);
        const cache = Persistence.EnvironmentCacheStore.of({
          loadShell: () => Effect.succeedNone,
          saveShell: () => Effect.void,
          loadThread: () => Effect.succeedNone,
          saveThread: () => Effect.void,
          removeThread: () => Effect.void,
          loadServerConfig: () => Effect.succeedNone,
          saveServerConfig: () => Effect.void,
          loadVcsRefs: () => Effect.succeedNone,
          saveVcsRefs: () => Effect.void,
          removeVcsRefs: () => Effect.void,
          clearVcsRefs: () => Effect.void,
          clear: () => Effect.void,
        });
        const configState = yield* makeEnvironmentServerConfigState({
          environmentThemes: true,
        }).pipe(
          Effect.provideService(EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
          Effect.provideService(Persistence.EnvironmentCacheStore, cache),
        );
        const awaitConfig = (predicate: (config: ServerConfigType) => boolean) =>
          SubscriptionRef.changes(configState).pipe(
            Stream.filter(Option.isSome),
            Stream.map((projection) => projection.value.config),
            Stream.filter(predicate),
            Stream.runHead,
            Effect.map(Option.getOrThrow),
          );

        const firstThemes = [
          {
            id: "first-theme",
            name: "First theme",
            appearance: "dark" as const,
            canvas: "#111111",
            accent: "#ffffff",
          },
        ];
        const firstThemeState = yield* awaitConfig(
          (config) => config.environmentThemes?.[0]?.id === "first-theme",
        ).pipe(Effect.forkChild);
        yield* publishConfigEvents(firstSocket, [
          {
            version: 1,
            type: "environmentThemesUpdated",
            payload: { themes: firstThemes },
          },
        ]);
        expect((yield* Fiber.join(firstThemeState)).environmentThemes).toEqual(firstThemes);

        const firstClosed = yield* firstSession.closed.pipe(Effect.exit, Effect.forkChild);
        const firstRequest = yield* awaitRequest(firstSocket);
        firstSocket.serverMessage(
          failure === "defect"
            ? encodeJson({
                _tag: "Defect",
                defect: encodeDefect(new Error("config stream died")),
              })
            : encodeJson({
                _tag: "Exit",
                requestId: firstRequest.id,
                exit: {
                  _tag: "Failure",
                  cause: [
                    {
                      _tag: "Fail",
                      error: {
                        _tag: "EnvironmentAuthorizationError",
                        message: "config subscription rejected",
                        requiredScope: "orchestration:read",
                      },
                    },
                  ],
                },
              }),
        );
        const firstClosedExit = yield* Fiber.join(firstClosed);
        expect(Exit.isFailure(firstClosedExit)).toBe(true);
        if (failure === "typed" && Exit.isFailure(firstClosedExit)) {
          expect(Cause.squash(firstClosedExit.cause)).toBeInstanceOf(ConnectionBlockedError);
          expect(Cause.squash(firstClosedExit.cause)).toMatchObject({ reason: "permission" });
        }
        yield* SubscriptionRef.set(activeSession, Option.none());

        const recoveredConfig = {
          ...THEME_SERVER_CONFIG,
          environment: {
            ...THEME_SERVER_CONFIG.environment,
            label: "Recovered environment",
          },
        } satisfies ServerConfigType;
        const secondSession = yield* factory.connect(PREPARED);
        const secondReady = yield* Effect.forkChild(secondSession.ready);
        const secondSocket = yield* awaitSocket(sockets, 1);
        secondSocket.open();
        yield* completeInitialConfig(secondSocket, encodeServerConfig(recoveredConfig), {
          environmentThemes: true,
        });
        yield* Fiber.join(secondReady);

        const recoveredState = yield* awaitConfig(
          (config) => config.environment.label === "Recovered environment",
        ).pipe(Effect.forkChild);
        yield* SubscriptionRef.set(activeSession, Option.some(secondSession));
        expect((yield* Fiber.join(recoveredState)).environmentThemes).toEqual(firstThemes);

        const recoveredThemes = [
          {
            id: "recovered-theme",
            name: "Recovered theme",
            appearance: "dark" as const,
            canvas: "#000000",
            accent: "#eeeeee",
          },
        ];
        const liveRecoveredState = yield* awaitConfig(
          (config) => config.environmentThemes?.[0]?.id === "recovered-theme",
        ).pipe(Effect.forkChild);
        yield* publishConfigEvents(secondSocket, [
          {
            version: 1,
            type: "environmentThemesUpdated",
            payload: { themes: recoveredThemes },
          },
        ]);
        expect((yield* Fiber.join(liveRecoveredState)).environmentThemes).toEqual(recoveredThemes);
      }),
  );

  it.effect("rejects a server config for a different environment", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(Effect.flip(session.ready));
      const configFiber = yield* session
        .subscribeServerConfig({})
        .pipe(Stream.runHead, Effect.flip, Effect.forkChild);
      const customConfigFiber = yield* session
        .subscribeServerConfig({ environmentThemes: true })
        .pipe(Stream.runHead, Effect.flip, Effect.forkChild);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(socket, {
        ...ENCODED_SERVER_CONFIG,
        environment: {
          ...ENCODED_SERVER_CONFIG.environment,
          environmentId: "environment-2",
        },
      });

      const error = yield* Fiber.join(readyFiber);
      expect(error).toMatchObject({
        reason: "configuration",
        message: "Connected environment environment-2 does not match environment-1.",
      });
      expect((yield* Fiber.join(configFiber))._tag).toBe("RpcClientError");
      expect((yield* Fiber.join(customConfigFiber))._tag).toBe("RpcClientError");
    }),
  );

  it.effect("keeps reading replies after closing a stream with a full buffer", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(socket);
      yield* Fiber.join(readyFiber);

      const consuming = yield* Deferred.make<void>();
      const streamFiber = yield* session.client[WS_METHODS.subscribeServerConfig]({}).pipe(
        Stream.runForEach(() =>
          Deferred.succeed(consuming, undefined).pipe(Effect.andThen(Effect.never)),
        ),
        Effect.forkChild,
      );
      const streamRequest = yield* awaitRequest(socket, 1);
      const snapshot = { version: 1, type: "snapshot", config: ENCODED_SERVER_CONFIG };
      socket.serverMessage(
        encodeJson({
          _tag: "Chunk",
          requestId: streamRequest.id,
          values: Array.from({ length: 64 }, () => snapshot),
        }),
      );
      yield* Deferred.await(consuming);
      yield* Fiber.interrupt(streamFiber);

      const probeFiber = yield* Effect.forkChild(session.probe);
      const probeRequest = yield* awaitRequest(socket, 2);
      expect(probeRequest).toMatchObject({ tag: WS_METHODS.serverProbe });
      socket.serverMessage(
        encodeJson({
          _tag: "Exit",
          requestId: probeRequest.id,
          exit: { _tag: "Success", value: {} },
        }),
      );
      yield* Fiber.join(probeFiber);
    }),
  );

  it.effect("reads the host clock from each connection's config, dropping it when absent", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const connectWith = (config: unknown) =>
        Effect.scoped(
          Effect.gen(function* () {
            const socketIndex = sockets.length;
            const session = yield* factory.connect(PREPARED);
            const ready = yield* Effect.forkChild(session.ready);
            const socket = yield* awaitSocket(sockets, socketIndex);
            socket.open();
            yield* completeInitialConfig(socket, config);
            yield* Fiber.join(ready);
          }),
        );

      yield* connectWith({ ...ENCODED_SERVER_CONFIG, serverTime: "1970-01-01T01:00:00.000Z" });
      expect(toServerClock(PREPARED.environmentId, 0)).toBe(3_600_000);
      yield* connectWith(ENCODED_SERVER_CONFIG);
      expect(toServerClock(PREPARED.environmentId, 0)).toBe(0);
    }),
  );

  it.effect("reaches ready when a newer server sends unknown config members", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();

      const shortcut = {
        key: "p",
        metaKey: false,
        ctrlKey: false,
        shiftKey: false,
        altKey: false,
        modKey: true,
      };
      yield* completeInitialConfig(socket, {
        ...ENCODED_SERVER_CONFIG,
        keybindings: [
          { command: "someFuture.toggle", shortcut },
          { command: "terminal.toggle", shortcut },
        ],
        issues: [{ kind: "keybindings.future-issue", message: "From a newer server" }],
        availableEditors: ["some-future-editor", "zed"],
      });
      yield* Fiber.join(readyFiber);

      const config = yield* session.initialConfig;
      expect(config.keybindings).toEqual([{ command: "terminal.toggle", shortcut }]);
      expect(config.issues).toEqual([]);
      expect(config.availableEditors).toEqual(["zed"]);
    }),
  );

  it.effect(
    "digests mid-stream lagged config snapshots while preserving themes, sources, and replay",
    () =>
      Effect.gen(function* () {
        const options = { environmentThemes: true, usageLimitSources: true };
        const { factory, sockets } = yield* makeFactory(options);
        const session = yield* factory.connect(PREPARED);
        const readyFiber = yield* Effect.forkChild(session.ready);
        const socket = yield* awaitSocket(sockets);
        socket.open();
        yield* completeInitialConfig(socket, encodeServerConfig(SOURCE_SERVER_CONFIG), options);
        yield* Fiber.join(readyFiber);

        const observed = yield* Queue.unbounded<ServerConfigStreamEventType>();
        const activeFiber = yield* session.subscribeServerConfig(options).pipe(
          Stream.runForEach((event) => Queue.offer(observed, event)),
          Effect.forkChild,
        );
        expect((yield* Queue.take(observed)).type).toBe("snapshot");

        const themesEvent: ServerConfigStreamEventType = {
          version: 1,
          type: "environmentThemesUpdated",
          payload: {
            themes: [
              {
                id: "nightfall",
                name: "Nightfall",
                appearance: "dark",
                canvas: "#1a1b26",
                accent: "#7aa2f7",
              },
            ],
          },
        };
        const laggedConfig: ServerConfigType = {
          ...SOURCE_SERVER_CONFIG,
          cwd: "/tmp/lagged-recovered",
          providers: [PROVIDER],
        };
        const laggedSnapshot: ServerConfigStreamEventType = {
          version: 1,
          type: "snapshot",
          config: laggedConfig,
        };
        const postLagSettings: ServerConfigStreamEventType = {
          version: 1,
          type: "settingsUpdated",
          payload: { settings: DEFAULT_SERVER_SETTINGS },
        };
        yield* publishConfigEvents(socket, [
          themesEvent,
          SOURCE_EVENT,
          laggedSnapshot,
          postLagSettings,
        ]);

        const received = [
          yield* Queue.take(observed),
          yield* Queue.take(observed),
          yield* Queue.take(observed),
          yield* Queue.take(observed),
        ];
        expect(received.map((event) => event.type)).toEqual([
          "environmentThemesUpdated",
          "usageLimitSourcesUpdated",
          "snapshot",
          "settingsUpdated",
        ]);
        expect(received[2]).toEqual(laggedSnapshot);

        let projection = applyServerConfigProjection(Option.none(), {
          version: 1,
          type: "snapshot",
          config: SOURCE_SERVER_CONFIG,
        });
        for (const event of received) {
          projection = applyServerConfigProjection(projection, event);
        }
        const projected = Option.getOrThrow(projection).config;
        expect(projected.cwd).toBe("/tmp/lagged-recovered");
        expect(projected.providers).toEqual([PROVIDER]);
        expect(projected.environmentThemes).toEqual(themesEvent.payload.themes);
        expect(projected.usageLimitSources).toEqual(SOURCE_EVENT.payload.sources);

        const replay = Array.from(
          yield* session.subscribeServerConfig(options).pipe(Stream.take(3), Stream.runCollect),
        );
        expect(replay.map((event) => event.type)).toEqual([
          "snapshot",
          "environmentThemesUpdated",
          "usageLimitSourcesUpdated",
        ]);
        expect(replay[0]).toMatchObject({
          type: "snapshot",
          config: { cwd: "/tmp/lagged-recovered", providers: [PROVIDER] },
        });
        expect(replay[1]).toEqual(themesEvent);
        expect(replay[2]).toEqual(SOURCE_EVENT);
        expect(socket.sent.map((message) => decodeJson(message)).filter(isRpcRequest)).toHaveLength(
          1,
        );
        yield* Fiber.interrupt(activeFiber);
      }),
  );

  it.effect("moves durable shell and thread streams across a live socket handoff", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const oldScope = yield* Scope.fork(yield* Scope.Scope);
      const old = yield* factory.connect(PREPARED).pipe(Scope.provide(oldScope));
      const first = yield* awaitSocket(sockets);
      first.open();
      yield* completeInitialConfig(first);
      yield* old.ready;

      const active = yield* SubscriptionRef.make(Option.some(old));
      const supervisor = EnvironmentSupervisor.EnvironmentSupervisor.of({
        target: TARGET,
        state: yield* SubscriptionRef.make(AVAILABLE_CONNECTION_STATE),
        session: active,
        prepared: yield* SubscriptionRef.make(Option.some(PREPARED)),
        connect: Effect.void,
        disconnect: Effect.void,
        retryNow: Effect.void,
      });
      const shell = ORCHESTRATION_V2_WS_METHODS.subscribeShell;
      const thread = ORCHESTRATION_V2_WS_METHODS.subscribeThread;
      const streams = yield* Stream.merge(
        subscribe(shell, { requestCompletionMarker: true }),
        subscribe(thread, { threadId: v2ThreadId, requestCompletionMarker: true }),
      ).pipe(
        Stream.take(2),
        Stream.runCollect,
        Effect.provideService(EnvironmentSupervisor.EnvironmentSupervisor, supervisor),
        Effect.forkChild,
      );
      yield* awaitRequest(first, 2);
      const next = yield* factory.connect(PREPARED);
      const second = yield* awaitSocket(sockets, 1);
      second.open();
      yield* completeInitialConfig(second);
      yield* next.ready;
      yield* SubscriptionRef.set(active, Option.some(next));
      yield* Scope.close(oldScope, Exit.void);
      expect(first.readyState).toBe(TestWebSocket.CLOSED);
      const requests = [yield* awaitRequest(second, 1), yield* awaitRequest(second, 2)];
      expect(new Set(requests.map((request) => request.tag))).toEqual(new Set([shell, thread]));
      for (const { id } of requests) {
        second.serverMessage(
          encodeJson({
            _tag: "Chunk",
            requestId: id,
            values: [{ kind: "synchronized" }],
          }),
        );
      }
      expect((yield* Fiber.join(streams)).map((row) => row.kind)).toEqual([
        "synchronized",
        "synchronized",
      ]);
    }),
  );

  it.effect("digests mid-stream lagged shell and thread snapshots on active WS subscriptions", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(socket);
      yield* Fiber.join(readyFiber);

      const shellReceived = yield* Queue.unbounded<OrchestrationV2ShellStreamItemType>();
      const threadReceived = yield* Queue.unbounded<OrchestrationV2ThreadStreamItemType>();
      const shellFiber = yield* session.client[ORCHESTRATION_V2_WS_METHODS.subscribeShell]({
        requestCompletionMarker: true,
      }).pipe(
        Stream.runForEach((item) => Queue.offer(shellReceived, item)),
        Effect.forkChild,
      );
      const shellRequest = yield* awaitRequest(socket, 1);
      expect(shellRequest.tag).toBe(ORCHESTRATION_V2_WS_METHODS.subscribeShell);

      const threadFiber = yield* session.client[ORCHESTRATION_V2_WS_METHODS.subscribeThread]({
        threadId: v2ThreadId,
        requestCompletionMarker: true,
        acceptCompactIds: true,
      }).pipe(
        Stream.runForEach((item) => Queue.offer(threadReceived, item)),
        Effect.forkChild,
      );
      const threadRequest = yield* awaitRequest(socket, 2);
      expect(threadRequest.tag).toBe(ORCHESTRATION_V2_WS_METHODS.subscribeThread);

      const initialShell: OrchestrationV2ShellStreamItemType = {
        kind: "snapshot",
        snapshot: { ...v2ShellSnapshot, snapshotSequence: 1 },
      };
      const laggedShell: OrchestrationV2ShellStreamItemType = {
        kind: "snapshot",
        snapshot: {
          ...v2ShellSnapshot,
          snapshotSequence: 10,
          threads: [{ ...v2ThreadShell, title: "Shell after lag" }],
        },
      };
      const postLagShellDelta: OrchestrationV2ShellStreamItemType = {
        kind: "thread.updated",
        sequence: 11,
        location: "active",
        thread: { ...v2ThreadShell, title: "Shell live delta" },
      };
      socket.serverMessage(
        encodeJson({
          _tag: "Chunk",
          requestId: shellRequest.id,
          values: [
            encodeShellStreamItem(initialShell),
            encodeShellStreamItem({ kind: "synchronized" }),
            encodeShellStreamItem(laggedShell),
            encodeShellStreamItem({ kind: "synchronized" }),
            encodeShellStreamItem(postLagShellDelta),
          ],
        }),
      );

      const initialThread: OrchestrationV2ThreadStreamItemType = {
        kind: "snapshot",
        snapshotSequence: 2,
        projection: v2Projection,
        idTable: true,
      };
      const laggedThread: OrchestrationV2ThreadStreamItemType = {
        kind: "snapshot",
        snapshotSequence: 12,
        projection: {
          ...v2Projection,
          thread: { ...v2Projection.thread, title: "Thread after lag" },
        },
        idTable: true,
      };
      socket.serverMessage(
        encodeJson({
          _tag: "Chunk",
          requestId: threadRequest.id,
          values: [
            encodeThreadStreamItem(initialThread),
            encodeThreadStreamItem({ kind: "synchronized" }),
            encodeThreadStreamItem(laggedThread),
            encodeThreadStreamItem({ kind: "synchronized" }),
          ],
        }),
      );

      const shellItems = [
        yield* Queue.take(shellReceived),
        yield* Queue.take(shellReceived),
        yield* Queue.take(shellReceived),
        yield* Queue.take(shellReceived),
        yield* Queue.take(shellReceived),
      ];
      expect(shellItems.map((item) => item.kind)).toEqual([
        "snapshot",
        "synchronized",
        "snapshot",
        "synchronized",
        "thread.updated",
      ]);
      expect(shellItems[2]).toEqual(decodeShellItem(encodeShellStreamItem(laggedShell)));
      expect(shellItems[4]).toEqual(decodeShellItem(encodeShellStreamItem(postLagShellDelta)));

      const threadItems = [
        yield* Queue.take(threadReceived),
        yield* Queue.take(threadReceived),
        yield* Queue.take(threadReceived),
        yield* Queue.take(threadReceived),
      ];
      expect(threadItems.map((item) => item.kind)).toEqual([
        "snapshot",
        "synchronized",
        "snapshot",
        "synchronized",
      ]);
      expect(threadItems[2]).toMatchObject({
        kind: "snapshot",
        snapshotSequence: 12,
        projection: { thread: { title: "Thread after lag" } },
      });
      expect(socket.sent.map((message) => decodeJson(message)).filter(isRpcRequest)).toHaveLength(
        3,
      );
      yield* Fiber.interrupt(shellFiber);
      yield* Fiber.interrupt(threadFiber);
    }),
  );

  it.effect("fails active and late config subscribers when server ends config stream cleanly", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      socket.open();
      yield* completeInitialConfig(socket);
      yield* Fiber.join(readyFiber);

      const started = yield* Deferred.make<void>();
      const activeErrorFiber = yield* session.subscribeServerConfig({}).pipe(
        Stream.tap(() => Deferred.succeed(started, undefined)),
        Stream.runDrain,
        Effect.flip,
        Effect.forkChild,
      );
      yield* Deferred.await(started);

      const request = yield* awaitRequest(socket);
      const closedFiber = yield* Effect.flip(session.closed).pipe(Effect.forkChild);
      socket.serverMessage(
        encodeJson({
          _tag: "Exit",
          requestId: request.id,
          exit: { _tag: "Success", value: null },
        }),
      );

      const closedError = yield* Fiber.join(closedFiber);
      expect(closedError).toBeInstanceOf(ConnectionTransientError);
      expect(yield* Fiber.join(activeErrorFiber)).toMatchObject({ _tag: "RpcClientError" });
      const lateError = yield* session.subscribeServerConfig({}).pipe(Stream.runHead, Effect.flip);
      expect(lateError).toMatchObject({ _tag: "RpcClientError" });
    }),
  );

  it.effect("releases config subscribers when the session scope closes", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const started = yield* Deferred.make<void>();
      let detachedSubscriber:
        | Fiber.Fiber<
            void,
            Stream.Error<ReturnType<RpcSession.RpcSession["subscribeServerConfig"]>>
          >
        | undefined;
      let closedSession: RpcSession.RpcSession | undefined;

      yield* Effect.scoped(
        Effect.gen(function* () {
          const session = yield* factory.connect(PREPARED);
          closedSession = session;
          const readyFiber = yield* Effect.forkChild(session.ready);
          const socket = yield* awaitSocket(sockets);
          socket.open();
          yield* completeInitialConfig(socket);
          yield* Fiber.join(readyFiber);

          detachedSubscriber = yield* session.subscribeServerConfig({}).pipe(
            Stream.tap(() => Deferred.succeed(started, undefined)),
            Stream.runDrain,
            Effect.forkDetach,
          );
          yield* Deferred.await(started);
        }),
      );

      expect(detachedSubscriber).toBeDefined();
      yield* Fiber.join(detachedSubscriber!);
      const lateError = yield* closedSession!
        .subscribeServerConfig({})
        .pipe(Stream.runHead, Effect.flip);
      expect(lateError).toMatchObject({ _tag: "RpcClientError" });
    }),
  );

  it.effect(
    "sets quietLocal=1 and disables idle pings only for native desktop loopback primary",
    () =>
      Effect.gen(function* () {
        const loopbackTarget = new PrimaryConnectionTarget({
          environmentId: TARGET.environmentId,
          label: TARGET.label,
          httpBaseUrl: "http://127.0.0.1:3773",
          wsBaseUrl: "ws://127.0.0.1:3773",
        });
        const loopbackPrepared: PreparedConnection = {
          ...PREPARED,
          httpBaseUrl: loopbackTarget.httpBaseUrl,
          socketUrl: "ws://127.0.0.1:3773/ws?wsTicket=test",
          target: loopbackTarget,
        };
        const pingFrames = (socket: TestWebSocket) =>
          socket.sent.filter((raw) => (decodeJson(raw) as { _tag?: string })._tag === "Ping");

        // Native desktop on loopback primary -> quietLocal=1 and 0 pings even when idle for minutes.
        const desktop = yield* makeFactory({}, "desktop");
        const desktopSession = yield* desktop.factory.connect(loopbackPrepared);
        const desktopReady = yield* Effect.forkChild(desktopSession.ready);
        const desktopSocket = yield* awaitSocket(desktop.sockets);
        expect(new URL(desktopSocket.url).searchParams.get("quietLocal")).toBe("1");
        desktopSocket.open();
        yield* completeInitialConfig(desktopSocket);
        yield* Fiber.join(desktopReady);
        yield* TestClock.adjust("5 minutes");
        expect(pingFrames(desktopSocket)).toHaveLength(0);

        // Web browser on loopback primary -> never sets quietLocal (strips any incoming param) and pings on idle.
        const web = yield* makeFactory({}, "web");
        const webSession = yield* web.factory.connect({
          ...loopbackPrepared,
          socketUrl: "ws://127.0.0.1:3773/ws?wsTicket=test&quietLocal=1",
        });
        const webReady = yield* Effect.forkChild(webSession.ready);
        const webSocket = yield* awaitSocket(web.sockets);
        expect(new URL(webSocket.url).searchParams.has("quietLocal")).toBe(false);
        webSocket.open();
        yield* completeInitialConfig(webSocket);
        yield* Fiber.join(webReady);
        yield* TestClock.adjust("29999 millis");
        expect(pingFrames(webSocket)).toHaveLength(0);
        yield* TestClock.adjust("1 millis");
        expect(pingFrames(webSocket)).toHaveLength(1);

        // Native desktop on non-primary Bearer loopback or remote URL -> never sets quietLocal.
        const bearerLoopback: PreparedConnection = {
          ...loopbackPrepared,
          target: new BearerConnectionTarget({
            environmentId: TARGET.environmentId,
            label: TARGET.label,
            connectionId: "bearer:local-wsl",
          }),
        };
        yield* desktop.factory.connect(bearerLoopback);
        const bearerSocket = yield* awaitSocket(desktop.sockets, 1);
        expect(new URL(bearerSocket.url).searchParams.has("quietLocal")).toBe(false);
        bearerSocket.close(1000);

        yield* desktop.factory.connect(PREPARED);
        const remoteSocket = yield* awaitSocket(desktop.sockets, 2);
        expect(new URL(remoteSocket.url).searchParams.has("quietLocal")).toBe(false);
        remoteSocket.close(1000);

        // Unspecified surface without clientSurface=desktop -> safe default (no quietLocal).
        const plain = yield* makeFactory();
        yield* plain.factory.connect(loopbackPrepared);
        const plainSocket = yield* awaitSocket(plain.sockets);
        expect(new URL(plainSocket.url).searchParams.has("quietLocal")).toBe(false);
        plainSocket.close(1000);

        // Also verify clientSurface=desktop URL fallback when ClientPresentation is absent.
        yield* plain.factory.connect({
          ...loopbackPrepared,
          socketUrl: "ws://127.0.0.1:3773/ws?clientSurface=desktop&wsTicket=test",
        });
        const fallbackDesktopSocket = yield* awaitSocket(plain.sockets, 1);
        expect(new URL(fallbackDesktopSocket.url).searchParams.get("quietLocal")).toBe("1");
        fallbackDesktopSocket.close(1000);

        // Explicit options.quietLocal=false overrides desktop surface.
        const optOut = yield* makeFactory({ quietLocal: false }, "desktop");
        yield* optOut.factory.connect(loopbackPrepared);
        const optOutSocket = yield* awaitSocket(optOut.sockets);
        expect(new URL(optOutSocket.url).searchParams.has("quietLocal")).toBe(false);
        optOutSocket.close(1000);
      }).pipe(Effect.scoped, Effect.provide(TestClock.layer())),
  );

  it.effect("uses idle 30s ping cadence and reports ping timeout after 15s silence", () =>
    Effect.gen(function* () {
      const { factory, sockets } = yield* makeFactory();
      const session = yield* factory.connect(PREPARED);
      const readyFiber = yield* Effect.forkChild(session.ready);
      const socket = yield* awaitSocket(sockets);
      const pingFrames = () =>
        socket.sent.filter((raw) => (decodeJson(raw) as { _tag?: string })._tag === "Ping");

      socket.open();
      yield* completeInitialConfig(socket);
      yield* Fiber.join(readyFiber);

      // Idle: no 5s ping storm; first ping fires at 30s.
      yield* TestClock.adjust("29999 millis");
      expect(pingFrames()).toHaveLength(0);
      yield* TestClock.adjust("1 millis");
      expect(pingFrames()).toHaveLength(1);

      // Pong keeps the session alive and resets the 30s idle window.
      socket.serverMessage(encodeJson({ _tag: "Pong" }));
      yield* TestClock.adjust("29999 millis");
      expect(pingFrames()).toHaveLength(1);
      yield* TestClock.adjust("1 millis");
      expect(pingFrames()).toHaveLength(2);

      // Unanswered ping fails session.closed strictly after 15s and closes the socket.
      const closedFiber = yield* Effect.flip(session.closed).pipe(Effect.forkChild);
      yield* TestClock.adjust("14999 millis");
      expect(closedFiber.pollUnsafe()).toBeUndefined();
      yield* TestClock.adjust("1 millis");
      const error = yield* Fiber.join(closedFiber);
      expect(error).toBeInstanceOf(ConnectionTransientError);
      expect(error.message).toContain("Test environment stopped responding for 15s.");
      expect(socket.readyState).toBe(TestWebSocket.CLOSED);
    }).pipe(Effect.scoped, Effect.provide(TestClock.layer())),
  );
});
