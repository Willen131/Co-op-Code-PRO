import { describe, expect, it } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Random from "effect/Random";
import * as Ref from "effect/Ref";
import * as References from "effect/References";
import * as Scope from "effect/Scope";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as Clock from "effect/Clock";
import * as TestClock from "effect/testing/TestClock";

import * as ConnectionDriver from "./driver.ts";
import { ConnectionTransientError, SshConnectionTarget } from "./model.ts";
import { presentConnectionState } from "./presentation.ts";
import * as EnvironmentSupervisor from "./supervisor.ts";

import {
  TARGET,
  TARGET_ENTRY,
  RELAY_ENTRY,
  PREPARED_CONNECTION,
  SSH_ENTRY,
  LAN_ENTRY,
  PROBE_CAPABLE_CONFIG,
  preparedFor,
  transient,
  blocked,
  awaitState,
  recordLogs,
  makeHarness,
} from "./supervisor.harness.ts";

describe("EnvironmentSupervisor", () => {
  it.effect("restarts the loop after a defect outside an attempt", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const logs: unknown[] = [];
      let randomReads = 0;
      const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
        initiallyDesired: true,
      }).pipe(
        Effect.provideService(Random.Random, {
          // Both session losses below die here, so the second reaches the restart handler again.
          nextDoubleUnsafe: () => {
            randomReads += 1;
            if (randomReads <= 2) throw new Error("Random defect.");
            return 1 - Number.EPSILON;
          },
          nextIntUnsafe: () => 0,
        }),
        Effect.provide(Layer.merge(harness.dependencies, recordLogs(logs))),
      );

      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" && state.generation === 1,
      );
      yield* harness.closeLatestSession();
      const restarted = yield* awaitState(supervisor.state, (state) => state.phase === "backoff");
      expect(logs).toEqual([["Connection loop failed with an unexpected defect."]]);
      expect(restarted).toMatchObject({
        attempt: 1,
        generation: 1,
        lastFailure: { _tag: "ConnectionTransientError", reason: "transport" },
        retryAt: (yield* Clock.currentTimeMillis) + 300_000,
      });

      yield* TestClock.adjust("299999 millis");
      expect(yield* Ref.get(harness.sessionCount)).toBe(1);
      yield* TestClock.adjust("1 millis");
      const reconnected = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected",
      );
      expect(reconnected.generation).toBe(2);

      yield* harness.setNetworkStatus("offline");
      yield* harness.closeLatestSession();
      const offline = yield* awaitState(supervisor.state, (state) => state.phase !== "connected");
      expect(offline).toMatchObject({
        phase: "offline",
        attempt: 1,
        lastFailure: { _tag: "ConnectionTransientError", reason: "transport" },
      });

      yield* supervisor.retryNow;
      const retried = yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      expect(retried.generation).toBe(3);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect.each(["connecting", "connected"] as const)(
    "stops attempting when its scope closes while %s",
    (phase) =>
      Effect.gen(function* () {
        const preparing = yield* Deferred.make<void>();
        const harness = yield* makeHarness({
          prepare: () =>
            Deferred.succeed(preparing, undefined).pipe(
              Effect.andThen(
                phase === "connected" ? Effect.succeed(PREPARED_CONNECTION) : Effect.never,
              ),
            ),
        });
        const logs: unknown[] = [];
        const scope = yield* Scope.make();
        const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
          initiallyDesired: true,
        }).pipe(
          Effect.provide(Layer.merge(harness.dependencies, recordLogs(logs))),
          Scope.provide(scope),
        );

        yield* Deferred.await(preparing);
        yield* awaitState(supervisor.state, (state) => state.phase === phase);
        // Yielding between finalizers lets the loop run if the queue shuts down before its interrupt.
        yield* Scope.close(scope, Exit.void).pipe(
          Effect.provideService(References.MaxOpsBeforeYield, 1),
        );
        yield* TestClock.adjust("10 minutes");
        expect(logs).toEqual([]);
        expect(yield* Ref.get(harness.prepareCount)).toBe(1);
      }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("explicit retry interrupts the current backoff", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        prepare: (attempt) =>
          attempt === 1 ? Effect.fail(transient()) : Effect.succeed(PREPARED_CONNECTION),
      });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "backoff");
      yield* supervisor.retryNow;
      yield* awaitState(supervisor.state, (state) => state.phase === "connected");

      expect(yield* Ref.get(harness.prepareCount)).toBe(2);
    }),
  );

  it.effect.each([
    { label: "fails", cause: Cause.fail(blocked()) },
    {
      label: "fails while interrupted",
      cause: Cause.combine(Cause.fail(blocked()), Cause.interrupt()),
    },
  ])(
    "keeps a blocked host that $label idle until an external signal requests another attempt",
    ({ cause }) =>
      Effect.gen(function* () {
        const harness = yield* makeHarness();
        const driver = yield* ConnectionDriver.ConnectionDriver.pipe(
          Effect.provide(harness.dependencies),
        );
        const connects = yield* Ref.make(0);
        const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
          initiallyDesired: true,
        }).pipe(
          // The driver keeps only the typed error of a failed route, so the cause is mixed here.
          Effect.provideService(ConnectionDriver.ConnectionDriver, {
            ...driver,
            connect: (entry, reportProgress) =>
              Ref.updateAndGet(connects, (count) => count + 1).pipe(
                Effect.flatMap((count) =>
                  count === 1 ? Effect.failCause(cause) : driver.connect(entry, reportProgress),
                ),
              ),
          }),
          Effect.provide(harness.dependencies),
        );

        const failed = yield* awaitState(supervisor.state, (state) => state.lastFailure !== null);
        expect(failed).toMatchObject({
          phase: "blocked",
          lastFailure: { _tag: "ConnectionBlockedError", detail: "Authentication required." },
        });
        yield* TestClock.adjust("1 hour");
        expect(yield* Ref.get(connects)).toBe(1);

        yield* supervisor.retryNow;
        yield* awaitState(supervisor.state, (state) => state.phase === "connected");
        expect(yield* Ref.get(connects)).toBe(2);
      }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("retries a blocked connection when platform credentials change", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        prepare: (attempt) =>
          attempt === 1 ? Effect.fail(blocked()) : Effect.succeed(PREPARED_CONNECTION),
      });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "blocked");
      yield* harness.wake("credentials-changed");
      yield* awaitState(supervisor.state, (state) => state.phase === "connected");

      expect(yield* Ref.get(harness.prepareCount)).toBe(2);
    }),
  );

  it.effect("does not let platform wakeups reset an in-flight attempt", () =>
    Effect.gen(function* () {
      const firstAttemptStarted = yield* Deferred.make<void>();
      const harness = yield* makeHarness({
        prepare: () =>
          Deferred.succeed(firstAttemptStarted, undefined).pipe(Effect.andThen(Effect.never)),
      });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* Deferred.await(firstAttemptStarted);
      yield* Effect.all(
        [
          harness.wake("credentials-changed"),
          harness.wake("application-active"),
          harness.wake("credentials-changed"),
        ],
        { concurrency: "unbounded" },
      );
      yield* Effect.yieldNow;

      expect(yield* Ref.get(harness.prepareCount)).toBe(1);

      yield* TestClock.adjust("15 seconds");
      const retrying = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff" && state.attempt === 1,
      );

      expect(retrying).toMatchObject({
        lastFailure: {
          _tag: "ConnectionTransientError",
          reason: "timeout",
          message: "Test environment did not respond during connection setup.",
        },
      });
      expect(yield* Ref.get(harness.prepareCount)).toBe(1);
      expect(yield* Ref.get(harness.sessionCount)).toBe(0);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("reports a slow SSH preparation failure instead of the setup timeout", () =>
    Effect.gen(function* () {
      const preparationFailure = new ConnectionTransientError({
        reason: "remote-unavailable",
        detail:
          "Could not prepare the SSH environment: curl: (28) Operation timed out after 240003 milliseconds",
      });
      const harness = yield* makeHarness({
        prepare: () =>
          Effect.sleep("4 minutes").pipe(Effect.andThen(Effect.fail(preparationFailure))),
      });
      const supervisor = yield* EnvironmentSupervisor.make(SSH_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connecting" && state.stage === "preparing",
      );
      const firstFailure = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff",
      ).pipe(Effect.forkChild({ startImmediately: true }));
      yield* TestClock.adjust("4 minutes");

      expect(yield* Fiber.join(firstFailure)).toMatchObject({
        attempt: 1,
        lastFailure: {
          _tag: "ConnectionTransientError",
          reason: "remote-unavailable",
          message: preparationFailure.message,
        },
      });
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("times out an SSH route that stops answering after a slow preparation", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        prepare: () => Effect.sleep("4 minutes").pipe(Effect.as(PREPARED_CONNECTION)),
        ready: () => Effect.never,
      });
      const supervisor = yield* EnvironmentSupervisor.make(SSH_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connecting" && state.stage === "preparing",
      );
      yield* TestClock.adjust("4 minutes");
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connecting" && state.stage === "synchronizing",
      );
      const firstFailure = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff",
      ).pipe(Effect.forkChild({ startImmediately: true }));
      yield* TestClock.adjust("90 seconds");

      expect(yield* Fiber.join(firstFailure)).toMatchObject({
        attempt: 1,
        lastFailure: {
          _tag: "ConnectionTransientError",
          reason: "timeout",
          message: "Test environment did not respond during connection setup.",
        },
      });
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("does not time a second SSH route's slow preparation", () =>
    Effect.gen(function* () {
      const secondSshTarget = new SshConnectionTarget({
        environmentId: TARGET.environmentId,
        label: TARGET.label,
        connectionId: "ssh-connection-2",
      });
      const firstRouteFailure = transient("The first SSH route dropped while synchronizing.");
      const harness = yield* makeHarness({
        prepare: (attempt, target) =>
          attempt === 1
            ? Effect.succeed(preparedFor(target))
            : Effect.sleep("4 minutes").pipe(
                Effect.andThen(
                  Effect.fail(
                    new ConnectionTransientError({
                      reason: "remote-unavailable",
                      detail: "Could not prepare the SSH environment.",
                    }),
                  ),
                ),
              ),
        ready: () => Effect.fail(firstRouteFailure),
      });
      const supervisor = yield* EnvironmentSupervisor.make(
        { ...SSH_ENTRY, alternateRoutes: [{ target: secondSshTarget, profile: Option.none() }] },
        { initiallyDesired: true },
      ).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connecting" && state.stage === "preparing",
      );
      const firstFailure = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff",
      ).pipe(Effect.forkChild({ startImmediately: true }));
      yield* TestClock.adjust("4 minutes");

      // The driver reports the first transient failure across its routes.
      expect(yield* Fiber.join(firstFailure)).toMatchObject({
        attempt: 1,
        lastFailure: { reason: "transport", message: firstRouteFailure.message },
      });
      expect(yield* Ref.get(harness.prepareCount)).toBe(2);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("treats an involuntary session close as transient and reconnects", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.closeLatestSession();
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff" && state.attempt === 1,
      );
      expect(Option.isNone(yield* SubscriptionRef.get(supervisor.prepared))).toBe(true);

      yield* TestClock.adjust("250 millis");
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" && state.generation === 2,
      );

      expect(yield* Ref.get(harness.sessionCount)).toBe(2);
      expect(Option.isSome(yield* SubscriptionRef.get(supervisor.prepared))).toBe(true);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("does not report a session lost while suspended as a failed connection", () =>
    Effect.gen(function* () {
      const allowReconnect = yield* Deferred.make<void>();
      const harness = yield* makeHarness({
        prepare: (attempt) =>
          attempt === 2
            ? Deferred.await(allowReconnect).pipe(Effect.as(PREPARED_CONNECTION))
            : Effect.succeed(PREPARED_CONNECTION),
      });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      // The OS killed the socket while the app was suspended; its close arrives
      // before the app reports it is active again.
      yield* harness.closeLatestSession();
      const waiting = yield* awaitState(supervisor.state, (state) => state.phase === "backoff");
      expect(presentConnectionState(waiting)).toEqual({
        phase: "reconnecting",
        error: null,
        traceId: null,
      });

      yield* harness.wake("application-active");
      const replacing = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connecting" && state.stage === "preparing",
      );
      expect(presentConnectionState(replacing).error).toBeNull();

      yield* Deferred.succeed(allowReconnect, undefined);
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" && state.generation === 2,
      );
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("restarts the retry ladder when a resume replaces a silent socket", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        prepare: (_attempt, target) => Effect.succeed(preparedFor(target)),
        initialConfig: () => Effect.succeed(PROBE_CAPABLE_CONFIG),
        probe: (attempt) => (attempt === 2 ? Effect.never : Effect.void),
        checkHost: () => Effect.succeed("answered"),
      });
      const supervisor = yield* EnvironmentSupervisor.make(LAN_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.closeLatestSession();
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff" && state.attempt === 1,
      );
      yield* TestClock.adjust("2 seconds");
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" && state.generation === 2 && state.attempt === 2,
      );

      yield* harness.wake("application-active-long");
      yield* TestClock.adjust("500 millis");
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" && state.generation === 3 && state.attempt === 1,
      );
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("restarts the retry ladder when a long resume interrupts connection setup", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        prepare: (attempt) => (attempt === 2 ? Effect.never : Effect.succeed(PREPARED_CONNECTION)),
      });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.closeLatestSession();
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff" && state.attempt === 1,
      );
      yield* TestClock.adjust("3 seconds");
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connecting" && state.attempt === 2,
      );

      yield* harness.wake("application-active-long");
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" && state.generation === 2 && state.attempt === 1,
      );
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("probes the active session without reconnecting on application activation", () =>
    Effect.gen(function* () {
      const probeCount = yield* Ref.make(0);
      const probeCalled = yield* Deferred.make<void>();
      const harness = yield* makeHarness({
        probe: () =>
          Ref.update(probeCount, (count) => count + 1).pipe(
            Effect.andThen(Deferred.succeed(probeCalled, undefined)),
          ),
      });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.wake("application-active");
      yield* Deferred.await(probeCalled);

      expect(yield* Ref.get(probeCount)).toBe(1);
      expect(yield* Ref.get(harness.sessionCount)).toBe(1);
      expect(yield* Ref.get(harness.releaseCount)).toBe(0);
      expect((yield* SubscriptionRef.get(supervisor.state)).phase).toBe("connected");
    }),
  );

  it.effect("keeps a live mobile session after a long background resume", () =>
    Effect.gen(function* () {
      const probeCount = yield* Ref.make(0);
      const harness = yield* makeHarness({
        probe: () => Ref.update(probeCount, (count) => count + 1),
      });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.wake("application-active-long");
      yield* TestClock.adjust("5 seconds");

      expect(yield* Ref.get(probeCount)).toBe(1);
      expect(yield* Ref.get(harness.sessionCount)).toBe(1);
      expect(yield* SubscriptionRef.get(supervisor.state)).toMatchObject({
        phase: "connected",
        generation: 1,
      });
    }).pipe(Effect.provide(TestClock.layer())),
  );
});
