import {
  BearerConnectionTarget,
  EnvironmentRegistry,
  PrimaryConnectionTarget,
  RelayConnectionTarget,
  SshConnectionTarget,
} from "@coop-code/client-runtime/connection";
import { EnvironmentId, WS_METHODS } from "@coop-code/contracts";
import { afterEach, beforeEach, describe, expect, it } from "@effect/vitest";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as TestClock from "effect/testing/TestClock";
import { vi } from "vite-plus/test";

import {
  type ActivityRegistryEntry,
  entryRequiresForcedLeaseRenewal,
  isLoopbackPrimaryTarget,
  layer,
  nextActivityRenewalDelayMs,
  observeBackgroundActivitySubscription,
  retainedBackgroundScopes,
} from "./backgroundActivityReporter.ts";

describe("wasRecentlyInteracted", () => {
  it.effect("retains an observed subscription until its returned finalizer runs", () =>
    Effect.gen(function* () {
      const environmentId = EnvironmentId.make("environment-observation-test");
      const scope = { type: "vcs-status" as const, cwd: "/repo" };
      const releasePassive = yield* observeBackgroundActivitySubscription({
        environmentId,
        method: WS_METHODS.subscribeVcsStatus,
        input: { cwd: scope.cwd, includeRemote: false },
      });
      expect(retainedBackgroundScopes(environmentId)).toEqual([]);
      const release = yield* observeBackgroundActivitySubscription({
        environmentId,
        method: WS_METHODS.subscribeVcsStatus,
        input: { cwd: scope.cwd },
      });

      expect(retainedBackgroundScopes(environmentId)).toEqual([scope]);

      yield* releasePassive;
      expect(retainedBackgroundScopes(environmentId)).toEqual([scope]);

      yield* release;
      expect(retainedBackgroundScopes(environmentId)).toEqual([]);
    }),
  );

  it.effect("keeps delimiter-containing environment and scope values distinct", () =>
    Effect.gen(function* () {
      const firstEnvironmentId = EnvironmentId.make("a");
      const secondEnvironmentId = EnvironmentId.make("a:vcs-status:b");
      const releaseFirst = yield* observeBackgroundActivitySubscription({
        environmentId: firstEnvironmentId,
        method: WS_METHODS.subscribeVcsStatus,
        input: { cwd: "b:vcs-status:c" },
      });
      const releaseSecond = yield* observeBackgroundActivitySubscription({
        environmentId: secondEnvironmentId,
        method: WS_METHODS.subscribeVcsStatus,
        input: { cwd: "c" },
      });

      expect(retainedBackgroundScopes(firstEnvironmentId)).toEqual([
        { type: "vcs-status", cwd: "b:vcs-status:c" },
      ]);
      expect(retainedBackgroundScopes(secondEnvironmentId)).toEqual([
        { type: "vcs-status", cwd: "c" },
      ]);

      yield* Effect.all([releaseFirst, releaseSecond]);
    }),
  );
});

describe("renewal scheduling policy", () => {
  const localId = EnvironmentId.make("env-local");
  const sshId = EnvironmentId.make("env-ssh");
  const tailscaleId = EnvironmentId.make("env-tailscale");
  const localTarget = new PrimaryConnectionTarget({
    environmentId: localId,
    label: "Local",
    httpBaseUrl: "http://127.0.0.1:3773/",
    wsBaseUrl: "ws://127.0.0.1:3773/",
  });
  const tailscaleTarget = new PrimaryConnectionTarget({
    environmentId: tailscaleId,
    label: "Tailscale",
    httpBaseUrl: "https://devbox.tail1234.ts.net/",
    wsBaseUrl: "wss://devbox.tail1234.ts.net/",
  });
  const sshTarget = new SshConnectionTarget({
    environmentId: sshId,
    label: "SSH",
    connectionId: "ssh:devbox",
  });
  const relayTarget = new RelayConnectionTarget({
    environmentId: EnvironmentId.make("env-relay"),
    label: "Relay",
  });
  const bearerTarget = new BearerConnectionTarget({
    environmentId: EnvironmentId.make("env-bearer"),
    label: "Bearer",
    connectionId: "local:wsl",
  });

  it("distinguishes loopback primary from remote, SSH, Tailscale, and disabled entries", () => {
    expect(isLoopbackPrimaryTarget(localTarget)).toBe(true);
    expect(
      isLoopbackPrimaryTarget(
        new PrimaryConnectionTarget({
          environmentId: localId,
          label: "IPv6 Local",
          httpBaseUrl: "http://[::1]:3773/",
          wsBaseUrl: "ws://[::1]:3773/",
        }),
      ),
    ).toBe(true);
    expect(isLoopbackPrimaryTarget(tailscaleTarget)).toBe(false);
    expect(isLoopbackPrimaryTarget(sshTarget)).toBe(false);

    expect(entryRequiresForcedLeaseRenewal({ target: localTarget, enabled: true })).toBe(false);
    expect(entryRequiresForcedLeaseRenewal({ target: tailscaleTarget, enabled: true })).toBe(true);
    expect(entryRequiresForcedLeaseRenewal({ target: sshTarget, enabled: true })).toBe(true);
    expect(entryRequiresForcedLeaseRenewal({ target: relayTarget, enabled: true })).toBe(true);
    expect(entryRequiresForcedLeaseRenewal({ target: bearerTarget, enabled: true })).toBe(true);
    expect(entryRequiresForcedLeaseRenewal({ target: sshTarget, enabled: false })).toBe(false);
  });

  it("returns null when idle or hidden on loopback-only, and keeps renewal for forced-lease targets", () => {
    const localOnly = new Map([[localId, { target: localTarget, enabled: true }]]);
    expect(
      nextActivityRenewalDelayMs({
        entries: localOnly,
        lastInteractionAtMs: 0,
        nowMs: 0,
        lastRenewalAtMs: 0,
        visible: true,
      }),
    ).toBe(25_000);
    expect(
      nextActivityRenewalDelayMs({
        entries: localOnly,
        lastInteractionAtMs: 0,
        nowMs: 25_000,
        lastRenewalAtMs: 25_000,
        visible: true,
      }),
    ).toBeNull();
    expect(
      nextActivityRenewalDelayMs({
        entries: localOnly,
        lastInteractionAtMs: 0,
        nowMs: 5_000,
        lastRenewalAtMs: 5_000,
        visible: false,
      }),
    ).toBeNull();

    const withSsh = new Map([
      [localId, { target: localTarget, enabled: true }],
      [sshId, { target: sshTarget, enabled: true }],
    ]);
    expect(
      nextActivityRenewalDelayMs({
        entries: withSsh,
        lastInteractionAtMs: 0,
        nowMs: 120_000,
        lastRenewalAtMs: 120_000,
        visible: false,
      }),
    ).toBe(25_000);
  });
});

describe("layer", () => {
  let windowTarget: EventTarget;
  let documentTarget: EventTarget;
  let docState: { visibilityState: DocumentVisibilityState };

  beforeEach(() => {
    windowTarget = new EventTarget();
    documentTarget = new EventTarget();
    docState = { visibilityState: "visible" };
    vi.stubGlobal("window", {
      addEventListener: windowTarget.addEventListener.bind(windowTarget),
      removeEventListener: windowTarget.removeEventListener.bind(windowTarget),
      localStorage: { getItem: () => "client", setItem: () => undefined },
    });
    vi.stubGlobal("document", {
      addEventListener: documentTarget.addEventListener.bind(documentTarget),
      removeEventListener: documentTarget.removeEventListener.bind(documentTarget),
      get visibilityState() {
        return docState.visibilityState;
      },
      hasFocus: () => docState.visibilityState === "visible",
    });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  // As when an environment's connection is torn down while its report is in flight.
  it.effect("keeps reporting after a report is interrupted", () =>
    Effect.gen(function* () {
      const entries = yield* SubscriptionRef.make(
        new Map([[EnvironmentId.make("environment-reporter-test"), {}]]),
      );
      let calls = 0;
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries,
        run: () => {
          calls += 1;
          return calls === 1 ? Effect.failCause(Cause.interrupt()) : Effect.void;
        },
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        layer.pipe(Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry))),
      );
      yield* TestClock.adjust("1 second");
      expect(calls).toBe(1);

      yield* TestClock.adjust("25 seconds");
      expect(calls).toBe(2);
    }),
  );

  it.effect("keeps reporting after a report never settles", () =>
    Effect.gen(function* () {
      const entries = yield* SubscriptionRef.make(
        new Map([[EnvironmentId.make("environment-reporter-test"), {}]]),
      );
      let calls = 0;
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries,
        run: () => {
          calls += 1;
          return calls === 1 ? Effect.never : Effect.void;
        },
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        layer.pipe(Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry))),
      );
      yield* TestClock.adjust("1 second");
      expect(calls).toBe(1);

      yield* TestClock.adjust("25 seconds");
      expect(calls).toBe(2);
    }),
  );

  it.effect("parks idle single local primary without 25s wakeups and wakes on interaction", () =>
    Effect.gen(function* () {
      const localId = EnvironmentId.make("env-local-idle");
      const entries = yield* SubscriptionRef.make(
        new Map([
          [
            localId,
            {
              target: new PrimaryConnectionTarget({
                environmentId: localId,
                label: "Local",
                httpBaseUrl: "http://127.0.0.1:3773/",
                wsBaseUrl: "ws://127.0.0.1:3773/",
              }),
              enabled: true,
            },
          ],
        ]),
      );
      let calls = 0;
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries,
        run: () => {
          calls += 1;
          return Effect.void;
        },
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        layer.pipe(Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry))),
      );
      yield* TestClock.adjust("1 second");
      expect(calls).toBe(1);

      yield* TestClock.adjust("25 seconds");
      expect(calls).toBe(2);

      yield* TestClock.adjust("10 minutes");
      expect(calls).toBe(2);

      windowTarget.dispatchEvent(new Event("pointermove"));
      yield* TestClock.adjust("1 second");
      expect(calls).toBe(3);

      yield* TestClock.adjust("25 seconds");
      expect(calls).toBe(4);

      yield* TestClock.adjust("10 minutes");
      expect(calls).toBe(4);
    }),
  );

  it.effect("re-arms renewal when interaction occurs inside the recent window after parking", () =>
    Effect.gen(function* () {
      const localId = EnvironmentId.make("env-local-rearm");
      const entries = yield* SubscriptionRef.make(
        new Map([
          [
            localId,
            {
              target: new PrimaryConnectionTarget({
                environmentId: localId,
                label: "Local",
                httpBaseUrl: "http://127.0.0.1:3773/",
                wsBaseUrl: "ws://127.0.0.1:3773/",
              }),
              enabled: true,
            },
          ],
        ]),
      );
      let calls = 0;
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries,
        run: () => {
          calls += 1;
          return Effect.void;
        },
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        layer.pipe(Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry))),
      );
      yield* TestClock.adjust("1 second");
      expect(calls).toBe(1);

      yield* TestClock.adjust("25 seconds");
      expect(calls).toBe(2);

      yield* TestClock.adjust("5 seconds");
      windowTarget.dispatchEvent(new Event("pointermove"));
      yield* TestClock.adjust("1 second");
      expect(calls).toBe(2);

      yield* TestClock.adjust("20 seconds");
      expect(calls).toBe(3);

      yield* TestClock.adjust("25 seconds");
      expect(calls).toBe(4);

      yield* TestClock.adjust("10 minutes");
      expect(calls).toBe(4);
    }),
  );

  it.effect("cancels local primary renewal immediately when hidden", () =>
    Effect.gen(function* () {
      const localId = EnvironmentId.make("env-local-hidden");
      const entries = yield* SubscriptionRef.make(
        new Map([
          [
            localId,
            {
              target: new PrimaryConnectionTarget({
                environmentId: localId,
                label: "Local",
                httpBaseUrl: "http://127.0.0.1:3773/",
                wsBaseUrl: "ws://127.0.0.1:3773/",
              }),
              enabled: true,
            },
          ],
        ]),
      );
      let calls = 0;
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries,
        run: () => {
          calls += 1;
          return Effect.void;
        },
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        layer.pipe(Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry))),
      );
      yield* TestClock.adjust("1 second");
      expect(calls).toBe(1);

      yield* TestClock.adjust("4 seconds");
      docState.visibilityState = "hidden";
      documentTarget.dispatchEvent(new Event("visibilitychange"));
      yield* TestClock.adjust("1 second");
      expect(calls).toBe(2);

      yield* TestClock.adjust("10 minutes");
      expect(calls).toBe(2);
    }),
  );

  it.effect("keeps 25s forced lease renewals for SSH and Tailscale even when idle and hidden", () =>
    Effect.gen(function* () {
      docState.visibilityState = "hidden";
      const sshId = EnvironmentId.make("env-ssh-forced");
      const tailscaleId = EnvironmentId.make("env-tailscale-forced");
      const entries = yield* SubscriptionRef.make(
        new Map<EnvironmentId, ActivityRegistryEntry>([
          [
            sshId,
            {
              target: new SshConnectionTarget({
                environmentId: sshId,
                label: "SSH",
                connectionId: "ssh:devbox",
              }),
              enabled: true,
            },
          ],
          [
            tailscaleId,
            {
              target: new PrimaryConnectionTarget({
                environmentId: tailscaleId,
                label: "Tailscale",
                httpBaseUrl: "https://devbox.tail1234.ts.net/",
                wsBaseUrl: "wss://devbox.tail1234.ts.net/",
              }),
              enabled: true,
            },
          ],
        ]),
      );
      const counts = new Map<EnvironmentId, number>();
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries,
        run: (environmentId: EnvironmentId) => {
          counts.set(environmentId, (counts.get(environmentId) ?? 0) + 1);
          return Effect.void;
        },
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        layer.pipe(Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry))),
      );
      yield* TestClock.adjust("1 second");
      expect(counts.get(sshId)).toBe(1);
      expect(counts.get(tailscaleId)).toBe(1);

      yield* TestClock.adjust("75 seconds");
      expect(counts.get(sshId)).toBe(4);
      expect(counts.get(tailscaleId)).toBe(4);
    }),
  );

  it.effect("resumes renewal when SSH is added to idle local and re-parks when removed", () =>
    Effect.gen(function* () {
      const localId = EnvironmentId.make("env-local-dynamic");
      const sshId = EnvironmentId.make("env-ssh-dynamic");
      const localEntry = {
        target: new PrimaryConnectionTarget({
          environmentId: localId,
          label: "Local",
          httpBaseUrl: "http://127.0.0.1:3773/",
          wsBaseUrl: "ws://127.0.0.1:3773/",
        }),
        enabled: true,
      };
      const sshEntry = {
        target: new SshConnectionTarget({
          environmentId: sshId,
          label: "SSH",
          connectionId: "ssh:devbox",
        }),
        enabled: true,
      };
      const entries = yield* SubscriptionRef.make(
        new Map<EnvironmentId, typeof localEntry | typeof sshEntry>([[localId, localEntry]]),
      );
      const counts = new Map<EnvironmentId, number>();
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries,
        run: (environmentId: EnvironmentId) => {
          counts.set(environmentId, (counts.get(environmentId) ?? 0) + 1);
          return Effect.void;
        },
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        layer.pipe(Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry))),
      );
      yield* TestClock.adjust("1 second");
      expect(counts.get(localId)).toBe(1);

      yield* TestClock.adjust("25 seconds");
      expect(counts.get(localId)).toBe(2);

      yield* TestClock.adjust("2 minutes");
      expect(counts.get(localId)).toBe(2);

      yield* SubscriptionRef.set(
        entries,
        new Map<EnvironmentId, typeof localEntry | typeof sshEntry>([
          [localId, localEntry],
          [sshId, sshEntry],
        ]),
      );
      yield* TestClock.adjust("1 second");
      expect(counts.get(localId)).toBe(3);
      expect(counts.get(sshId)).toBe(1);

      yield* TestClock.adjust("25 seconds");
      expect(counts.get(localId)).toBe(3);
      expect(counts.get(sshId)).toBe(2);

      yield* SubscriptionRef.set(
        entries,
        new Map<EnvironmentId, typeof localEntry | typeof sshEntry>([[localId, localEntry]]),
      );
      yield* TestClock.adjust("1 second");
      expect(counts.get(localId)).toBe(4);
      expect(counts.get(sshId)).toBe(2);

      yield* TestClock.adjust("10 minutes");
      expect(counts.get(localId)).toBe(4);
      expect(counts.get(sshId)).toBe(2);
    }),
  );
});
