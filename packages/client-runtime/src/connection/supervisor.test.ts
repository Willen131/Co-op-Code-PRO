import { describe, expect, it } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as Clock from "effect/Clock";
import * as TestClock from "effect/testing/TestClock";

import * as Connectivity from "./connectivity.ts";
import { ConnectionTransientError } from "./model.ts";
import * as EnvironmentSupervisor from "./supervisor.ts";

import {
  RELAY_TARGET,
  TARGET_ENTRY,
  RELAY_ENTRY,
  PREPARED_CONNECTION,
  transient,
  awaitState,
  recordLogs,
  makeHarness,
} from "./supervisor.harness.ts";

describe("EnvironmentSupervisor", () => {
  it.effect("does not attempt a connection until it is desired", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY).pipe(
        Effect.provide(harness.dependencies),
      );

      expect((yield* SubscriptionRef.get(supervisor.state)).phase).toBe("available");
      expect(yield* Ref.get(harness.prepareCount)).toBe(0);
    }),
  );

  it.effect("does not let the initial connect signal cancel the first attempt", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness();
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY).pipe(
        Effect.provide(harness.dependencies),
      );

      yield* supervisor.connect;
      yield* awaitState(supervisor.state, (state) => state.phase === "connected");

      expect(yield* Ref.get(harness.sessionCount)).toBe(1);
      expect(yield* Ref.get(harness.releaseCount)).toBe(0);
    }),
  );

  it.effect("waits while offline and connects immediately when the network returns", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({ networkStatus: "offline" });
      const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "offline");
      expect(yield* Ref.get(harness.prepareCount)).toBe(0);

      yield* harness.setNetworkStatus("online");
      const ready = yield* awaitState(supervisor.state, (state) => state.phase === "connected");

      expect(ready).toMatchObject({
        desired: true,
        network: "online",
        phase: "connected",
        attempt: 1,
        generation: 1,
        lastFailure: null,
      });
      expect(yield* Ref.get(harness.prepareCount)).toBe(1);
    }),
  );

  it.effect("explicit retry connects while the network still reports offline", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        networkStatus: "offline",
        prepare: () => Effect.sleep("1 second").pipe(Effect.as(PREPARED_CONNECTION)),
      });
      const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(supervisor.state, (state) => state.phase === "offline");
      // The loop wakes on the earlier signal and takes the retry's flag while
      // RetryRequested is still queued, so that signal must not cancel the attempt.
      yield* supervisor.connect;
      yield* supervisor.retryNow;
      yield* TestClock.adjust("1 second");
      const settled = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" || state.phase === "offline",
      );

      expect(settled.phase).toBe("connected");
      expect(yield* Ref.get(harness.prepareCount)).toBe(1);
      expect(yield* Ref.get(harness.releaseCount)).toBe(0);
    }),
  );

  it.effect.each([
    { label: "cancels connection setup", retry: false, phase: "offline", sessions: 0 },
    { label: "does not cancel an explicit retry", retry: true, phase: "connected", sessions: 1 },
  ])("an offline report during setup $label", ({ retry, phase, sessions }) =>
    Effect.gen(function* () {
      const firstAttemptStarted = yield* Deferred.make<void>();
      const harness = yield* makeHarness({
        prepare: () =>
          Deferred.succeed(firstAttemptStarted, undefined).pipe(
            Effect.andThen(Effect.sleep("1 second")),
            Effect.as(PREPARED_CONNECTION),
          ),
      });
      const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* Deferred.await(firstAttemptStarted);
      if (retry) {
        yield* supervisor.retryNow;
      }
      yield* harness.setNetworkStatus("offline");
      yield* TestClock.adjust("1 second");
      const settled = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" || state.phase === "offline",
      );

      expect(settled.phase).toBe(phase);
      expect(yield* Ref.get(harness.sessionCount)).toBe(sessions);
    }),
  );

  it.effect("connects to the primary environment while the device reports offline", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({ networkStatus: "offline" });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      const settled = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" || state.phase === "offline",
      );

      expect(settled).toMatchObject({
        phase: "connected",
        network: "unknown",
        attempt: 1,
        lastFailure: null,
      });
      expect(yield* Ref.get(harness.prepareCount)).toBe(1);
    }),
  );

  it.effect(
    "keeps a primary attempt through an offline report and restarts it when the network returns",
    () =>
      Effect.gen(function* () {
        const started = yield* Deferred.make<void>();
        const harness = yield* makeHarness({
          prepare: (attempt) =>
            attempt === 1
              ? Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never))
              : Effect.succeed(PREPARED_CONNECTION),
        });
        const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
          initiallyDesired: true,
        }).pipe(Effect.provide(harness.dependencies));

        yield* Deferred.await(started);
        yield* harness.setNetworkStatus("offline");
        yield* TestClock.adjust("1 second");
        expect(yield* Ref.get(harness.prepareCount)).toBe(1);

        yield* harness.setNetworkStatus("online");
        yield* awaitState(supervisor.state, (state) => state.phase === "connected");
        expect(yield* Ref.get(harness.prepareCount)).toBe(2);
      }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("keeps the latest failure visible throughout the next connection attempt", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        prepare: (attempt) =>
          attempt === 1 ? Effect.fail(transient("Relay connection timed out.")) : Effect.never,
      });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff" && state.attempt === 1,
      );
      yield* TestClock.adjust("3 seconds");

      const retrying = yield* awaitState(
        supervisor.state,
        (state) =>
          state.phase === "connecting" && state.stage === "preparing" && state.attempt === 2,
      );
      expect(retrying).toMatchObject({
        phase: "connecting",
        stage: "preparing",
        attempt: 2,
        lastFailure: {
          _tag: "ConnectionTransientError",
          reason: "transport",
          message: "Relay connection timed out.",
        },
      });
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("checks back on a pending approval every few seconds instead of backing off", () =>
    Effect.gen(function* () {
      const pending = new ConnectionTransientError({
        reason: "approval-pending",
        detail: "Approve this device on Mac mini. It shows code K7QM-2XFD.",
      });
      const harness = yield* makeHarness({
        prepare: (attempt) =>
          Effect.fail(attempt <= 8 ? pending : transient("Relay connection timed out.")),
      });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      for (let attempt = 1; attempt <= 8; attempt++) {
        const waiting = yield* awaitState(
          supervisor.state,
          (state) => state.phase === "backoff" && state.attempt === attempt,
        );
        expect((waiting.retryAt ?? 0) - (yield* Clock.currentTimeMillis)).toBe(4_000);
        yield* TestClock.adjust("4 seconds");
      }
      // The waits do not count toward backoff, so an outage right after starts at the bottom.
      const failed = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff" && state.attempt === 9,
      );
      expect((failed.retryAt ?? 0) - (yield* Clock.currentTimeMillis)).toBeLessThanOrEqual(2_000);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("backs off a device nobody approved once its request has expired", () =>
    Effect.gen(function* () {
      const pending = new ConnectionTransientError({
        reason: "approval-pending",
        detail: "Approve this device on Mac mini. It shows code K7QM-2XFD.",
      });
      const harness = yield* makeHarness({ prepare: () => Effect.fail(pending) });
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(harness.dependencies));

      const delays: number[] = [];
      for (let attempt = 1; attempt <= 156; attempt++) {
        const waiting = yield* awaitState(
          supervisor.state,
          (state) => state.phase === "backoff" && state.attempt === attempt,
        );
        const delay = (waiting.retryAt ?? 0) - (yield* Clock.currentTimeMillis);
        delays.push(delay);
        yield* TestClock.adjust(delay);
      }
      // Ten minutes of 4 s checks, then backoff that never polls faster than that.
      expect(delays.slice(0, 150)).toEqual(Array.from({ length: 150 }, () => 4_000));
      const backoff = delays.slice(150);
      expect(backoff).toHaveLength(6);
      expect(backoff.every((delay) => delay >= 4_000)).toBe(true);
      expect(delays.at(-1)).toBeGreaterThanOrEqual(32_000);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect("converts unexpected driver defects into retryable failures", () =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        prepare: (attempt) =>
          attempt === 1
            ? Effect.die(new Error("Native transport defect."))
            : Effect.succeed(PREPARED_CONNECTION),
      });
      const logs: unknown[] = [];
      const annotations: unknown[] = [];
      const supervisor = yield* EnvironmentSupervisor.make(RELAY_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(Layer.merge(harness.dependencies, recordLogs(logs, annotations))));

      const failed = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff" && state.attempt === 1,
      );
      expect(failed).toMatchObject({
        lastFailure: {
          _tag: "ConnectionTransientError",
          reason: "transport",
          message: "Test environment connection failed unexpectedly.",
        },
      });
      expect(logs).toEqual([["Connection attempt failed with an unexpected defect."]]);
      expect(annotations).toMatchObject([
        { "environment.id": RELAY_TARGET.environmentId, errorName: "Error" },
      ]);

      yield* TestClock.adjust("3 seconds");
      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      expect(yield* Ref.get(harness.prepareCount)).toBe(2);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect.each([
    {
      label: "the attempt's network-status read dies",
      firstPrepare: Effect.never,
      statusDefect: true,
      log: "Connection attempt failed with an unexpected defect.",
    },
    {
      label: "an attempt interrupts itself",
      firstPrepare: Effect.interrupt,
      statusDefect: false,
      log: "Connection attempt failed with an unexpected interruption.",
    },
  ])("retries after $label", ({ firstPrepare, statusDefect, log }) =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        prepare: (attempt) => (attempt === 1 ? firstPrepare : Effect.succeed(PREPARED_CONNECTION)),
      });
      const statusReads = yield* Ref.make(0);
      const logs: unknown[] = [];
      const annotations: Array<Record<string, unknown>> = [];
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(
        Effect.provideService(
          Connectivity.Connectivity,
          Connectivity.Connectivity.of({
            // The supervisor reads once at startup; the second read belongs to the first attempt.
            status: Ref.updateAndGet(statusReads, (count) => count + 1).pipe(
              Effect.flatMap((count) =>
                statusDefect && count === 2
                  ? Effect.die(new Error("Platform connectivity defect."))
                  : Effect.succeed("online" as const),
              ),
            ),
            changes: Stream.never,
          }),
        ),
        Effect.provide(Layer.merge(harness.dependencies, recordLogs(logs, annotations))),
      );

      const failed = yield* awaitState(
        supervisor.state,
        (state) => state.phase === "backoff" && state.attempt === 1,
      );
      expect(failed).toMatchObject({
        generation: 0,
        lastFailure: { _tag: "ConnectionTransientError", reason: "transport" },
      });
      expect(logs).toEqual([[log]]);
      expect(Object.hasOwn(annotations[0]!, "errorType")).toBe(statusDefect);

      yield* TestClock.adjust("999 millis");
      expect(yield* Ref.get(harness.prepareCount)).toBe(1);
      yield* TestClock.adjust("2 seconds");
      yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      expect(yield* Ref.get(harness.prepareCount)).toBe(2);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect.each([
    {
      label: "is interrupted",
      closed: Exit.interrupt(),
      releaseDefect: false,
      log: "Connection attempt failed with an unexpected interruption.",
    },
    {
      label: "fails while interrupted",
      closed: Exit.failCause(
        Cause.combine(Cause.fail(transient("Session closed.")), Cause.interrupt()),
      ),
      releaseDefect: false,
      log: null,
    },
    {
      label: "closes while its release defects",
      closed: Exit.fail(transient("Session closed.")),
      releaseDefect: true,
      log: "Connection release failed with an unexpected defect.",
    },
  ])("reconnects soon after a stable session $label", ({ closed, releaseDefect, log }) =>
    Effect.gen(function* () {
      const harness = yield* makeHarness({
        prepare: (attempt) =>
          attempt === 1 ? Effect.fail(transient()) : Effect.succeed(PREPARED_CONNECTION),
        release: (session) =>
          releaseDefect && session === 1
            ? Effect.die(new Error("Session release defect."))
            : Effect.void,
      });
      const logs: unknown[] = [];
      const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
        initiallyDesired: true,
      }).pipe(Effect.provide(Layer.merge(harness.dependencies, recordLogs(logs))));

      yield* awaitState(supervisor.state, (state) => state.phase === "backoff");
      yield* TestClock.adjust("2 seconds");
      yield* awaitState(
        supervisor.state,
        (state) => state.phase === "connected" && state.generation === 1,
      );
      yield* TestClock.adjust("1 minute");
      yield* harness.closeLatestSession(closed);
      const lost = yield* awaitState(supervisor.state, (state) => state.phase !== "connected");
      expect(logs).toEqual(log === null ? [] : [[log]]);
      expect(lost).toMatchObject({ phase: "backoff", generation: 1 });
      expect(lost.retryAt).toBeLessThanOrEqual((yield* Clock.currentTimeMillis) + 250);

      yield* TestClock.adjust("250 millis");
      const replaced = yield* awaitState(supervisor.state, (state) => state.phase === "connected");
      expect(replaced.generation).toBe(2);
    }).pipe(Effect.provide(TestClock.layer())),
  );

  it.effect(
    "does not reuse a live session's generation when its attempt defects after going live",
    () =>
      Effect.gen(function* () {
        const harness = yield* makeHarness({
          prepare: (attempt) =>
            attempt === 1 ? Effect.fail(transient()) : Effect.succeed(PREPARED_CONNECTION),
        });
        let logCalls = 0;
        const supervisor = yield* EnvironmentSupervisor.make(TARGET_ENTRY, {
          initiallyDesired: true,
        }).pipe(
          Effect.provide(
            Layer.merge(
              harness.dependencies,
              Logger.layer(
                [
                  // Logging the lost session's interruption throws, so the attempt itself defects.
                  Logger.make(() => {
                    logCalls += 1;
                    if (logCalls === 1) throw new Error("Logger defect.");
                  }),
                ],
                { mergeWithExisting: false },
              ),
            ),
          ),
        );

        yield* awaitState(supervisor.state, (state) => state.phase === "backoff");
        yield* TestClock.adjust("2 seconds");
        yield* awaitState(
          supervisor.state,
          (state) => state.phase === "connected" && state.generation === 1,
        );
        yield* harness.closeLatestSession(Exit.interrupt());
        const backoff = yield* awaitState(supervisor.state, (state) => state.phase === "backoff");
        expect(backoff).toMatchObject({ generation: 1, lastFailure: null });

        yield* TestClock.adjust("4 seconds");
        const replaced = yield* awaitState(
          supervisor.state,
          (state) => state.phase === "connected",
        );
        expect(replaced.generation).toBe(2);
      }).pipe(Effect.provide(TestClock.layer())),
  );
});
