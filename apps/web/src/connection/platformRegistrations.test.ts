import {
  EnvironmentId,
  PRIMARY_LOCAL_ENVIRONMENT_ID,
  type DesktopEnvironmentBootstrap,
} from "@coop-code/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { vi } from "vite-plus/test";
import {
  ConnectionTransientError,
  type PlatformConnectionRegistration,
  PrimaryConnectionRegistration,
  PrimaryConnectionTarget,
} from "@coop-code/client-runtime/connection";
import {
  __resetDesktopPrimaryAuthForTests,
  peekCachedDesktopPrimaryBearerToken,
  readDesktopPrimaryBearerToken,
} from "../environments/primary/desktopAuth";
import {
  createPlatformRegistrationsStream,
  nextPlatformRegistrationDelayMs,
  resolvePrimaryEnvironmentTargetFromBootstraps,
} from "./platformRegistrations";

describe("platform registration scheduling", () => {
  const makePrimaryRegistration = (httpBaseUrl: string, wsBaseUrl: string) =>
    new PrimaryConnectionRegistration({
      target: new PrimaryConnectionTarget({
        environmentId: EnvironmentId.make("environment-primary"),
        label: "Local",
        httpBaseUrl,
        wsBaseUrl,
      }),
    });

  const target3773 = {
    source: "desktop-managed" as const,
    target: {
      httpBaseUrl: "http://127.0.0.1:3773/",
      wsBaseUrl: "ws://127.0.0.1:3773/",
    },
  };

  it("parks idle when primary is cached on web or event-driven desktop, and keeps fallback poll otherwise", () => {
    const cache = new Map([
      [
        PRIMARY_LOCAL_ENVIRONMENT_ID,
        {
          signature: "primary|http://127.0.0.1:3773/|ws://127.0.0.1:3773/",
          registration: makePrimaryRegistration("http://127.0.0.1:3773/", "ws://127.0.0.1:3773/"),
        },
      ],
    ]);

    expect(
      nextPlatformRegistrationDelayMs({
        primaryTopologyRead: { _tag: "Success", target: target3773 },
        cache,
        nowEpochMs: 1_000,
        hasDesktopBridge: false,
        hasTopologyChangeEvent: false,
      }),
    ).toBeNull();

    expect(
      nextPlatformRegistrationDelayMs({
        primaryTopologyRead: { _tag: "Success", target: target3773 },
        cache,
        nowEpochMs: 1_000,
        hasDesktopBridge: true,
        hasTopologyChangeEvent: true,
      }),
    ).toBeNull();

    expect(
      nextPlatformRegistrationDelayMs({
        primaryTopologyRead: { _tag: "Success", target: target3773 },
        cache,
        nowEpochMs: 1_000,
        hasDesktopBridge: true,
        hasTopologyChangeEvent: false,
      }),
    ).toBe(3_000);
  });

  it("retries unresolved startup, topology failures, desktop empty bootstraps, and scheduled credential refreshes", () => {
    const empty = new Map();
    expect(
      nextPlatformRegistrationDelayMs({
        primaryTopologyRead: { _tag: "Failure", cause: new Error("IPC failed") },
        cache: empty,
        nowEpochMs: 1_000,
        hasDesktopBridge: true,
        hasTopologyChangeEvent: true,
      }),
    ).toBe(3_000);

    expect(
      nextPlatformRegistrationDelayMs({
        primaryTopologyRead: { _tag: "Success", target: target3773 },
        cache: empty,
        nowEpochMs: 1_000,
        hasDesktopBridge: true,
        hasTopologyChangeEvent: true,
      }),
    ).toBe(3_000);

    expect(
      nextPlatformRegistrationDelayMs({
        primaryTopologyRead: { _tag: "Success", target: null },
        cache: empty,
        nowEpochMs: 1_000,
        hasDesktopBridge: true,
        hasTopologyChangeEvent: true,
      }),
    ).toBe(3_000);

    expect(
      nextPlatformRegistrationDelayMs({
        primaryTopologyRead: { _tag: "Success", target: null },
        cache: empty,
        nowEpochMs: 1_000,
        hasDesktopBridge: false,
        hasTopologyChangeEvent: false,
      }),
    ).toBeNull();

    const expiring = new Map([
      [
        PRIMARY_LOCAL_ENVIRONMENT_ID,
        {
          signature: "primary|http://127.0.0.1:3773/|ws://127.0.0.1:3773/",
          registration: makePrimaryRegistration("http://127.0.0.1:3773/", "ws://127.0.0.1:3773/"),
          refreshAtEpochMs: 15_000,
        },
      ],
    ]);
    expect(
      nextPlatformRegistrationDelayMs({
        primaryTopologyRead: { _tag: "Success", target: target3773 },
        cache: expiring,
        nowEpochMs: 10_000,
        hasDesktopBridge: true,
        hasTopologyChangeEvent: true,
      }),
    ).toBe(5_000);
  });

  it("resolves loopback primary bootstrap and rejects incomplete bootstrap entries", () => {
    const valid: ReadonlyArray<DesktopEnvironmentBootstrap> = [
      {
        id: PRIMARY_LOCAL_ENVIRONMENT_ID,
        label: "Local",
        httpBaseUrl: "http://127.0.0.1:4888",
        wsBaseUrl: "ws://127.0.0.1:4888",
      },
    ];
    expect(resolvePrimaryEnvironmentTargetFromBootstraps(valid)).toEqual({
      _tag: "Success",
      target: {
        source: "desktop-managed",
        target: {
          httpBaseUrl: "http://127.0.0.1:4888/",
          wsBaseUrl: "ws://127.0.0.1:4888/",
        },
      },
    });

    const incomplete: ReadonlyArray<DesktopEnvironmentBootstrap> = [
      {
        id: PRIMARY_LOCAL_ENVIRONMENT_ID,
        label: "Local",
        httpBaseUrl: "http://127.0.0.1:4888",
        wsBaseUrl: null,
      },
    ];
    expect(resolvePrimaryEnvironmentTargetFromBootstraps(incomplete)._tag).toBe("Failure");
  });
});

describe("createPlatformRegistrationsStream", () => {
  const makePrimary = (httpBaseUrl: string, wsBaseUrl: string) =>
    new PrimaryConnectionRegistration({
      target: new PrimaryConnectionTarget({
        environmentId: EnvironmentId.make("environment-primary"),
        label: "Local",
        httpBaseUrl,
        wsBaseUrl,
      }),
    });

  it.effect("stops polling after discovery on event-driven desktop and wakes on restart", () =>
    Effect.gen(function* () {
      const listeners = new Set<() => void>();
      let readTargetCalls = 0;
      let loadCalls = 0;
      const asyncBootstraps: ReadonlyArray<DesktopEnvironmentBootstrap> = [
        {
          id: PRIMARY_LOCAL_ENVIRONMENT_ID,
          label: "Local",
          httpBaseUrl: "http://127.0.0.1:4888/",
          wsBaseUrl: "ws://127.0.0.1:4888/",
        },
      ];
      const emitted: Array<ReadonlyArray<PlatformConnectionRegistration>> = [];
      const stream = createPlatformRegistrationsStream({
        readPrimaryTarget: () => {
          readTargetCalls += 1;
          return {
            _tag: "Success",
            target: {
              source: "desktop-managed",
              target: {
                httpBaseUrl: "http://127.0.0.1:3773/",
                wsBaseUrl: "ws://127.0.0.1:3773/",
              },
            },
          };
        },
        loadPrimaryRegistration: (resolved) =>
          Effect.sync(() => {
            loadCalls += 1;
            return makePrimary(resolved.target.httpBaseUrl, resolved.target.wsBaseUrl);
          }),
        resolveBridge: () => ({
          onLocalEnvironmentBootstrapsChanged: (listener) => {
            listeners.add(listener);
            return () => {
              listeners.delete(listener);
            };
          },
          readLocalEnvironmentBootstraps: async () => asyncBootstraps,
        }),
      });

      const fiber = yield* Stream.runForEach(stream, (regs) =>
        Effect.sync(() => {
          emitted.push(regs);
        }),
      ).pipe(Effect.forkScoped);

      yield* Effect.yieldNow;
      yield* TestClock.adjust("1 millis");
      expect(readTargetCalls).toBe(1);
      expect(loadCalls).toBe(1);
      expect(emitted).toHaveLength(1);

      yield* TestClock.adjust("10 minutes");
      expect(readTargetCalls).toBe(1);
      expect(loadCalls).toBe(1);
      expect(emitted).toHaveLength(1);

      for (const listener of listeners) {
        listener();
      }
      yield* TestClock.adjust("1 millis");
      yield* Effect.promise(async () => {
        await Promise.resolve();
        await Promise.resolve();
      });
      yield* TestClock.adjust("1 millis");
      expect(loadCalls).toBe(2);
      expect(emitted).toHaveLength(2);
      expect(emitted[1]?.[0]?.target._tag).toBe("PrimaryConnectionTarget");
      if (emitted[1]?.[0]?.target._tag === "PrimaryConnectionTarget") {
        expect(emitted[1][0].target.httpBaseUrl).toBe("http://127.0.0.1:4888/");
      }

      yield* TestClock.adjust("10 minutes");
      expect(loadCalls).toBe(2);
      expect(emitted).toHaveLength(2);

      yield* Fiber.interrupt(fiber);
      expect(listeners.size).toBe(0);
    }),
  );

  it.effect("retries every 3s during startup failure and parks once discovered", () =>
    Effect.gen(function* () {
      let loadCalls = 0;
      const emitted: Array<ReadonlyArray<PlatformConnectionRegistration>> = [];
      const stream = createPlatformRegistrationsStream({
        readPrimaryTarget: () => ({
          _tag: "Success",
          target: {
            source: "window-origin",
            target: {
              httpBaseUrl: "http://127.0.0.1:3773/",
              wsBaseUrl: "ws://127.0.0.1:3773/",
            },
          },
        }),
        loadPrimaryRegistration: (resolved) => {
          loadCalls += 1;
          if (loadCalls === 1) {
            return Effect.fail(
              new ConnectionTransientError({
                reason: "endpoint-unavailable",
                detail: "booting",
              }),
            );
          }
          return Effect.succeed(
            makePrimary(resolved.target.httpBaseUrl, resolved.target.wsBaseUrl),
          );
        },
        resolveBridge: () => undefined,
      });

      const fiber = yield* Stream.runForEach(stream, (regs) =>
        Effect.sync(() => {
          emitted.push(regs);
        }),
      ).pipe(Effect.forkScoped);

      yield* Effect.yieldNow;
      yield* TestClock.adjust("1 millis");
      expect(loadCalls).toBe(1);
      expect(emitted).toEqual([[]]);

      yield* TestClock.adjust("2998 millis");
      expect(loadCalls).toBe(1);

      yield* TestClock.adjust("1 millis");
      expect(loadCalls).toBe(2);
      expect(emitted).toHaveLength(2);
      expect(emitted[1]).toHaveLength(1);

      yield* TestClock.adjust("10 minutes");
      expect(loadCalls).toBe(2);
      expect(emitted).toHaveLength(2);

      yield* Fiber.interrupt(fiber);
    }),
  );

  it.effect("recovers a stale initial port after a missed event and one lost IPC reply", () =>
    Effect.gen(function* () {
      const stale = "http://127.0.0.1:3773/";
      const current = "http://127.0.0.1:4888/";
      let reads = 0;
      const attempts: string[] = [];
      const stream = createPlatformRegistrationsStream({
        readPrimaryTarget: () => ({
          _tag: "Success",
          target: {
            source: "desktop-managed",
            target: { httpBaseUrl: stale, wsBaseUrl: "ws://127.0.0.1:3773/" },
          },
        }),
        loadPrimaryRegistration: ({ target }) => {
          attempts.push(target.httpBaseUrl);
          if (target.httpBaseUrl === stale) {
            return Effect.fail(
              new ConnectionTransientError({
                reason: "endpoint-unavailable",
                detail: "previous process exited",
              }),
            );
          }
          return Effect.succeed(makePrimary(target.httpBaseUrl, target.wsBaseUrl));
        },
        resolveBridge: () => ({
          onLocalEnvironmentBootstrapsChanged: () => vi.fn(),
          readLocalEnvironmentBootstraps: async () => {
            reads += 1;
            if (reads === 1) return Promise.withResolvers<never>().promise;
            return [
              {
                id: PRIMARY_LOCAL_ENVIRONMENT_ID,
                label: "Local",
                httpBaseUrl: current,
                wsBaseUrl: "ws://127.0.0.1:4888/",
              },
            ];
          },
        }),
      });
      const fiber = yield* Stream.runForEach(stream, () => Effect.void).pipe(Effect.forkScoped);
      yield* Effect.yieldNow;
      yield* TestClock.adjust("1 millis");
      expect(attempts).toEqual([stale]);
      expect(reads).toBe(0);
      yield* TestClock.adjust("3 seconds");
      expect(reads).toBe(1);
      yield* TestClock.adjust("15 seconds");
      yield* Effect.yieldNow;
      yield* TestClock.adjust("1 millis");
      expect(attempts).toEqual([stale, current]);
      yield* TestClock.adjust("10 minutes");
      expect(reads).toBe(2);
      yield* Fiber.interrupt(fiber);
    }),
  );

  it.effect("keeps 3s fallback polling when desktop bridge lacks topology change events", () =>
    Effect.gen(function* () {
      let currentPort = 3773;
      let loadCalls = 0;
      const emitted: Array<ReadonlyArray<PlatformConnectionRegistration>> = [];
      const stream = createPlatformRegistrationsStream({
        readPrimaryTarget: () => ({
          _tag: "Success",
          target: {
            source: "desktop-managed",
            target: {
              httpBaseUrl: `http://127.0.0.1:${currentPort}/`,
              wsBaseUrl: `ws://127.0.0.1:${currentPort}/`,
            },
          },
        }),
        loadPrimaryRegistration: (resolved) =>
          Effect.sync(() => {
            loadCalls += 1;
            return makePrimary(resolved.target.httpBaseUrl, resolved.target.wsBaseUrl);
          }),
        resolveBridge: () => ({}),
      });

      const fiber = yield* Stream.runForEach(stream, (regs) =>
        Effect.sync(() => {
          emitted.push(regs);
        }),
      ).pipe(Effect.forkScoped);

      yield* Effect.yieldNow;
      yield* TestClock.adjust("1 millis");
      expect(loadCalls).toBe(1);

      currentPort = 4999;
      yield* TestClock.adjust("3 seconds");
      expect(loadCalls).toBe(2);
      const latest = emitted.at(-1)?.[0];
      expect(latest?.target._tag).toBe("PrimaryConnectionTarget");
      if (latest?.target._tag === "PrimaryConnectionTarget") {
        expect(latest.target.httpBaseUrl).toBe("http://127.0.0.1:4999/");
      }

      yield* Fiber.interrupt(fiber);
    }),
  );

  it.effect("retains cached primary and retries after transient async bootstrap read failure", () =>
    Effect.gen(function* () {
      const listeners = new Set<() => void>();
      let asyncReadCalls = 0;
      let loadCalls = 0;
      const emitted: Array<ReadonlyArray<PlatformConnectionRegistration>> = [];
      const stream = createPlatformRegistrationsStream({
        readPrimaryTarget: () => ({
          _tag: "Success",
          target: {
            source: "desktop-managed",
            target: {
              httpBaseUrl: "http://127.0.0.1:3773/",
              wsBaseUrl: "ws://127.0.0.1:3773/",
            },
          },
        }),
        loadPrimaryRegistration: (resolved) =>
          Effect.sync(() => {
            loadCalls += 1;
            return makePrimary(resolved.target.httpBaseUrl, resolved.target.wsBaseUrl);
          }),
        resolveBridge: () => ({
          onLocalEnvironmentBootstrapsChanged: (listener) => {
            listeners.add(listener);
            return () => {
              listeners.delete(listener);
            };
          },
          readLocalEnvironmentBootstraps: async () => {
            asyncReadCalls += 1;
            if (asyncReadCalls === 1) {
              throw new Error("IPC busy");
            }
            return [
              {
                id: PRIMARY_LOCAL_ENVIRONMENT_ID,
                label: "Local",
                httpBaseUrl: "http://127.0.0.1:5111/",
                wsBaseUrl: "ws://127.0.0.1:5111/",
              },
            ];
          },
        }),
      });

      const fiber = yield* Stream.runForEach(stream, (regs) =>
        Effect.sync(() => {
          emitted.push(regs);
        }),
      ).pipe(Effect.forkScoped);

      yield* Effect.yieldNow;
      yield* TestClock.adjust("1 millis");
      expect(loadCalls).toBe(1);

      for (const listener of listeners) {
        listener();
      }
      yield* TestClock.adjust("1 millis");
      yield* Effect.promise(async () => {
        await Promise.resolve();
        await Promise.resolve();
      });
      yield* TestClock.adjust("1 millis");
      expect(asyncReadCalls).toBe(1);
      expect(loadCalls).toBe(1);
      expect(emitted.at(-1)).toHaveLength(1);

      yield* TestClock.adjust("3 seconds");
      yield* Effect.promise(async () => {
        await Promise.resolve();
        await Promise.resolve();
      });
      yield* TestClock.adjust("1 millis");
      expect(asyncReadCalls).toBe(2);
      expect(loadCalls).toBe(2);
      const recovered = emitted.at(-1)?.[0];
      expect(recovered?.target._tag).toBe("PrimaryConnectionTarget");
      if (recovered?.target._tag === "PrimaryConnectionTarget") {
        expect(recovered.target.httpBaseUrl).toBe("http://127.0.0.1:5111/");
      }

      yield* TestClock.adjust("10 minutes");
      expect(asyncReadCalls).toBe(2);
      expect(loadCalls).toBe(2);

      yield* Fiber.interrupt(fiber);
    }),
  );

  it.effect(
    "wakes an idle event-driven desktop stream on native resume, invalidates primary bearer cache, and unsubscribes",
    () =>
      Effect.gen(function* () {
        const resumeListeners = new Set<(reason: "suspend" | "power") => void>();
        let asyncPort = 3773;
        let asyncReads = 0;
        let loadCalls = 0;
        const emitted: Array<ReadonlyArray<PlatformConnectionRegistration>> = [];
        const mockBridge = {
          getLocalEnvironmentEnabled: () => true,
          getLocalEnvironmentBearerToken: async () => "cached-before-suspend",
          onLocalEnvironmentBootstrapsChanged: () => () => {},
          onNativeResume: (listener: (reason: "suspend" | "power") => void) => {
            resumeListeners.add(listener);
            return () => {
              resumeListeners.delete(listener);
            };
          },
          readLocalEnvironmentBootstraps: async (): Promise<
            readonly DesktopEnvironmentBootstrap[]
          > => {
            asyncReads += 1;
            return [
              {
                id: PRIMARY_LOCAL_ENVIRONMENT_ID,
                label: "Local",
                httpBaseUrl: `http://127.0.0.1:${asyncPort}/`,
                wsBaseUrl: `ws://127.0.0.1:${asyncPort}/`,
              },
            ];
          },
        };
        vi.stubGlobal("window", { desktopBridge: mockBridge });
        yield* Effect.addFinalizer(() =>
          Effect.sync(() => {
            __resetDesktopPrimaryAuthForTests();
            vi.unstubAllGlobals();
          }),
        );
        yield* Effect.promise(readDesktopPrimaryBearerToken);
        expect(peekCachedDesktopPrimaryBearerToken()).toBe("cached-before-suspend");

        const stream = createPlatformRegistrationsStream({
          readPrimaryTarget: () => ({
            _tag: "Success",
            target: {
              source: "desktop-managed",
              target: { httpBaseUrl: "http://127.0.0.1:3773/", wsBaseUrl: "ws://127.0.0.1:3773/" },
            },
          }),
          loadPrimaryRegistration: (resolved) =>
            Effect.sync(() => {
              loadCalls += 1;
              return makePrimary(resolved.target.httpBaseUrl, resolved.target.wsBaseUrl);
            }),
          resolveBridge: () => mockBridge,
        });

        const fiber = yield* Stream.runForEach(stream, (regs) =>
          Effect.sync(() => {
            emitted.push(regs);
          }),
        ).pipe(Effect.forkScoped);

        yield* Effect.yieldNow;
        yield* TestClock.adjust("1 millis");
        expect(loadCalls).toBe(1);

        // Same-port resume refreshes topology and invalidates bearer cache without redundant descriptor load.
        for (const listener of resumeListeners) listener("suspend");
        yield* TestClock.adjust("1 millis");
        yield* Effect.promise(async () => {
          await Promise.resolve();
          await Promise.resolve();
        });
        yield* TestClock.adjust("1 millis");
        expect(asyncReads).toBe(1);
        expect(loadCalls).toBe(1);
        expect(peekCachedDesktopPrimaryBearerToken()).toBeNull();

        // Port rotation across power wake reloads the primary registration immediately.
        asyncPort = 5222;
        for (const listener of resumeListeners) listener("power");
        yield* TestClock.adjust("1 millis");
        yield* Effect.promise(async () => {
          await Promise.resolve();
          await Promise.resolve();
        });
        yield* TestClock.adjust("1 millis");
        expect(asyncReads).toBe(2);
        expect(loadCalls).toBe(2);
        const latest = emitted.at(-1)?.[0];
        expect(latest?.target._tag).toBe("PrimaryConnectionTarget");
        if (latest?.target._tag === "PrimaryConnectionTarget") {
          expect(latest.target.httpBaseUrl).toBe("http://127.0.0.1:5222/");
        }

        yield* Fiber.interrupt(fiber);
        expect(resumeListeners.size).toBe(0);
      }),
  );
});
