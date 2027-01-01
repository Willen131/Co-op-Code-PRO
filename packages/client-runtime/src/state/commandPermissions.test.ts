import { requestGuarded, runStreamGuarded } from "../rpc/client.ts";
import { EnvironmentSupervisor } from "../connection/supervisor.ts";
import * as SubscriptionRef from "effect/SubscriptionRef";
import * as Option from "effect/Option";
import * as Stream from "effect/Stream";
import type { RpcSession } from "../rpc/session.ts";
import { describe, expect, it } from "@effect/vitest";
import { vi } from "vite-plus/test";
import {
  AuthAccessWriteScope,
  AuthDiagnosticsReadScope,
  AuthEnvironmentMaintainScope,
  AuthOrchestrationOperateScope,
  AuthOrchestrationReadScope,
  AuthPreviewOperateScope,
  AuthProvidersManageScope,
  AuthSettingsWriteScope,
  AuthSourceControlWriteScope,
  ThreadId,
  EnvironmentId,
  ORCHESTRATION_V2_WS_METHODS,
  ScheduledTaskId,
  WS_METHODS,
  type AuthSessionState,
} from "@coop-code/contracts";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import { Atom, AtomRegistry, AsyncResult } from "effect/reactivity";
import { EnvironmentRegistry } from "../connection/registry.ts";
import { createCommandPermissions } from "./commandPermissions.ts";
import { createEnvironmentRpcCommand, runAtomCommand } from "./runtime.ts";

vi.mock("./session.ts", () => ({
  createEnvironmentSessionAtoms: () => ({ sessionStateAtom: sessions }),
}));
const sessions = Atom.family((_id: EnvironmentId) =>
  Atom.make<AsyncResult.AsyncResult<AuthSessionState, string>>(AsyncResult.initial()),
);
const env = EnvironmentId.make("target");
const other = EnvironmentId.make("other");
const grant = (allowed: boolean): AuthSessionState => ({
  authenticated: true,
  auth: {
    policy: "remote-reachable",
    bootstrapMethods: [],
    sessionMethods: [],
    sessionCookieName: "test",
  },
  scopes: allowed ? [AuthOrchestrationOperateScope] : [],
  permissions: allowed ? [AuthOrchestrationOperateScope] : [],
});
const runtime = Atom.runtime(
  Layer.succeed(EnvironmentRegistry, {
    run: (_id: EnvironmentId, effect: Effect.Effect<unknown>) => effect,
  } as unknown as EnvironmentRegistry["Service"]),
);
const permissions = createCommandPermissions(runtime, WS_METHODS.scheduledTasksDelete);
const setup = Effect.gen(function* () {
  const registry = AtomRegistry.make();
  registry.mount(sessions(env));
  yield* Effect.addFinalizer(() => Effect.sync(() => registry.dispose()));
  return registry;
});

describe("command permissions", () => {
  it.effect("accepts a paired phone for quota refresh but keeps credential changes guarded", () =>
    Effect.gen(function* () {
      const registry = yield* setup;
      const refresh = createCommandPermissions(runtime, WS_METHODS.serverRefreshUsageMonitor);
      const credential = createCommandPermissions(
        runtime,
        WS_METHODS.serverSetUsageMonitorCredential,
      );
      registry.set(sessions(env), AsyncResult.success({ ...grant(true), mobileAccess: true }));
      expect(registry.get(refresh.permissionAtom(env))).toBe(true);
      yield* refresh.authorize(registry, env);
      expect(registry.get(credential.permissionAtom(env))).toBe(false);
      expect(yield* credential.authorize(registry, env).pipe(Effect.flip)).toMatchObject({
        requiredPermission: AuthProvidersManageScope,
      });
      registry.set(sessions(env), AsyncResult.success(grant(true)));
      expect(registry.get(refresh.permissionAtom(env))).toBe(false);
    }),
  );

  it.effect("allows a phone to list skills but denies both host file commands", () =>
    Effect.gen(function* () {
      const registry = yield* setup;
      const list = createCommandPermissions(runtime, WS_METHODS.providerSkillsList);
      const detail = createCommandPermissions(runtime, WS_METHODS.providerSkillsDetail);
      const bundle = createCommandPermissions(runtime, WS_METHODS.providerSkillsReadBundledFile);
      registry.set(sessions(env), AsyncResult.success({ ...grant(true), mobileAccess: true }));
      expect(registry.get(list.permissionAtom(env))).toBe(false);
      expect(yield* list.authorize(registry, env).pipe(Effect.flip)).toMatchObject({
        requiredPermission: AuthOrchestrationReadScope,
      });
      registry.set(
        sessions(env),
        AsyncResult.success({
          ...grant(false),
          mobileAccess: true,
          permissions: [AuthOrchestrationReadScope],
        }),
      );
      expect(registry.get(list.permissionAtom(env))).toBe(true);
      yield* list.authorize(registry, env);
      for (const command of [detail, bundle]) {
        expect(registry.get(command.permissionAtom(env))).toBe(false);
        expect(yield* command.authorize(registry, env).pipe(Effect.flip)).toMatchObject({
          _tag: "EnvironmentAuthorizationError",
        });
      }
    }),
  );

  it.effect.each([
    WS_METHODS.scheduledTasksListWebhookDeliveries,
    WS_METHODS.scheduledTasksGetWebhookDelivery,
  ])("requires both mobile grants for %s", (method) =>
    Effect.gen(function* () {
      const registry = yield* setup;
      const command = createCommandPermissions(runtime, method);
      const setGrants = (permissions: NonNullable<AuthSessionState["permissions"]>) =>
        registry.set(
          sessions(env),
          AsyncResult.success({ ...grant(false), mobileAccess: true, permissions }),
        );
      setGrants([AuthSettingsWriteScope]);
      expect(registry.get(command.permissionAtom(env))).toBe(false);
      setGrants([AuthOrchestrationOperateScope]);
      expect(registry.get(command.permissionAtom(env))).toBe(false);
      setGrants([AuthSettingsWriteScope, AuthOrchestrationOperateScope]);
      expect(registry.get(command.permissionAtom(env))).toBe(true);
      yield* command.authorize(registry, env);
    }),
  );

  it.effect("requires the destination read grant to refresh providers", () =>
    Effect.gen(function* () {
      const registry = yield* setup;
      const refresh = createCommandPermissions(runtime, WS_METHODS.serverRefreshProviders);
      registry.set(sessions(env), AsyncResult.success(grant(true)));
      expect(registry.get(refresh.permissionAtom(env))).toBe(false);
      expect((yield* refresh.authorize(registry, env).pipe(Effect.flip))._tag).toBe(
        "EnvironmentAuthorizationError",
      );
      registry.set(
        sessions(env),
        AsyncResult.success({
          ...grant(false),
          scopes: [AuthOrchestrationReadScope],
          permissions: [AuthOrchestrationReadScope],
        }),
      );
      expect(registry.get(refresh.permissionAtom(env))).toBe(true);
      yield* refresh.authorize(registry, env);
      registry.set(sessions(other), AsyncResult.success(grant(false)));
      expect(registry.get(refresh.permissionAtom(other))).toBe(false);
      expect((yield* refresh.authorize(registry, other).pipe(Effect.flip))._tag).toBe(
        "EnvironmentAuthorizationError",
      );
      registry.set(sessions(env), AsyncResult.success(grant(false)));
      expect(registry.get(refresh.permissionAtom(env))).toBe(false);
      expect((yield* refresh.authorize(registry, env).pipe(Effect.flip))._tag).toBe(
        "EnvironmentAuthorizationError",
      );
    }),
  );

  it.effect("requires the destination preview grant to close a browser tab", () =>
    Effect.gen(function* () {
      const registry = yield* setup;
      const close = createCommandPermissions(runtime, WS_METHODS.previewClose);
      registry.set(sessions(env), AsyncResult.success(grant(true)));
      expect(registry.get(close.permissionAtom(env))).toBe(false);
      expect((yield* close.authorize(registry, env).pipe(Effect.flip))._tag).toBe(
        "EnvironmentAuthorizationError",
      );
      registry.set(
        sessions(env),
        AsyncResult.success({
          ...grant(false),
          scopes: [AuthPreviewOperateScope],
          permissions: [AuthPreviewOperateScope],
        }),
      );
      expect(registry.get(close.permissionAtom(env))).toBe(true);
      yield* close.authorize(registry, env);
      registry.set(sessions(other), AsyncResult.success(grant(false)));
      expect(registry.get(close.permissionAtom(other))).toBe(false);
      expect((yield* close.authorize(registry, other).pipe(Effect.flip))._tag).toBe(
        "EnvironmentAuthorizationError",
      );
    }),
  );

  it.effect("requires the destination provider grant to remove an incomplete connection", () =>
    Effect.gen(function* () {
      const registry = yield* setup;
      const remove = createCommandPermissions(runtime, WS_METHODS.providerAuthRemoveMethod);
      registry.set(sessions(env), AsyncResult.success(grant(true)));
      expect(registry.get(remove.permissionAtom(env))).toBe(false);
      expect((yield* remove.authorize(registry, env).pipe(Effect.flip))._tag).toBe(
        "EnvironmentAuthorizationError",
      );
      registry.set(
        sessions(env),
        AsyncResult.success({
          ...grant(false),
          scopes: [AuthProvidersManageScope],
          permissions: [AuthProvidersManageScope],
        }),
      );
      expect(registry.get(remove.permissionAtom(env))).toBe(true);
      yield* remove.authorize(registry, env);
      registry.set(sessions(other), AsyncResult.success(grant(false)));
      expect(registry.get(remove.permissionAtom(other))).toBe(false);
    }),
  );

  it.effect.each([
    { method: WS_METHODS.serverGetUsageSummary, scope: AuthDiagnosticsReadScope },
    { method: WS_METHODS.serverUsageMonitor, scope: AuthDiagnosticsReadScope },
    { method: WS_METHODS.serverRefreshUsageRates, scope: AuthDiagnosticsReadScope },
    { method: WS_METHODS.providerSkillsList, scope: AuthOrchestrationReadScope },
    { method: WS_METHODS.providerSkillsDetail, scope: AuthOrchestrationReadScope },
    { method: WS_METHODS.providerSkillsReadBundledFile, scope: AuthOrchestrationReadScope },
    { method: WS_METHODS.serverRunStorageCleanup, scope: AuthSettingsWriteScope },
    { method: WS_METHODS.providerResetContextCalibration, scope: AuthSettingsWriteScope },
    { method: WS_METHODS.serverReclaimDatabaseSpace, scope: AuthEnvironmentMaintainScope },
  ])("requires the destination $scope grant for $method", ({ method, scope }) =>
    Effect.gen(function* () {
      const registry = yield* setup;
      const command = createCommandPermissions(runtime, method);
      registry.set(sessions(env), AsyncResult.success(grant(true)));
      expect(registry.get(command.permissionAtom(env))).toBe(false);
      expect((yield* command.authorize(registry, env).pipe(Effect.flip))._tag).toBe(
        "EnvironmentAuthorizationError",
      );
      registry.set(
        sessions(env),
        AsyncResult.success({ ...grant(true), scopes: [scope], permissions: [scope] }),
      );
      expect(registry.get(command.permissionAtom(env))).toBe(true);
      yield* command.authorize(registry, env);
      registry.set(sessions(other), AsyncResult.success(grant(false)));
      expect(registry.get(command.permissionAtom(other))).toBe(false);
    }),
  );

  it.effect.each([WS_METHODS.serverCheckSecretSource])(
    "requires the destination settings grant for %s",
    (method) =>
      Effect.gen(function* () {
        const registry = yield* setup;
        const check = createCommandPermissions(runtime, method);
        registry.set(sessions(env), AsyncResult.success(grant(true)));
        expect(registry.get(check.permissionAtom(env))).toBe(false);
        registry.set(
          sessions(env),
          AsyncResult.success({
            ...grant(false),
            scopes: [AuthSettingsWriteScope],
            permissions: [AuthSettingsWriteScope],
          }),
        );
        expect(registry.get(check.permissionAtom(env))).toBe(true);
        yield* check.authorize(registry, env);
      }),
  );

  it.effect("requires the destination settings grant to connect or bind an issue tracker", () =>
    Effect.scoped(
      Effect.gen(function* () {
        const registry = yield* setup;
        const connect = createCommandPermissions(runtime, WS_METHODS.issueTrackersConnect);
        const bind = createCommandPermissions(runtime, WS_METHODS.issueTrackersBindProject);
        registry.set(sessions(env), AsyncResult.success(grant(true)));
        expect(registry.get(connect.permissionAtom(env))).toBe(false);
        expect(registry.get(bind.permissionAtom(env))).toBe(false);
        registry.set(
          sessions(env),
          AsyncResult.success({
            ...grant(false),
            scopes: [AuthSettingsWriteScope],
            permissions: [AuthSettingsWriteScope],
          }),
        );
        expect(registry.get(connect.permissionAtom(env))).toBe(true);
        expect(registry.get(bind.permissionAtom(env))).toBe(true);
        yield* connect.authorize(registry, env);
        yield* bind.authorize(registry, env);
      }),
    ),
  );

  it.effect.each([WS_METHODS.scheduledTasksDelete, ORCHESTRATION_V2_WS_METHODS.stopWorkflow])(
    "uses the target grant for both availability and execution of %s",
    (method) =>
      Effect.gen(function* () {
        const registry = yield* setup;
        const permissions = createCommandPermissions(runtime, method);
        registry.set(sessions(env), AsyncResult.success(grant(true)));
        expect(registry.get(permissions.permissionAtom(env))).toBe(true);
        expect(permissions.permissionAtom(env)).toBe(permissions.permissionAtom(env));
        yield* permissions.authorize(registry, env);
        registry.set(sessions(other), AsyncResult.success(grant(false)));
        expect(registry.get(permissions.permissionAtom(other))).toBe(false);
        const denied = yield* permissions.authorize(registry, other).pipe(Effect.flip);
        expect(denied._tag).toBe("EnvironmentAuthorizationError");
      }),
  );
  it.effect("waits for an initial grant", () =>
    Effect.gen(function* () {
      const registry = yield* setup;
      const fiber = yield* permissions.authorize(registry, env).pipe(Effect.forkChild);
      yield* Effect.yieldNow;
      expect(fiber.pollUnsafe()).toBeUndefined();
      registry.set(sessions(env), AsyncResult.success(grant(true)));
      expect(yield* Fiber.join(fiber)).toBeUndefined();
      expect(fiber.pollUnsafe()?._tag).toBe("Success");
    }),
  );
  it.effect(
    "denies failed and unauthenticated sessions, but accepts a cached refreshing grant",
    () =>
      Effect.gen(function* () {
        const registry = yield* setup;
        registry.set(sessions(env), AsyncResult.failure(Cause.fail("offline")));
        expect((yield* permissions.authorize(registry, env).pipe(Effect.flip))._tag).toBe(
          "EnvironmentAuthorizationError",
        );
        registry.set(sessions(env), AsyncResult.success({ ...grant(true), authenticated: false }));
        expect((yield* permissions.authorize(registry, env).pipe(Effect.flip))._tag).toBe(
          "EnvironmentAuthorizationError",
        );
        registry.set(sessions(env), AsyncResult.waiting(AsyncResult.success(grant(true))));
        yield* permissions.authorize(registry, env);
      }),
  );
  it("rechecks permission after waiting in a serial command lane", async () => {
    const registry = AtomRegistry.make();
    const unmount = registry.mount(sessions(env));
    registry.set(sessions(env), AsyncResult.success(grant(true)));
    let release!: () => void;
    let started!: () => void;
    const entered = new Promise<void>((resolve) => {
      started = resolve;
    });
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    let calls = 0;
    const command = createEnvironmentRpcCommand(runtime, {
      label: "test.delete",
      tag: WS_METHODS.scheduledTasksDelete,
      concurrency: { mode: "serial", key: () => "target" },
      execute: () =>
        Effect.promise(async () => {
          calls++;
          started();
          await gate;
          return { id: ScheduledTaskId.make("task") };
        }),
    });
    const target = { environmentId: env, input: { id: ScheduledTaskId.make("task") } };
    try {
      const quiet = { reportFailure: false, reportDefect: false };
      const first = runAtomCommand(registry, command, target, quiet);
      await entered;
      const second = runAtomCommand(registry, command, target, quiet);
      registry.set(sessions(env), AsyncResult.success(grant(false)));
      release();
      expect((await first)._tag).toBe("Success");
      expect((await second)._tag).toBe("Failure");
      expect(calls).toBe(1);
    } finally {
      unmount();
      registry.dispose();
    }
  });
});

it.effect(
  "requires source control alone for git, and both grants when attaching a worktree to a thread",
  () =>
    Effect.gen(function* () {
      const registry = yield* setup;
      registry.set(sessions(env), AsyncResult.success(grant(true)));
      const git = createCommandPermissions(runtime, WS_METHODS.vcsInit);
      expect((yield* git.authorize(registry, env).pipe(Effect.flip)).requiredPermission).toBe(
        AuthSourceControlWriteScope,
      );
      registry.set(
        sessions(env),
        AsyncResult.success({
          ...grant(false),
          scopes: [AuthSourceControlWriteScope],
          permissions: [AuthSourceControlWriteScope],
        }),
      );
      yield* git.authorize(registry, env);
      const prepare = createCommandPermissions(runtime, WS_METHODS.gitPreparePullRequestThread);
      const input = {
        cwd: "/repo",
        reference: "123",
        mode: "worktree",
        threadId: ThreadId.make("thread"),
      };
      expect(registry.get(prepare.permissionAtom(env, input))).toBe(false);
      expect((yield* prepare.authorize(registry, env, input).pipe(Effect.flip)).requiredScope).toBe(
        AuthOrchestrationOperateScope,
      );
      yield* prepare.authorize(registry, env, { ...input, threadId: undefined });
      registry.set(
        sessions(env),
        AsyncResult.success({
          ...grant(true),
          scopes: [AuthSourceControlWriteScope, AuthOrchestrationOperateScope],
          permissions: [AuthSourceControlWriteScope, AuthOrchestrationOperateScope],
        }),
      );
      expect(registry.get(prepare.permissionAtom(env, input))).toBe(true);
      yield* prepare.authorize(registry, env, input);
    }),
);

it.effect.each(["commit", "push", "commit_push", "create_pr", "commit_push_pr"] as const)(
  "%s needs thread read permission only when generating a PR from a thread",
  (action) =>
    Effect.gen(function* () {
      const registry = yield* setup;
      const command = createCommandPermissions(runtime, WS_METHODS.gitRunStackedAction);
      const input = { actionId: "action", cwd: "/repo", action };
      const withThread = { ...input, threadId: ThreadId.make("thread") };
      const session = {
        ...grant(false),
        scopes: [AuthSourceControlWriteScope],
        permissions: [AuthSourceControlWriteScope],
      };
      registry.set(sessions(env), AsyncResult.success(session));
      expect(registry.get(command.permissionAtom(env, input))).toBe(true);
      yield* command.authorize(registry, env, input);
      const readsThread = action === "create_pr" || action === "commit_push_pr";
      expect(registry.get(command.permissionAtom(env, withThread))).toBe(!readsThread);
      if (readsThread) {
        expect(yield* command.authorize(registry, env, withThread).pipe(Effect.flip)).toMatchObject(
          { requiredPermission: AuthOrchestrationReadScope },
        );
      } else {
        yield* command.authorize(registry, env, withThread);
      }
      registry.set(
        sessions(env),
        AsyncResult.success({
          ...session,
          scopes: [AuthSourceControlWriteScope, AuthOrchestrationReadScope],
          permissions: [AuthSourceControlWriteScope, AuthOrchestrationReadScope],
        }),
      );
      expect(registry.get(command.permissionAtom(env, withThread))).toBe(true);
      yield* command.authorize(registry, env, withThread);
    }),
);

it.effect("requires access management to answer a link request", () =>
  Effect.gen(function* () {
    const registry = yield* setup;
    registry.set(sessions(env), AsyncResult.success(grant(true)));
    const answer = createCommandPermissions(runtime, WS_METHODS.peerLinksAnswerRequest);
    expect(registry.get(answer.permissionAtom(env))).toBe(false);
    expect((yield* answer.authorize(registry, env).pipe(Effect.flip)).requiredPermission).toBe(
      AuthAccessWriteScope,
    );
    registry.set(
      sessions(env),
      AsyncResult.success({
        ...grant(false),
        scopes: [AuthAccessWriteScope],
        permissions: [AuthAccessWriteScope],
      }),
    );
    expect(registry.get(answer.permissionAtom(env))).toBe(true);
    yield* answer.authorize(registry, env);
  }),
);

it.effect("honors exact empty permissions and preserves legacy parent grants", () =>
  Effect.gen(function* () {
    const registry = yield* setup;
    const git = createCommandPermissions(runtime, WS_METHODS.vcsInit);
    registry.set(sessions(env), AsyncResult.success({ ...grant(true), permissions: [] }));
    expect(registry.get(git.permissionAtom(env))).toBe(false);
    const denied = yield* git.authorize(registry, env).pipe(Effect.flip);
    expect(denied).toMatchObject({
      requiredPermission: AuthSourceControlWriteScope,
      requiredScope: AuthOrchestrationOperateScope,
    });
    const { permissions: _exact, ...legacy } = grant(true);
    registry.set(sessions(env), AsyncResult.success(legacy));
    expect(registry.get(git.permissionAtom(env))).toBe(true);
    yield* git.authorize(registry, env);
  }),
);

it.effect("rejects protected unary and streamed RPCs outside a guarded command", () =>
  Effect.gen(function* () {
    let writes = 0;
    const session = {
      client: {
        [WS_METHODS.scheduledTasksDelete]: () =>
          Effect.sync(() => {
            writes++;
            return { id: ScheduledTaskId.make("task") };
          }),
        [WS_METHODS.gitRunStackedAction]: () =>
          Stream.fromEffect(
            Effect.sync(() => {
              writes++;
            }),
          ),
      },
    } as unknown as RpcSession;
    const supervisor = {
      target: { environmentId: env, label: "target" },
      session: yield* SubscriptionRef.make(Option.some(session)),
    } as unknown as EnvironmentSupervisor["Service"];
    const unary = yield* requestGuarded(WS_METHODS.scheduledTasksDelete, {
      id: ScheduledTaskId.make("task"),
    }).pipe(Effect.provideService(EnvironmentSupervisor, supervisor), Effect.flip);
    expect(unary._tag).toBe("EnvironmentAuthorizationError");
    const streamed = yield* runStreamGuarded(WS_METHODS.gitRunStackedAction, {
      actionId: "test-action",
      cwd: "/repo",
      action: "commit",
    }).pipe(Stream.runDrain, Effect.provideService(EnvironmentSupervisor, supervisor), Effect.flip);
    expect(streamed._tag).toBe("EnvironmentAuthorizationError");
    expect(writes).toBe(0);
  }),
);
