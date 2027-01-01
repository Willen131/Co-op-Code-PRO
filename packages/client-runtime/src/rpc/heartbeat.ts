import * as Clock from "effect/Clock";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import type * as Scope from "effect/Scope";

import { PING_TIMEOUT } from "./protocol.ts";

export const PING_FRAME = '{"_tag":"Ping"}';
const DEFAULT_ACTIVE_PING_INTERVAL = "5 seconds";
const DEFAULT_IDLE_PING_INTERVAL = "30 seconds";
const DEFAULT_PING_TIMEOUT = PING_TIMEOUT;
const SLEEP_JUMP_GRACE_MS = 5_000;

export interface SessionHeartbeatOptions {
  readonly enabled: boolean;
  readonly activePingInterval?: Duration.Input;
  readonly idlePingInterval?: Duration.Input;
  readonly pingTimeout?: Duration.Input;
  readonly sleepJumpGraceMs?: number;
  readonly wallTimeMillis?: () => number;
  readonly sendPing: Effect.Effect<boolean>;
  readonly onPingTimeout: Effect.Effect<void>;
}

export interface SessionHeartbeat {
  readonly start: (scope: Scope.Scope) => Effect.Effect<void>;
  readonly stop: Effect.Effect<void>;
  readonly onInboundFrame: () => void;
  readonly onOutboundRequest: () => void;
}

export const makeSessionHeartbeat = Effect.fn("RpcSession.makeSessionHeartbeat")(function* (
  options: SessionHeartbeatOptions,
): Effect.fn.Return<SessionHeartbeat> {
  if (!options.enabled) {
    return {
      start: () => Effect.void,
      stop: Effect.void,
      onInboundFrame: () => {},
      onOutboundRequest: () => {},
    };
  }

  const clock = yield* Clock.Clock;
  const activeIntervalNanos = Duration.toNanosUnsafe(
    options.activePingInterval ?? DEFAULT_ACTIVE_PING_INTERVAL,
  );
  const idleIntervalNanos = Duration.toNanosUnsafe(
    options.idlePingInterval ?? DEFAULT_IDLE_PING_INTERVAL,
  );
  const pingTimeoutDuration = Duration.fromInputUnsafe(options.pingTimeout ?? DEFAULT_PING_TIMEOUT);
  const pingTimeoutMs = Duration.toMillis(pingTimeoutDuration);
  const sleepJumpGraceMs = options.sleepJumpGraceMs ?? SLEEP_JUMP_GRACE_MS;
  const wallTimeMillis = options.wallTimeMillis ?? (() => clock.currentTimeMillisUnsafe());

  let started = false;
  let stopped = false;
  let lastFrameNanos = clock.monotonicTimeNanosUnsafe();
  let lastFrameSeq = 0;
  let awaitingReply = false;
  let awaitingReplySinceNanos = lastFrameNanos;
  let waitingForPong = false;
  let wakeWaiter: (() => void) | undefined;

  const wake = () => {
    const resume = wakeWaiter;
    if (resume !== undefined) {
      wakeWaiter = undefined;
      resume();
    }
  };

  const sleepOrWake = (duration: Duration.Duration) =>
    Effect.callback<"woken">((resume) => {
      if (stopped) {
        resume(Effect.succeed("woken"));
        return;
      }
      const onWake = () => resume(Effect.succeed("woken"));
      wakeWaiter = onWake;
      return Effect.sync(() => {
        if (wakeWaiter === onWake) wakeWaiter = undefined;
      });
    }).pipe(
      Effect.timeoutOrElse({
        duration,
        orElse: () => Effect.succeed("elapsed" as const),
      }),
    );

  const loop = Effect.gen(function* () {
    lastFrameNanos = yield* Clock.monotonicTimeNanos;
    if (awaitingReply) {
      awaitingReplySinceNanos = lastFrameNanos;
    }
    while (!stopped) {
      const now = yield* Clock.monotonicTimeNanos;
      const idleDeadline = lastFrameNanos + idleIntervalNanos;
      const activeDeadline = awaitingReplySinceNanos + activeIntervalNanos;
      const deadline =
        awaitingReply && activeDeadline < idleDeadline ? activeDeadline : idleDeadline;
      const remaining = deadline - now;
      if (remaining > 0n) {
        yield* sleepOrWake(Duration.nanos(remaining));
        continue;
      }

      let jumpRetried = false;
      for (;;) {
        if (stopped) return;
        const seqBeforePing = lastFrameSeq;
        waitingForPong = true;
        const sent = yield* options.sendPing;
        if (!sent || stopped) {
          waitingForPong = false;
          return;
        }
        if (lastFrameSeq !== seqBeforePing) {
          waitingForPong = false;
          break;
        }
        const pingStartedWallMs = wallTimeMillis();
        const outcome = yield* sleepOrWake(pingTimeoutDuration);
        if (stopped) {
          waitingForPong = false;
          return;
        }
        if (lastFrameSeq !== seqBeforePing || !waitingForPong) {
          waitingForPong = false;
          break;
        }
        if (outcome === "woken") continue;

        const wallJumpMs = wallTimeMillis() - pingStartedWallMs - pingTimeoutMs;
        if (!jumpRetried && wallJumpMs > sleepJumpGraceMs) {
          jumpRetried = true;
          continue;
        }
        waitingForPong = false;
        stopped = true;
        yield* options.onPingTimeout;
        return;
      }
    }
  }).pipe(
    Effect.ensuring(
      Effect.sync(() => {
        stopped = true;
        wake();
      }),
    ),
  );

  return {
    start: (scope) =>
      Effect.suspend(() => {
        if (started || stopped) return Effect.void;
        started = true;
        return loop.pipe(Effect.forkIn(scope), Effect.asVoid);
      }),
    stop: Effect.sync(() => {
      stopped = true;
      waitingForPong = false;
      wake();
    }),
    onInboundFrame: () => {
      lastFrameNanos = clock.monotonicTimeNanosUnsafe();
      lastFrameSeq += 1;
      awaitingReply = false;
      if (waitingForPong) {
        waitingForPong = false;
        wake();
      }
    },
    onOutboundRequest: () => {
      if (!awaitingReply) {
        awaitingReply = true;
        awaitingReplySinceNanos = clock.monotonicTimeNanosUnsafe();
        if (!waitingForPong) {
          wake();
        }
      }
    },
  };
});
