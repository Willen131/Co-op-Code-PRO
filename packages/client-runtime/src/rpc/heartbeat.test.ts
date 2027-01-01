import { describe, expect, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Ref from "effect/Ref";
import * as Scope from "effect/Scope";
import * as TestClock from "effect/testing/TestClock";

import { makeSessionHeartbeat } from "./heartbeat.ts";

describe("makeSessionHeartbeat", () => {
  it.effect("arms zero timers and sends zero pings when disabled (quietLocal)", () =>
    Effect.gen(function* () {
      const pings = yield* Ref.make(0);
      const timeouts = yield* Ref.make(0);
      const scope = yield* Scope.Scope;
      const heartbeat = yield* makeSessionHeartbeat({
        enabled: false,
        sendPing: Ref.update(pings, (n) => n + 1).pipe(Effect.as(true)),
        onPingTimeout: Ref.update(timeouts, (n) => n + 1),
      });

      yield* heartbeat.start(scope);
      heartbeat.onOutboundRequest();
      yield* TestClock.adjust("2 hours");

      expect(yield* Ref.get(pings)).toBe(0);
      expect(yield* Ref.get(timeouts)).toBe(0);
    }).pipe(Effect.scoped, Effect.provide(TestClock.layer())),
  );

  it.effect("does not ping at 5s while idle, pings at 30s, and resets on Pong", () =>
    Effect.gen(function* () {
      const pings = yield* Ref.make(0);
      const timeouts = yield* Ref.make(0);
      const scope = yield* Scope.Scope;
      const heartbeat = yield* makeSessionHeartbeat({
        enabled: true,
        sendPing: Ref.update(pings, (n) => n + 1).pipe(Effect.as(true)),
        onPingTimeout: Ref.update(timeouts, (n) => n + 1),
      });

      yield* heartbeat.start(scope);
      yield* TestClock.adjust("29999 millis");
      expect(yield* Ref.get(pings)).toBe(0);

      yield* TestClock.adjust("1 millis");
      expect(yield* Ref.get(pings)).toBe(1);

      yield* TestClock.adjust("10 seconds");
      heartbeat.onInboundFrame();
      yield* TestClock.adjust("29999 millis");
      expect(yield* Ref.get(pings)).toBe(1);
      expect(yield* Ref.get(timeouts)).toBe(0);

      yield* TestClock.adjust("1 millis");
      expect(yield* Ref.get(pings)).toBe(2);
    }).pipe(Effect.scoped, Effect.provide(TestClock.layer())),
  );

  it.effect("suppresses pings while inbound frames keep arriving", () =>
    Effect.gen(function* () {
      const pings = yield* Ref.make(0);
      const timeouts = yield* Ref.make(0);
      const scope = yield* Scope.Scope;
      const heartbeat = yield* makeSessionHeartbeat({
        enabled: true,
        sendPing: Ref.update(pings, (n) => n + 1).pipe(Effect.as(true)),
        onPingTimeout: Ref.update(timeouts, (n) => n + 1),
      });

      yield* heartbeat.start(scope);
      for (let i = 0; i < 20; i += 1) {
        yield* TestClock.adjust("10 seconds");
        heartbeat.onInboundFrame();
      }

      expect(yield* Ref.get(pings)).toBe(0);
      expect(yield* Ref.get(timeouts)).toBe(0);
    }).pipe(Effect.scoped, Effect.provide(TestClock.layer())),
  );

  it.effect("times out strictly 15s after an unanswered idle ping", () =>
    Effect.gen(function* () {
      const pings = yield* Ref.make(0);
      const timeouts = yield* Ref.make(0);
      const scope = yield* Scope.Scope;
      const heartbeat = yield* makeSessionHeartbeat({
        enabled: true,
        sendPing: Ref.update(pings, (n) => n + 1).pipe(Effect.as(true)),
        onPingTimeout: Ref.update(timeouts, (n) => n + 1),
      });

      yield* heartbeat.start(scope);
      yield* TestClock.adjust("30 seconds");
      expect(yield* Ref.get(pings)).toBe(1);
      expect(yield* Ref.get(timeouts)).toBe(0);

      yield* TestClock.adjust("14999 millis");
      expect(yield* Ref.get(timeouts)).toBe(0);

      yield* TestClock.adjust("1 millis");
      expect(yield* Ref.get(timeouts)).toBe(1);
    }).pipe(Effect.scoped, Effect.provide(TestClock.layer())),
  );

  it.effect("shortens quiet wait to 5s when an outbound request awaits a reply", () =>
    Effect.gen(function* () {
      const pings = yield* Ref.make(0);
      const timeouts = yield* Ref.make(0);
      const scope = yield* Scope.Scope;
      const heartbeat = yield* makeSessionHeartbeat({
        enabled: true,
        sendPing: Ref.update(pings, (n) => n + 1).pipe(Effect.as(true)),
        onPingTimeout: Ref.update(timeouts, (n) => n + 1),
      });

      yield* heartbeat.start(scope);
      yield* TestClock.adjust("10 seconds");
      heartbeat.onOutboundRequest();
      yield* TestClock.adjust("4999 millis");
      expect(yield* Ref.get(pings)).toBe(0);

      yield* TestClock.adjust("1 millis");
      expect(yield* Ref.get(pings)).toBe(1);

      yield* TestClock.adjust("15 seconds");
      expect(yield* Ref.get(timeouts)).toBe(1);
    }).pipe(Effect.scoped, Effect.provide(TestClock.layer())),
  );

  it.effect("grants one fresh retry ping after an OS sleep wall-clock jump", () =>
    Effect.gen(function* () {
      const pings = yield* Ref.make(0);
      const timeouts = yield* Ref.make(0);
      let wallMs = 1_000;
      const scope = yield* Scope.Scope;
      const heartbeat = yield* makeSessionHeartbeat({
        enabled: true,
        wallTimeMillis: () => wallMs,
        sendPing: Ref.update(pings, (n) => n + 1).pipe(Effect.as(true)),
        onPingTimeout: Ref.update(timeouts, (n) => n + 1),
      });

      yield* heartbeat.start(scope);
      yield* TestClock.adjust("30 seconds");
      expect(yield* Ref.get(pings)).toBe(1);

      // Simulate a 2-minute OS suspend while waiting for Pong.
      wallMs += 120_000;
      yield* TestClock.adjust("15 seconds");
      expect(yield* Ref.get(timeouts)).toBe(0);
      expect(yield* Ref.get(pings)).toBe(2);

      // Without another jump, a silent retry times out after 15s.
      wallMs += 15_000;
      yield* TestClock.adjust("15 seconds");
      expect(yield* Ref.get(timeouts)).toBe(1);
    }).pipe(Effect.scoped, Effect.provide(TestClock.layer())),
  );

  it.effect(
    "stops cleanly without timeout when sendPing reports socket closed or stop() is called",
    () =>
      Effect.gen(function* () {
        const timeouts = yield* Ref.make(0);
        const scope = yield* Scope.Scope;
        const heartbeat = yield* makeSessionHeartbeat({
          enabled: true,
          sendPing: Effect.succeed(false),
          onPingTimeout: Ref.update(timeouts, (n) => n + 1),
        });

        yield* heartbeat.start(scope);
        yield* TestClock.adjust("2 minutes");
        expect(yield* Ref.get(timeouts)).toBe(0);

        const pings = yield* Ref.make(0);
        const stoppedHeartbeat = yield* makeSessionHeartbeat({
          enabled: true,
          sendPing: Ref.update(pings, (n) => n + 1).pipe(Effect.as(true)),
          onPingTimeout: Ref.update(timeouts, (n) => n + 1),
        });
        yield* stoppedHeartbeat.start(scope);
        yield* stoppedHeartbeat.stop;
        yield* TestClock.adjust("2 minutes");
        expect(yield* Ref.get(pings)).toBe(0);
        expect(yield* Ref.get(timeouts)).toBe(0);
      }).pipe(Effect.scoped, Effect.provide(TestClock.layer())),
  );
});
