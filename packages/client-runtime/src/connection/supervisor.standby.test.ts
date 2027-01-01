import { describe, expect, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Ref from "effect/Ref";
import * as Option from "effect/Option";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as TestClock from "effect/testing/TestClock";

import * as EnvironmentSupervisor from "./supervisor.ts";
import { PrimaryConnectionTarget } from "./model.ts";
import {
  awaitState,
  blocked,
  LAN_ENTRY,
  makeHarness,
  preparedFor,
  PROBE_CAPABLE_CONFIG,
  SSH_ENTRY,
  RELAY_ENTRY,
  TARGET_ENTRY,
  transient,
} from "./supervisor.harness.ts";

describe("EnvironmentSupervisor 150ms parallel standby", () => {
  it.effect("does not start a standby if the live probe answers within 150ms", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        supportsConcurrentLeases: true,
        probe: (attempt) => (attempt === 1 ? Effect.sleep("149 millis") : Effect.void),
      });
      const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.wake("application-active-long");
      yield* TestClock.adjust("149 millis");
      yield* TestClock.adjust("2 seconds");

      expect(yield* Ref.get(harness.prepareCount)).toBe(1);
      expect(yield* Ref.get(harness.sessionCount)).toBe(1);
      expect(yield* Ref.get(harness.releaseCount)).toBe(0);
      expect((yield* SubscriptionRef.get(supervisor.state)).generation).toBe(1);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect(
    "starts standby at exact 150ms and promotes seamlessly while releasing the stale session",
    () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness({
          supportsConcurrentLeases: true,
          prepare: (_attempt, target) => Effect.succeed(preparedFor(target)),
          probe: (attempt) => (attempt === 1 ? Effect.never : Effect.void),
        });
        const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
          initiallyDesired: true,
        }).pipe(Effect.provide(harness.dependencies));

        yield* awaitState(supervisor.state, (state) => state.phase === "connected");
        yield* harness.wake("application-active-long");
        yield* TestClock.adjust("149 millis");
        expect(yield* Ref.get(harness.prepareCount)).toBe(1);
        expect(yield* Ref.get(harness.sessionCount)).toBe(1);

        yield* TestClock.adjust("1 millis");
        const promoted = yield* awaitState(
          supervisor.state,
          (state) => state.phase === "connected" && state.generation === 2,
        );
        expect(promoted.attempt).toBe(1);
        expect(promoted.lastFailure).toBeNull();
        expect(yield* Ref.get(harness.sessionCount)).toBe(2);
        expect(yield* Ref.get(harness.releaseCount)).toBe(1);
      }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("cancels and releases an in-flight standby when the live probe succeeds first", () =>
    Effect.gen(function* () {
      const standbyCreated = yield* Deferred.make<void>();
      const harness = yield* makeHarness({
        supportsConcurrentLeases: true,
        probe: (attempt) => (attempt === 1 ? Effect.sleep("300 millis") : Effect.void),
        ready: (attempt) =>
          attempt === 2
            ? Deferred.succeed(standbyCreated, undefined).pipe(
                Effect.andThen(Effect.sleep("600 millis")),
              )
            : Effect.void,
      });
      const supervisor = yield* EnvironmentSupervisor.make(LAN_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.wake("application-active-long");
      yield* TestClock.adjust("150 millis");
      yield* Deferred.await(standbyCreated);
      expect(yield* Ref.get(harness.sessionCount)).toBe(2);

      yield* TestClock.adjust("150 millis");
      expect((yield* SubscriptionRef.get(supervisor.state)).generation).toBe(1);
      expect(yield* Ref.get(harness.releaseCount)).toBe(1);
      yield* TestClock.adjust("2 seconds");
      expect((yield* SubscriptionRef.get(supervisor.state)).generation).toBe(1);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("keeps the live session when the 150ms standby fails and the live probe succeeds", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        supportsConcurrentLeases: true,
        prepare: (attempt, target) =>
          attempt === 2
            ? Effect.sleep("50 millis").pipe(
                Effect.andThen(Effect.fail(transient("Standby failed."))),
              )
            : Effect.succeed(preparedFor(target)),
        probe: (attempt) => (attempt === 1 ? Effect.sleep("400 millis") : Effect.void),
      });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.wake("application-active-long");
      yield* TestClock.adjust("500 millis");

      expect(yield* Ref.get(harness.prepareCount)).toBe(2);
      expect(yield* Ref.get(harness.sessionCount)).toBe(1);
      expect((yield* SubscriptionRef.get(supervisor.state)).generation).toBe(1);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect(
    "adopts an in-flight standby when the live session closes instead of starting a third",
    () =>
      Effect.gen(function* () {
        const standbyStarted = yield* Deferred.make<void>();
        const harness = yield* makeHarness({
          supportsConcurrentLeases: true,
          probe: (attempt) => (attempt === 1 ? Effect.never : Effect.void),
          ready: (attempt) =>
            attempt === 2
              ? Deferred.succeed(standbyStarted, undefined).pipe(
                  Effect.andThen(Effect.sleep("250 millis")),
                )
              : Effect.void,
        });
        const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
          initiallyDesired: true,
        }).pipe(Effect.provide(harness.dependencies));

        yield* awaitState(supervisor.state, (state) => state.phase === "connected");
        yield* harness.wake("application-active-long");
        yield* TestClock.adjust("150 millis");
        yield* Deferred.await(standbyStarted);
        expect(yield* Ref.get(harness.sessionCount)).toBe(2);

        yield* TestClock.adjust("50 millis");
        yield* harness.closeSession(0);
        yield* TestClock.adjust("200 millis");
        const promoted = yield* awaitState(
          supervisor.state,
          (state) => state.phase === "connected" && state.generation === 2,
        );
        expect(promoted.attempt).toBe(1);
        expect(yield* Ref.get(harness.sessionCount)).toBe(2);
        expect(yield* Ref.get(harness.prepareCount)).toBe(2);
        expect(yield* Ref.get(harness.releaseCount)).toBe(1);
      }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("releases both live and standby sessions cleanly on disconnect", () =>
    Effect.gen(function* () {
      const standbyStarted = yield* Deferred.make<void>();
      const harness = yield* makeHarness({
        supportsConcurrentLeases: true,
        probe: () => Effect.never,
        ready: (attempt) =>
          attempt === 2
            ? Deferred.succeed(standbyStarted, undefined).pipe(Effect.andThen(Effect.never))
            : Effect.void,
      });
      const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.wake("application-active-long");
      yield* TestClock.adjust("150 millis");
      yield* Deferred.await(standbyStarted);

      yield* supervisor.disconnect;
      yield* awaitState(supervisor.state, (state) => state.phase === "available");
      expect(yield* Ref.get(harness.releaseCount)).toBe(2);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("upgrades an active foreground probe when application-active-long arrives", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        supportsConcurrentLeases: true,
        probe: (attempt) => (attempt === 1 ? Effect.never : Effect.void),
      });
      const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.wake("application-active");
      yield* TestClock.adjust("1 second");
      expect(yield* Ref.get(harness.sessionCount)).toBe(1);

      yield* harness.wake("application-active-long");
      yield* TestClock.adjust("149 millis");
      expect(yield* Ref.get(harness.sessionCount)).toBe(1);

      yield* TestClock.adjust("1 millis");
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" && state.generation === 2,
      );
      expect(yield* Ref.get(harness.sessionCount)).toBe(2);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("wakes an offline-parked environment on application-active-long", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        supportsConcurrentLeases: true,
        networkStatus: "offline",
      });
      const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "offline" && state.attempt === 1,
      );
      yield* Effect.yieldNow;
      yield* harness.wake("application-active-long");
      const connected = yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      expect(connected.generation).toBe(1);
      expect(connected.attempt).toBe(1);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect.each(["application-active", "application-active-probe"] as const)(
    "never starts a 150ms standby for %s",
    (wakeup) =>
      Effect.gen(function* () {
        const harness = yield* makeHarness({
          supportsConcurrentLeases: true,
          probe: (attempt) => (attempt === 1 ? Effect.sleep("400 millis") : Effect.void),
        });
        const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
          initiallyDesired: true,
        }).pipe(Effect.provide(harness.dependencies));

        yield* awaitState(supervisor.state, (state) => state.phase === "connected");
        yield* harness.wake(wakeup);
        yield* TestClock.adjust("400 millis");

        expect(yield* Ref.get(harness.prepareCount)).toBe(1);
        expect(yield* Ref.get(harness.sessionCount)).toBe(1);
        expect((yield* SubscriptionRef.get(supervisor.state)).generation).toBe(1);
      }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect(
    "falls back to the 500ms silent-socket check on LAN long resume when the 150ms standby fails",
    () =>
      Effect.gen(function* () {
        const hostChecks = yield* Ref.make<ReadonlyArray<string>>([]);
        const harness = yield* makeHarness({
          supportsConcurrentLeases: true,
          prepare: (attempt, target) =>
            attempt === 2
              ? Effect.fail(transient("Standby failed while radio wakes."))
              : Effect.succeed(preparedFor(target)),
          initialConfig: () => Effect.succeed(PROBE_CAPABLE_CONFIG),
          probe: (attempt) => (attempt === 1 ? Effect.never : Effect.void),
          checkHost: (prepared) =>
            Ref.updateAndGet(hostChecks, (checks) => [...checks, prepared.target._tag]).pipe(
              Effect.as("answered" as const),
            ),
        });
        const supervisor = yield* EnvironmentSupervisor.make(LAN_ENTRY, {
          initiallyDesired: true,
        }).pipe(Effect.provide(harness.dependencies));

        yield* awaitState(supervisor.state, (state) => state.phase === "connected");
        yield* harness.wake("application-active-long");
        yield* TestClock.adjust("499 millis");
        expect((yield* SubscriptionRef.get(supervisor.state)).generation).toBe(1);

        yield* TestClock.adjust("1 millis");
        yield* awaitState(
          supervisor.state,
          (state) => state.phase === "connected" && state.generation === 2,
        );
        expect(yield* Ref.get(hostChecks)).toEqual(["BearerConnectionTarget"]);
        expect(yield* Ref.get(harness.releaseCount)).toBe(1);
      }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect(
    "replaces a silent remote socket without the wait after a long resume when standby fails",
    () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness({
          supportsConcurrentLeases: true,
          prepare: (attempt, target) =>
            attempt === 2
              ? Effect.fail(transient("Standby failed early."))
              : Effect.succeed(preparedFor(target)),
          initialConfig: () => Effect.succeed(PROBE_CAPABLE_CONFIG),
          probe: (attempt) => (attempt === 1 ? Effect.never : Effect.void),
          checkHost: () => Effect.succeed("answered"),
        });
        const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
          initiallyDesired: true,
        }).pipe(Effect.provide(harness.dependencies));

        yield* awaitState(supervisor.state, (state) => state.phase === "connected");
        yield* harness.wake("application-active-long");
        yield* TestClock.adjust("499 millis");
        expect((yield* SubscriptionRef.get(supervisor.state)).generation).toBe(1);

        yield* TestClock.adjust("1 millis");
        yield* awaitState(
          supervisor.state,
          (state) => state.phase === "connected" && state.generation === 2,
        );
      }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("replaces an unanswered long resume probe even while the network reports offline", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        supportsConcurrentLeases: true,
        prepare: (attempt, target) =>
          attempt === 2
            ? Effect.fail(transient("Standby failed while network wakes."))
            : Effect.succeed(preparedFor(target)),
        probe: (attempt) => (attempt === 1 ? Effect.never : Effect.void),
      });
      const supervisor = yield* EnvironmentSupervisor.make(LAN_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.wake("application-active-long");
      yield* harness.setNetworkStatus("offline");
      yield* TestClock.adjust("1499 millis");
      expect((yield* SubscriptionRef.get(supervisor.state)).generation).toBe(1);

      yield* TestClock.adjust("1 millis");
      const reconnected = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" && state.generation === 2,
      );
      expect(reconnected.lastFailure).toBeNull();
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("resumes the setup deadline when an adopted SSH attempt starts synchronizing", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        supportsConcurrentLeases: true,
        prepare: (attempt, target) =>
          attempt === 2
            ? Effect.sleep("500 millis").pipe(Effect.as(preparedFor(target)))
            : Effect.succeed(preparedFor(target)),
        probe: () => Effect.never,
        ready: (attempt) => (attempt === 2 ? Effect.never : Effect.void),
      });
      const supervisor = yield* EnvironmentSupervisor.make(SSH_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));
      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.wake("application-active-long");
      yield* TestClock.adjust("200 millis");
      yield* harness.closeSession(0);
      yield* TestClock.adjust("500 millis");
      expect((yield* SubscriptionRef.get(supervisor.state)).stage).toBe("synchronizing");
      yield* TestClock.adjust("90 seconds");
      expect((yield* SubscriptionRef.get(supervisor.state)).lastFailure?.reason).toBe("timeout");
      expect(yield* Ref.get(harness.releaseCount)).toBe(2);
      expect(yield* Ref.get(harness.sessionCount)).toBe(2);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("renews the local desktop bearer on a bootstrap change even at the same origin", () =>
    Effect.gen(function* () {
      const target = new PrimaryConnectionTarget({
        environmentId: TARGET_ENTRY.target.environmentId,
        label: TARGET_ENTRY.target.label,
        httpBaseUrl: "http://127.0.0.1:3773",
        wsBaseUrl: "ws://127.0.0.1:3773",
      });
      const harness = yield* makeHarness({
        supportsConcurrentLeases: true,
        prepare: (attempt) =>
          Effect.succeed({
            ...preparedFor(target),
            httpBaseUrl: target.httpBaseUrl,
            socketUrl: target.wsBaseUrl + "/ws",
            httpAuthorization: { _tag: "Bearer", token: String(attempt) },
          }),
      });
      const supervisor = yield* EnvironmentSupervisor.make(
        { ...TARGET_ENTRY, target },
        { initiallyDesired: true },
      ).pipe(Effect.provide(harness.dependencies));
      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      yield* harness.wake("credentials-changed");
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" && state.generation === 2,
      );
      const prepared = Option.getOrThrow(yield* SubscriptionRef.get(supervisor.prepared));
      expect(prepared.httpAuthorization).toEqual({ _tag: "Bearer", token: "2" });
      expect(yield* Ref.get(harness.releaseCount)).toBe(1);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect(
    "releases an in-flight 150ms standby when the live session closes with a blocked error and starts fresh on retry",
    () =>
      Effect.gen(function* () {
        const standbyStarted = yield* Deferred.make<void>();
        const harness = yield* makeHarness({
          supportsConcurrentLeases: true,
          probe: () => Effect.never,
          ready: (attempt) =>
            attempt === 2
              ? Deferred.succeed(standbyStarted, undefined).pipe(Effect.andThen(Effect.never))
              : Effect.void,
        });
        const supervisor = yield* EnvironmentSupervisor.make(LAN_ENTRY, {
          initiallyDesired: true,
        }).pipe(Effect.provide(harness.dependencies));

        yield* awaitState(supervisor.state, (state) => state.phase === "connected");
        yield* harness.wake("application-active-long");
        yield* TestClock.adjust("150 millis");
        yield* Deferred.await(standbyStarted);
        expect(yield* Ref.get(harness.sessionCount)).toBe(2);

        yield* harness.closeSession(0, Exit.fail(blocked("Session revoked.")));
        const blockedState = yield* awaitState(
          supervisor.state,
          (state) => state.phase === "blocked",
        );
        expect(blockedState.lastFailure?.reason).toBe("authentication");
        expect(yield* Ref.get(harness.releaseCount)).toBe(2);

        yield* supervisor.retryNow;
        const reconnected = yield* awaitState(
          supervisor.state,
          (state) => state.phase === "connected" && state.generation === 2,
        );
        expect(reconnected.attempt).toBe(1);
        expect(yield* Ref.get(harness.sessionCount)).toBe(3);
        expect(yield* Ref.get(harness.releaseCount)).toBe(2);
      }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect(
    "releases an in-flight 150ms standby when the live probe fails with a blocked error",
    () =>
      Effect.gen(function* () {
        const standbyStarted = yield* Deferred.make<void>();
        const failProbe = yield* Deferred.make<void, ReturnType<typeof blocked>>();
        const harness = yield* makeHarness({
          supportsConcurrentLeases: true,
          probe: (attempt) => (attempt === 1 ? Deferred.await(failProbe) : Effect.void),
          ready: (attempt) =>
            attempt === 2
              ? Deferred.succeed(standbyStarted, undefined).pipe(Effect.andThen(Effect.never))
              : Effect.void,
        });
        const supervisor = yield* EnvironmentSupervisor.make(LAN_ENTRY, {
          initiallyDesired: true,
        }).pipe(Effect.provide(harness.dependencies));

        yield* awaitState(supervisor.state, (state) => state.phase === "connected");
        yield* harness.wake("application-active-long");
        yield* TestClock.adjust("150 millis");
        yield* Deferred.await(standbyStarted);
        expect(yield* Ref.get(harness.sessionCount)).toBe(2);

        yield* Deferred.fail(failProbe, blocked("Credential revoked."));
        yield* awaitState(supervisor.state, (state) => state.phase === "blocked");
        expect(yield* Ref.get(harness.releaseCount)).toBe(2);
      }).pipe(Effect.provide(TestClock.layer())),
  );
});
