import { type ClientActivityReportInput, EnvironmentId, WS_METHODS } from "@coop-code/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Clock from "effect/Clock";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as TestClock from "effect/testing/TestClock";
import { vi } from "vite-plus/test";

import { AVAILABLE_CONNECTION_STATE, type SupervisorConnectionState } from "../connection/model.ts";
import * as EnvironmentRegistry from "../connection/registry.ts";

const reports = vi.hoisted((): Array<ClientActivityReportInput> => []);

vi.mock("./client.ts", async (importOriginal) => {
  const { void: sent } = await import("effect/Effect");
  return {
    ...(await importOriginal<typeof import("./client.ts")>()),
    request: (_method: string, input: ClientActivityReportInput) => {
      reports.push(input);
      return sent;
    },
  };
});

import { makeBackgroundActivity } from "./backgroundActivity.ts";

function makeAppState() {
  const state: { current: string; listener: ((next: string) => void) | undefined } = {
    current: "active",
    listener: undefined,
  };
  return {
    source: {
      current: () => state.current,
      onChange: (listener: (next: string) => void) => {
        state.listener = listener;
        return () => {
          state.listener = undefined;
        };
      },
    },
    change: (next: string) => {
      state.current = next;
      state.listener?.(next);
    },
  };
}

const makeActivity = (appState = makeAppState()) =>
  makeBackgroundActivity({
    clientKind: "mobile",
    clientId: Effect.succeed("mobile-device"),
    appState: appState.source,
  });

describe("mobile background activity", () => {
  it.effect("retains VCS demand only while the active subscription lives", () =>
    Effect.gen(function* () {
      const activity = makeActivity();
      const environmentId = EnvironmentId.make("mobile-environment");
      const releasePassive = yield* activity.observeSubscription({
        environmentId,
        method: WS_METHODS.subscribeVcsStatus,
        input: { cwd: "/workspace", includeRemote: false },
      });
      expect(activity.retainedScopes(environmentId)).toEqual([]);

      const release = yield* activity.observeSubscription({
        environmentId,
        method: WS_METHODS.subscribeVcsStatus,
        input: { cwd: "/workspace" },
      });
      expect(activity.retainedScopes(environmentId)).toEqual([
        { type: "vcs-status", cwd: "/workspace" },
      ]);

      yield* releasePassive;
      expect(activity.retainedScopes(environmentId)).toEqual([
        { type: "vcs-status", cwd: "/workspace" },
      ]);

      yield* release;
      expect(activity.retainedScopes(environmentId)).toEqual([]);
    }),
  );

  it.effect("sends backgrounding immediately without waiting on a timer", () =>
    Effect.gen(function* () {
      reports.length = 0;
      const appState = makeAppState();
      const sent = yield* Queue.unbounded<ClientActivityReportInput>();
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries: yield* SubscriptionRef.make(
          new Map([[EnvironmentId.make("environment-reporter-test"), { enabled: true }]]),
        ),
        run: () => Queue.offer(sent, reports.at(-1)!),
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        makeActivity(appState).layerReporter.pipe(
          Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry)),
        ),
      );

      appState.change("background");
      expect(yield* Queue.take(sent)).toMatchObject({
        appState: "background",
        visible: false,
        focused: false,
      });
    }),
  );

  it.effect(
    "skips unchanged environments on scope edits and stays within 120s TTL at 75s cadence",
    () =>
      Effect.gen(function* () {
        reports.length = 0;
        const appState = makeAppState();
        const activity = makeActivity(appState);
        const envA = EnvironmentId.make("mobile-env-a");
        const envB = EnvironmentId.make("mobile-env-b");
        const entries = yield* SubscriptionRef.make(
          new Map([
            [envA, { enabled: true }],
            [envB, { enabled: true }],
          ]),
        );
        const registry = EnvironmentRegistry.EnvironmentRegistry.of({
          entries,
          run: () => Effect.void,
        } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

        yield* Layer.build(
          activity.layerReporter.pipe(
            Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry)),
          ),
        );
        yield* TestClock.adjust("1 second");
        expect(reports.map((report) => report.environmentId)).toEqual([envA, envB]);
        expect(reports[0]?.ttlMs).toBe(120_000);

        const release = yield* activity.observeSubscription({
          environmentId: envA,
          method: WS_METHODS.subscribeVcsStatus,
          input: { cwd: "/workspace-a" },
        });
        yield* TestClock.adjust("1 second");
        expect(reports.slice(2).map((report) => report.environmentId)).toEqual([envA]);

        yield* release;
        yield* TestClock.adjust("1 second");

        reports.length = 0;
        yield* TestClock.adjust("300 seconds");
        const envBReports = reports.filter((report) => report.environmentId === envB);
        expect(envBReports).toHaveLength(4);
        for (let index = 1; index < envBReports.length; index += 1) {
          const previousAt = DateTime.toEpochMillis(envBReports[index - 1]!.observedAt);
          const currentAt = DateTime.toEpochMillis(envBReports[index]!.observedAt);
          expect(currentAt - previousAt).toBeLessThan(envBReports[index - 1]!.ttlMs!);
        }
      }),
  );

  it.effect("re-reports immediately on WebSocket reconnect even within the 15s skip window", () =>
    Effect.gen(function* () {
      reports.length = 0;
      const appState = makeAppState();
      const activity = makeActivity(appState);
      const environmentId = EnvironmentId.make("mobile-reconnect-env");
      const entries = yield* SubscriptionRef.make(new Map([[environmentId, { enabled: true }]]));
      const connectionState = yield* SubscriptionRef.make<SupervisorConnectionState>({
        ...AVAILABLE_CONNECTION_STATE,
        desired: true,
        phase: "connected",
        generation: 1,
      });
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries,
        state: () => SubscriptionRef.get(connectionState),
        stateChanges: () => SubscriptionRef.changes(connectionState),
        run: () => Effect.void,
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        activity.layerReporter.pipe(
          Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry)),
        ),
      );
      yield* TestClock.adjust("1 second");
      expect(reports).toHaveLength(1);

      yield* TestClock.adjust("5 seconds");
      const backoffState: SupervisorConnectionState = {
        ...AVAILABLE_CONNECTION_STATE,
        desired: true,
        phase: "backoff",
        generation: 1,
      };
      const reconnectedState: SupervisorConnectionState = {
        ...AVAILABLE_CONNECTION_STATE,
        desired: true,
        phase: "connected",
        generation: 2,
      };
      yield* SubscriptionRef.set(connectionState, backoffState);
      yield* SubscriptionRef.set(connectionState, reconnectedState);
      yield* TestClock.adjust("1 second");
      expect(reports).toHaveLength(2);
    }),
  );

  it.effect("re-asserts foreground on late background ack and retries failed renewal once", () =>
    Effect.gen(function* () {
      reports.length = 0;
      const appState = makeAppState();
      const activity = makeActivity(appState);
      const envId = EnvironmentId.make("mobile-retry-and-late-ack");
      const entries = yield* SubscriptionRef.make(new Map([[envId, { enabled: true }]]));
      const startMs = yield* Clock.currentTimeMillis;
      let delayNextBackground = true;
      let failOnce = false;
      const delivered: Array<readonly [number, boolean]> = [];
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries,
        run: () => {
          const payload = reports.at(-1)!;
          return Effect.gen(function* () {
            if (failOnce) {
              failOnce = false;
              return yield* Effect.fail("transient-error");
            }
            if (!payload.visible && delayNextBackground) {
              delayNextBackground = false;
              yield* Effect.sleep("2 seconds");
            }
            delivered.push([(yield* Clock.currentTimeMillis) - startMs, payload.visible]);
          });
        },
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        activity.layerReporter.pipe(
          Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry)),
        ),
      );

      yield* TestClock.adjust("1 second");
      expect(delivered).toEqual([[250, true]]);

      appState.change("background");
      yield* TestClock.adjust("500 millis");
      appState.change("active");
      yield* TestClock.adjust("2500 millis");
      expect(delivered).toEqual([
        [250, true],
        [1750, true],
        [3000, false],
        [3250, true],
      ]);

      // Advance to the next 75s heartbeat and fail once: retries once 2s later.
      failOnce = true;
      yield* TestClock.adjust("80 seconds");
      expect(delivered.length).toBe(5);
      expect(delivered.at(-1)?.[1]).toBe(true);
    }),
  );

  it.effect(
    "parks renewal timers while backgrounded and resumes immediate report + 75s cadence on foreground",
    () =>
      Effect.gen(function* () {
        reports.length = 0;
        const appState = makeAppState();
        const activity = makeActivity(appState);
        const envId = EnvironmentId.make("mobile-background-park");
        const entries = yield* SubscriptionRef.make(new Map([[envId, { enabled: true }]]));
        const registry = EnvironmentRegistry.EnvironmentRegistry.of({
          entries,
          run: () => Effect.void,
        } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

        yield* Layer.build(
          activity.layerReporter.pipe(
            Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry)),
          ),
        );
        yield* TestClock.adjust("1 second");
        expect(reports).toHaveLength(1);
        expect(reports[0]?.visible).toBe(true);

        appState.change("background");
        yield* TestClock.adjust("1 second");
        expect(reports).toHaveLength(2);
        expect(reports[1]?.visible).toBe(false);

        reports.length = 0;
        yield* TestClock.adjust("600 seconds");
        expect(reports).toHaveLength(0);

        appState.change("active");
        yield* TestClock.adjust("1 second");
        expect(reports).toHaveLength(1);
        expect(reports[0]?.visible).toBe(true);

        yield* TestClock.adjust("75 seconds");
        expect(reports).toHaveLength(2);
        expect(reports[1]?.visible).toBe(true);
      }),
  );

  it.effect("sends only the initial background state and parks renewals until foregrounded", () =>
    Effect.gen(function* () {
      reports.length = 0;
      const appState = makeAppState();
      appState.change("background");
      const activity = makeActivity(appState);
      const envId = EnvironmentId.make("mobile-start-background");
      const entries = yield* SubscriptionRef.make(new Map([[envId, { enabled: true }]]));
      const registry = EnvironmentRegistry.EnvironmentRegistry.of({
        entries,
        run: () => Effect.void,
      } as unknown as EnvironmentRegistry.EnvironmentRegistry["Service"]);

      yield* Layer.build(
        activity.layerReporter.pipe(
          Layer.provide(Layer.succeed(EnvironmentRegistry.EnvironmentRegistry, registry)),
        ),
      );
      yield* TestClock.adjust("1 second");
      expect(reports).toHaveLength(1);
      expect(reports[0]).toMatchObject({ visible: false, appState: "background" });

      reports.length = 0;
      yield* TestClock.adjust("600 seconds");
      expect(reports).toHaveLength(0);

      appState.change("active");
      yield* TestClock.adjust("1 second");
      expect(reports).toHaveLength(1);
      expect(reports[0]).toMatchObject({ visible: true, appState: "active" });

      yield* TestClock.adjust("75 seconds");
      expect(reports).toHaveLength(2);
      expect(reports[1]).toMatchObject({ visible: true, appState: "active" });
    }),
  );
});
