import { describe, expect, it } from "@effect/vitest";
import { vi } from "vite-plus/test";
import {
  AuthPreviewOperateScope,
  EnvironmentId,
  PreviewTabId,
  ThreadId,
  WS_METHODS,
  type AuthSessionState,
  type PreviewAnnotationSubmissionResult,
} from "@coop-code/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as SubscriptionRef from "effect/SubscriptionRef";
import { AsyncResult, Atom, AtomRegistry } from "effect/reactivity";

import { EnvironmentRegistry } from "../connection/registry.ts";
import { EnvironmentSupervisor } from "../connection/supervisor.ts";
import type { RpcSession } from "../rpc/session.ts";
import { createPreviewEnvironmentAtoms } from "./preview.ts";
import { runAtomCommand } from "./runtime.ts";

const sessions = Atom.family((_id: EnvironmentId) =>
  Atom.make<AsyncResult.AsyncResult<AuthSessionState, string>>(AsyncResult.initial()),
);
vi.mock("./session.ts", () => ({
  createEnvironmentSessionAtoms: () => ({ sessionStateAtom: sessions }),
}));

const env = EnvironmentId.make("remote-preview-env");
const threadId = ThreadId.make("thread-preview-1");
const tabId = PreviewTabId.make("tab-remote-1");

const grant = (allowed: boolean): AuthSessionState => ({
  authenticated: true,
  auth: {
    policy: "remote-reachable",
    bootstrapMethods: [],
    sessionMethods: [],
    sessionCookieName: "test",
  },
  scopes: allowed ? [AuthPreviewOperateScope] : [],
  permissions: allowed ? [AuthPreviewOperateScope] : [],
});

const sampleResult: PreviewAnnotationSubmissionResult = {
  annotation: {
    id: "ann-remote-1",
    pageUrl: "http://127.0.0.1:4173/dashboard",
    pageTitle: "Dashboard",
    comment: "Fix layout overflow",
    includeDiagnostics: true,
    elements: [],
    regions: [],
    strokes: [],
    styleChanges: [],
    screenshot: null,
    createdAt: "2026-12-29T00:00:00.000Z",
  },
  submission: "attach",
};

function makeRuntime(rpcCalls: Record<string, (input: unknown) => Effect.Effect<unknown>>) {
  return Atom.runtime(
    Layer.succeed(EnvironmentRegistry, {
      run: (_id: EnvironmentId, effect: Effect.Effect<unknown>) =>
        Effect.gen(function* () {
          const sessionRef = yield* SubscriptionRef.make(
            Option.some({
              client: rpcCalls,
              generation: 1,
            } as unknown as RpcSession),
          );
          return yield* effect.pipe(
            Effect.provideService(EnvironmentSupervisor, {
              target: { environmentId: env, label: "Remote preview" },
              session: sessionRef,
            } as unknown as EnvironmentSupervisor["Service"]),
          );
        }),
    } as unknown as EnvironmentRegistry["Service"]),
  );
}

describe("createPreviewEnvironmentAtoms element picking", () => {
  it.effect("forwards preview.pickElement and returns the annotation result", () =>
    Effect.gen(function* () {
      const received: unknown[] = [];
      const runtime = makeRuntime({
        [WS_METHODS.previewPickElement]: (input) =>
          Effect.sync(() => {
            received.push(input);
            return sampleResult;
          }),
      });
      const atoms = createPreviewEnvironmentAtoms(runtime);
      const registry = AtomRegistry.make();
      registry.mount(sessions(env));
      yield* Effect.addFinalizer(() => Effect.sync(() => registry.dispose()));
      registry.set(sessions(env), AsyncResult.success(grant(true)));

      const result = yield* Effect.promise(() =>
        runAtomCommand(registry, atoms.pickElement, {
          environmentId: env,
          input: { threadId, tabId },
        }),
      );
      expect(result._tag).toBe("Success");
      if (result._tag === "Success") {
        expect(result.value).toEqual(sampleResult);
      }
      expect(received).toEqual([{ threadId, tabId }]);
    }),
  );

  it.effect("runs preview.cancelPickElement while preview.pickElement is in flight", () =>
    Effect.gen(function* () {
      const gate = yield* Deferred.make<PreviewAnnotationSubmissionResult | null>();
      const cancelCalls: unknown[] = [];
      const runtime = makeRuntime({
        [WS_METHODS.previewPickElement]: () => Deferred.await(gate),
        [WS_METHODS.previewCancelPickElement]: (input) =>
          Effect.gen(function* () {
            cancelCalls.push(input);
            yield* Deferred.succeed(gate, null);
          }),
      });
      const atoms = createPreviewEnvironmentAtoms(runtime);
      const registry = AtomRegistry.make();
      registry.mount(sessions(env));
      yield* Effect.addFinalizer(() => Effect.sync(() => registry.dispose()));
      registry.set(sessions(env), AsyncResult.success(grant(true)));

      const pickFiber = yield* Effect.forkChild(
        Effect.promise(() =>
          runAtomCommand(registry, atoms.pickElement, {
            environmentId: env,
            input: { threadId, tabId },
          }),
        ),
      );
      const cancelResult = yield* Effect.promise(() =>
        runAtomCommand(registry, atoms.cancelPickElement, {
          environmentId: env,
          input: { threadId, tabId },
        }),
      );
      const pickResult = yield* Fiber.join(pickFiber);

      expect(cancelCalls).toEqual([{ threadId, tabId }]);
      expect(cancelResult._tag).toBe("Success");
      expect(pickResult._tag).toBe("Success");
      if (pickResult._tag === "Success") {
        expect(pickResult.value).toBeNull();
      }
    }),
  );

  it.effect("requires preview:operate scope for pickElement and cancelPickElement", () =>
    Effect.gen(function* () {
      const runtime = makeRuntime({
        [WS_METHODS.previewPickElement]: () => Effect.succeed(sampleResult),
        [WS_METHODS.previewCancelPickElement]: () => Effect.void,
      });
      const atoms = createPreviewEnvironmentAtoms(runtime);
      const registry = AtomRegistry.make();
      registry.mount(sessions(env));
      yield* Effect.addFinalizer(() => Effect.sync(() => registry.dispose()));
      registry.set(sessions(env), AsyncResult.success(grant(false)));

      const pickResult = yield* Effect.promise(() =>
        runAtomCommand(registry, atoms.pickElement, {
          environmentId: env,
          input: { threadId, tabId },
        }),
      );
      const cancelResult = yield* Effect.promise(() =>
        runAtomCommand(registry, atoms.cancelPickElement, {
          environmentId: env,
          input: { threadId, tabId },
        }),
      );
      expect(pickResult._tag).toBe("Failure");
      expect(cancelResult._tag).toBe("Failure");
    }),
  );
});
