import {
  canReuseCachedPlatformRegistration,
  primaryRegistrationToRetainAfterTopologyRead,
} from "./platformRegistrations";
import {
  AuthStandardClientScopes,
  EnvironmentId,
  PRIMARY_LOCAL_ENVIRONMENT_ID,
  type DesktopBridge,
  type DesktopSshEnvironmentBootstrap,
  type DesktopSshEnvironmentTarget,
} from "@coop-code/contracts";
import { describe, expect, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import { afterEach, vi } from "vite-plus/test";
import { ClientCapabilities } from "@coop-code/client-runtime/platform";
import {
  ConnectionBlockedError,
  ConnectionTransientError,
  PrimaryConnectionTarget,
  Wakeups,
} from "@coop-code/client-runtime/connection";

import { __resetDesktopPrimaryAuthForTests } from "../environments/primary/desktopAuth.ts";
import {
  canRetainCachedPlatformRegistrationAfterRefreshFailure,
  layer,
  isRejectedBootstrapCredentialError,
  isRejectedSecondaryBootstrap,
  nextRejectedSecondaryBootstrap,
  prepareDesktopSshEnvironment,
  provisionDesktopSshEnvironment,
  secondaryRegistrationsToRetainAfterTopologyRead,
} from "./platform.ts";
import { createConnectionWakeupsStream, observeForeground } from "./foreground";
import { APP_VERSION } from "../branding.ts";

const TARGET: DesktopSshEnvironmentTarget = {
  alias: "devbox",
  hostname: "devbox.example.test",
  username: "developer",
  port: 22,
};

const SSH_BOOTSTRAP = {
  target: TARGET,
  httpBaseUrl: "http://127.0.0.1:3201/",
  wsBaseUrl: "ws://127.0.0.1:3201/",
  pairingToken: "abandoned-token",
};

function pendingSetup() {
  let resolve!: (bootstrap: DesktopSshEnvironmentBootstrap) => void;
  let reject!: (cause: unknown) => void;
  const promise = new Promise<DesktopSshEnvironmentBootstrap>((onResolve, onReject) => {
    resolve = onResolve;
    reject = onReject;
  });
  return { promise, resolve, reject };
}

afterEach(() => {
  __resetDesktopPrimaryAuthForTests();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function makeBridge(
  calls: string[],
  options?: {
    readonly failDescriptor?: boolean;
    readonly savedTokenRejected?: boolean;
    readonly savedTokenPermissions?: ReadonlyArray<string>;
  },
): DesktopBridge {
  return {
    getClientPlatform: () => "linux",
    getLocalEnvironmentEnabled: () => true,
    ensureSshEnvironment: async (
      target: DesktopSshEnvironmentTarget,
      ensureOptions?: { issuePairingToken?: boolean },
    ) => {
      calls.push("ensure");
      return {
        target,
        httpBaseUrl: "http://127.0.0.1:3201/",
        wsBaseUrl: "ws://127.0.0.1:3201/",
        pairingToken: ensureOptions?.issuePairingToken === true ? "pairing-token" : null,
      };
    },
    disconnectSshEnvironment: async () => {
      calls.push("disconnect");
    },
    fetchSshSessionState: async () => {
      calls.push("session");
      return {
        authenticated: options?.savedTokenRejected !== true,
        permissions: options?.savedTokenPermissions ?? AuthStandardClientScopes,
      };
    },
    fetchSshEnvironmentDescriptor: async () => {
      calls.push("descriptor");
      if (options?.failDescriptor === true) {
        throw new Error("descriptor unavailable");
      }
      return {
        environmentId: EnvironmentId.make("environment-ssh"),
        label: "SSH environment",
        platform: {
          os: "linux",
          arch: "x64",
        },
        serverVersion: "0.0.0-test",
        capabilities: {
          repositoryIdentity: true,
        },
      };
    },
    bootstrapSshBearerSession: async () => {
      calls.push("token");
      return {
        access_token: "bearer-token",
        issued_token_type: "urn:ietf:params:oauth:token-type:access_token",
        token_type: "Bearer",
        expires_in: 3_600,
        scope: AuthStandardClientScopes.join(" "),
      };
    },
  } as unknown as DesktopBridge;
}

describe("desktop SSH pairing", () => {
  it.effect("does not consume the credential when adding a route to a different machine", () =>
    Effect.gen(function* () {
      const calls: string[] = [];

      const error = yield* provisionDesktopSshEnvironment(
        makeBridge(calls),
        TARGET,
        EnvironmentId.make("some-other-machine"),
      ).pipe(Effect.flip);

      expect(error).toMatchObject({ reason: "configuration" });
      expect(calls).toEqual(["ensure", "descriptor"]);
    }),
  );

  it.effect("exchanges one setup credential after repeated interrupted provisions", () =>
    Effect.gen(function* () {
      const bridge = makeBridge([]);
      const setup = pendingSetup();
      const ensure = vi.spyOn(bridge, "ensureSshEnvironment").mockReturnValue(setup.promise);
      const exchange = vi.spyOn(bridge, "bootstrapSshBearerSession");
      for (let attempt = 0; attempt < 2; attempt += 1) {
        const interrupted = yield* Effect.forkChild(
          provisionDesktopSshEnvironment(bridge, TARGET),
          { startImmediately: true },
        );
        yield* Fiber.interrupt(interrupted);
      }

      const retry = yield* Effect.forkChild(provisionDesktopSshEnvironment(bridge, TARGET), {
        startImmediately: true,
      });
      setup.resolve(SSH_BOOTSTRAP);
      const provisioned = yield* Fiber.join(retry);

      expect(provisioned.bearerToken).toBe("bearer-token");
      expect(ensure).toHaveBeenCalledExactlyOnceWith(TARGET, { issuePairingToken: true });
      expect(exchange).toHaveBeenCalledExactlyOnceWith(
        SSH_BOOTSTRAP.httpBaseUrl,
        "abandoned-token",
      );
    }),
  );

  it.effect("starts fresh after an abandoned setup settles in success or failure", () =>
    Effect.gen(function* () {
      for (const outcome of ["success", "failure"]) {
        const bridge = makeBridge([]);
        const setup = pendingSetup();
        const ensure = vi.spyOn(bridge, "ensureSshEnvironment").mockReturnValueOnce(setup.promise);
        const exchange = vi.spyOn(bridge, "bootstrapSshBearerSession");
        const interrupted = yield* Effect.forkChild(
          provisionDesktopSshEnvironment(bridge, TARGET),
          { startImmediately: true },
        );
        yield* Fiber.interrupt(interrupted);
        if (outcome === "success") setup.resolve(SSH_BOOTSTRAP);
        else setup.reject(new Error("remote launch failed"));
        yield* Effect.promise(() =>
          setup.promise.then(
            () => undefined,
            () => undefined,
          ),
        );

        const provisioned = yield* provisionDesktopSshEnvironment(bridge, TARGET);

        expect(provisioned.bearerToken).toBe("bearer-token");
        expect(ensure).toHaveBeenCalledTimes(2);
        expect(exchange).toHaveBeenCalledExactlyOnceWith(
          SSH_BOOTSTRAP.httpBaseUrl,
          "pairing-token",
        );
      }
    }),
  );

  it.effect("disconnect invalidates unfinished setup even before provision is interrupted", () =>
    Effect.gen(function* () {
      const calls: string[] = [];
      const bridge = makeBridge(calls);
      const setup = pendingSetup();
      const ensure = vi.spyOn(bridge, "ensureSshEnvironment").mockReturnValueOnce(setup.promise);
      const exchange = vi.spyOn(bridge, "bootstrapSshBearerSession");
      vi.stubGlobal("window", { desktopBridge: bridge });
      const ssh = yield* ClientCapabilities.SshEnvironmentGateway.pipe(Effect.provide(layer));
      const interrupted = yield* Effect.forkChild(ssh.provision(TARGET), {
        startImmediately: true,
      });
      yield* ssh.disconnect(TARGET);
      yield* Fiber.interrupt(interrupted);

      const retry = yield* Effect.forkChild(ssh.provision(TARGET), { startImmediately: true });
      setup.resolve(SSH_BOOTSTRAP);
      const provisioned = yield* Fiber.join(retry);

      expect(provisioned.bearerToken).toBe("bearer-token");
      expect(ensure).toHaveBeenCalledTimes(2);
      expect(calls).toEqual(["disconnect", "ensure", "descriptor", "token"]);
      expect(exchange).toHaveBeenCalledExactlyOnceWith(SSH_BOOTSTRAP.httpBaseUrl, "pairing-token");
    }),
  );

  const failPairing = (serverVersion: string, message: string) => {
    const bridge = makeBridge([]);
    const fetchDescriptor = bridge.fetchSshEnvironmentDescriptor;
    vi.spyOn(bridge, "fetchSshEnvironmentDescriptor").mockImplementation(async (url) => ({
      ...(await fetchDescriptor(url)),
      serverVersion,
    }));
    vi.spyOn(bridge, "bootstrapSshBearerSession").mockRejectedValue(new Error(message));
    return provisionDesktopSshEnvironment(bridge, TARGET).pipe(Effect.flip);
  };
  const PAIRING_500 =
    "[ssh_http:500] SSH remote API request failed during bootstrap-bearer-session.";

  it.effect("blocks with both versions when a server on another build rejects pairing", () =>
    Effect.gen(function* () {
      const error = yield* failPairing("0.0.46-nightly.20261004.2652", PAIRING_500);

      expect(error).toBeInstanceOf(ConnectionBlockedError);
      expect(error.detail).toContain("0.0.46-nightly.20261004.2652");
      expect(error.detail).toContain(APP_VERSION);
    }),
  );

  it.effect("keeps retrying pairing failures that are not a version mismatch", () =>
    Effect.gen(function* () {
      expect(yield* failPairing(APP_VERSION, PAIRING_500)).toBeInstanceOf(ConnectionTransientError);
      expect(
        yield* failPairing(
          "0.0.46-nightly.20261004.2652",
          "SSH remote API request failed during bootstrap-bearer-session.",
        ),
      ).toBeInstanceOf(ConnectionTransientError);
    }),
  );

  it.effect("reconnects with the saved token while it holds every standard scope", () =>
    Effect.gen(function* () {
      const calls: string[] = [];

      const bridge = makeBridge(calls);
      const ensure = vi.spyOn(bridge, "ensureSshEnvironment");
      const prepared = yield* prepareDesktopSshEnvironment(bridge, {
        target: TARGET,
        expectedEnvironmentId: EnvironmentId.make("environment-ssh"),
        bearerToken: "saved-token",
      });

      expect(prepared.bearerToken).toBe("saved-token");
      expect(ensure).toHaveBeenCalledExactlyOnceWith(TARGET, { issuePairingToken: false });
      expect(calls).toEqual(["ensure", "descriptor", "session"]);
    }),
  );

  it.effect("pairs again when the host no longer accepts the saved token", () =>
    Effect.gen(function* () {
      const calls: string[] = [];

      const prepared = yield* prepareDesktopSshEnvironment(
        makeBridge(calls, { savedTokenRejected: true }),
        {
          target: TARGET,
          expectedEnvironmentId: EnvironmentId.make("environment-ssh"),
          bearerToken: "saved-token",
        },
      );

      expect(prepared.bearerToken).toBe("bearer-token");
      expect(calls).toEqual(["ensure", "descriptor", "session", "ensure", "descriptor", "token"]);
    }),
  );

  it.effect("pairs again when the saved token predates a standard scope", () =>
    Effect.gen(function* () {
      const calls: string[] = [];

      const prepared = yield* prepareDesktopSshEnvironment(
        makeBridge(calls, {
          savedTokenPermissions: ["orchestration:read", "orchestration:operate"],
        }),
        {
          target: TARGET,
          expectedEnvironmentId: EnvironmentId.make("environment-ssh"),
          bearerToken: "saved-token",
        },
      );

      expect(prepared.bearerToken).toBe("bearer-token");
      expect(calls).toEqual(["ensure", "descriptor", "session", "ensure", "descriptor", "token"]);
    }),
  );

  it.effect("stops before sending the saved token or pairing on a different machine", () =>
    Effect.gen(function* () {
      const calls: string[] = [];

      const error = yield* prepareDesktopSshEnvironment(makeBridge(calls), {
        target: TARGET,
        expectedEnvironmentId: EnvironmentId.make("some-other-machine"),
        bearerToken: "saved-token",
      }).pipe(Effect.flip);

      expect(error).toMatchObject({ reason: "configuration" });
      expect(calls).toEqual(["ensure", "descriptor"]);
    }),
  );
});

describe("desktop-local bearer cache", () => {
  const registration = {} as never;

  it("retains only unexpired secondaries after a topology read failure", () => {
    const valid = {
      expiresAtEpochMs: 20_000,
      signature: "valid-secondary",
      registration,
      refreshAtEpochMs: 15_000,
    };
    const previous = new Map([
      ["valid-secondary", valid],
      [
        "expired-secondary",
        {
          expiresAtEpochMs: 10_000,
          signature: "expired-secondary",
          registration,
          refreshAtEpochMs: 5_000,
        },
      ],
    ]);

    expect(
      secondaryRegistrationsToRetainAfterTopologyRead(
        previous,
        { _tag: "Failure", cause: new Error("IPC unavailable") },
        10_000,
      ),
    ).toEqual(new Map([["valid-secondary", valid]]));
  });

  it("treats a successful empty topology as authoritative removal", () => {
    const previous = new Map([
      [
        "secondary",
        {
          expiresAtEpochMs: 20_000,
          signature: "secondary",
          registration,
          refreshAtEpochMs: 15_000,
        },
      ],
    ]);

    expect(
      secondaryRegistrationsToRetainAfterTopologyRead(
        previous,
        { _tag: "Success", bootstraps: [] },
        10_000,
      ),
    ).toEqual(new Map());
  });
});

describe("rejected desktop-local bootstrap tokens", () => {
  it("retries at once when the token or endpoint changes", () => {
    const rejected = nextRejectedSecondaryBootstrap(undefined, "http://a|ws://a|old-token", 0);

    expect(isRejectedSecondaryBootstrap(rejected, "http://a|ws://a|new-token", 1)).toBe(false);
    expect(isRejectedSecondaryBootstrap(rejected, "http://b|ws://b|old-token", 1)).toBe(false);
    expect(isRejectedSecondaryBootstrap(undefined, "http://a|ws://a|old-token", 1)).toBe(false);
    expect(nextRejectedSecondaryBootstrap(rejected, "http://a|ws://a|new-token", 1).delayMs).toBe(
      60_000,
    );
  });

  // regression: #16273 a rejected desktop-local credential was retried every poll
  it("treats only authentication rejections as a dead credential", () => {
    expect(
      isRejectedBootstrapCredentialError(
        new ConnectionBlockedError({ reason: "authentication", detail: "invalid" }),
      ),
    ).toBe(true);
    expect(
      isRejectedBootstrapCredentialError(
        new ConnectionTransientError({ reason: "endpoint-unavailable", detail: "booting" }),
      ),
    ).toBe(false);
  });
});

describe("desktop-local bearer cache across token changes", () => {
  it("keeps a live bearer when only the bootstrap token rotates", () => {
    const cached = {
      signature: "http://a|ws://a",
      registration: {} as never,
      expiresAtEpochMs: 20_000,
      refreshAtEpochMs: 15_000,
    };

    expect(canReuseCachedPlatformRegistration(cached, "http://a|ws://a", 10_000)).toBe(true);
    expect(
      canRetainCachedPlatformRegistrationAfterRefreshFailure(cached, "http://a|ws://a", 16_000),
    ).toBe(true);
    expect(canReuseCachedPlatformRegistration(cached, "http://b|ws://b", 10_000)).toBe(false);
  });
});

describe("primary topology cache", () => {
  const registration = {} as never;
  const cached = {
    signature: "primary|http://127.0.0.1:3773/|ws://127.0.0.1:3773/",
    registration,
  };
  const previous = new Map([[PRIMARY_LOCAL_ENVIRONMENT_ID, cached]]);

  it("retains the cached primary after a transient topology read failure", () => {
    expect(
      primaryRegistrationToRetainAfterTopologyRead(previous, {
        _tag: "Failure",
        cause: new Error("IPC unavailable"),
      }),
    ).toBe(cached);
  });
});

describe("connection wakeups and primary WS auth", () => {
  it.effect(
    "emits application-active-long on native resume and long hide, coalesces duplicates, and wakes on bootstrap change",
    () =>
      Effect.gen(function* () {
        let nowMs = 10_000;
        let visibilityState: DocumentVisibilityState = "visible";
        const visibilityListeners = new Set<() => void>();
        const focusListeners = new Set<() => void>();
        const resumeListeners = new Set<(reason: "suspend" | "power") => void>();
        const bootstrapListeners = new Set<() => void>();
        const subscribed = yield* Deferred.make<void>();
        const received = yield* Queue.unbounded<Wakeups.ConnectionWakeup>();
        let invalidations = 0;

        const stream = createConnectionWakeupsStream({
          now: () => nowMs,
          monotonicNow: () => nowMs,
          resolveDocument: () => ({
            get visibilityState() {
              return visibilityState;
            },
            addEventListener: (_type, listener) => visibilityListeners.add(listener),
            removeEventListener: (_type, listener) => visibilityListeners.delete(listener),
          }),
          resolveWindow: () => ({
            addEventListener: (_type, listener) => focusListeners.add(listener),
            removeEventListener: (_type, listener) => focusListeners.delete(listener),
          }),
          resolveBridge: () => ({
            onNativeResume: (listener) => {
              resumeListeners.add(listener);
              return () => resumeListeners.delete(listener);
            },
            onLocalEnvironmentBootstrapsChanged: (listener) => {
              bootstrapListeners.add(listener);
              Deferred.doneUnsafe(subscribed, Exit.void);
              return () => bootstrapListeners.delete(listener);
            },
          }),
          networkChanges: Stream.empty,
          onInvalidateDesktopPrimaryBearerToken: () => {
            invalidations += 1;
          },
        });

        const fiber = yield* Stream.runForEach(stream, (reason) =>
          Queue.offer(received, reason),
        ).pipe(Effect.forkScoped);
        yield* Deferred.await(subscribed);
        expect(resumeListeners.size).toBe(1);
        expect(bootstrapListeners.size).toBe(1);
        expect(visibilityListeners.size).toBe(1);

        // Native suspend resume followed immediately by visibilitychange("visible") emits once.
        visibilityState = "hidden";
        for (const l of visibilityListeners) l();
        nowMs += 60_000;
        for (const l of resumeListeners) l("suspend");
        nowMs += 20;
        visibilityState = "visible";
        for (const l of visibilityListeners) l();
        expect(yield* Queue.take(received)).toBe("application-active-long");
        expect(invalidations).toBe(1);

        // Short hide followed by visible emits application-active, then native resume upgrades it.
        nowMs += 5_000;
        visibilityState = "hidden";
        for (const l of visibilityListeners) l();
        nowMs += 2_000;
        visibilityState = "visible";
        for (const l of visibilityListeners) l();
        nowMs += 20;
        for (const l of resumeListeners) l("power");
        expect(yield* Queue.take(received)).toBe("application-active");
        expect(yield* Queue.take(received)).toBe("application-active-long");
        expect(invalidations).toBe(2);

        // Long hide emits application-active-long and coalesces a trailing native resume.
        nowMs += 5_000;
        visibilityState = "hidden";
        for (const l of visibilityListeners) l();
        nowMs += Wakeups.LONG_RESUME_HIDDEN_THRESHOLD_MS;
        visibilityState = "visible";
        for (const l of visibilityListeners) l();
        nowMs += 50;
        for (const l of resumeListeners) l("suspend");
        expect(yield* Queue.take(received)).toBe("application-active-long");

        // Bootstrap topology change invalidates token and emits credentials-changed (proving no duplicate long resume queued ahead of it).
        for (const l of bootstrapListeners) l();
        expect(yield* Queue.take(received)).toBe("credentials-changed");

        yield* Fiber.interrupt(fiber);
        expect(resumeListeners.size).toBe(0);
        expect(bootstrapListeners.size).toBe(0);
        expect(visibilityListeners.size).toBe(0);
        expect(focusListeners.size).toBe(0);
      }),
  );

  it.effect(
    "refreshes desktop primary WS bearer token on each attempt and treats empty tokens as transient",
    () =>
      Effect.gen(function* () {
        let token = "";
        vi.stubGlobal("window", {
          location: new URL("http://localhost/"),
          desktopBridge: {
            getClientPlatform: () => "win32",
            getLocalEnvironmentEnabled: () => true,
            getLocalEnvironmentBootstraps: () => [],
            getLocalEnvironmentBearerToken: async () => token,
          } as unknown as DesktopBridge,
        });
        const auth = yield* ClientCapabilities.PrimaryEnvironmentAuth.pipe(Effect.provide(layer));

        const emptyError = yield* auth.bearerToken.pipe(Effect.flip);
        expect(emptyError).toBeInstanceOf(ConnectionTransientError);

        token = "token-v1";
        expect(yield* auth.bearerToken).toEqual(Option.some("token-v1"));

        token = "token-v2";
        expect(yield* auth.bearerToken).toEqual(Option.some("token-v2"));
      }),
  );
});

describe("foreground classification", () => {
  it("recognizes sleep jumps, BFCache restores and separate fast visibility cycles", () => {
    const win = new EventTarget();
    const doc = Object.assign(new EventTarget(), {
      visibilityState: "visible" as DocumentVisibilityState,
    });
    const seen: string[] = [];
    let wall = 10_000;
    let mono = 500;
    const stop = observeForeground((edge) => seen.push(edge), {
      resolveWindow: () => win,
      resolveDocument: () => doc,
      now: () => wall,
      monotonicNow: () => mono,
    });
    const visibility = (state: DocumentVisibilityState) => {
      doc.visibilityState = state;
      doc.dispatchEvent(new Event("visibilitychange"));
    };
    const pageShow = (persisted: boolean) =>
      win.dispatchEvent(Object.assign(new Event("pageshow"), { persisted }));

    visibility("hidden");
    wall += 15_001;
    mono += 1;
    visibility("visible");
    visibility("hidden");
    wall += 15_002;
    mono += 1;
    visibility("visible");
    pageShow(true);
    visibility("hidden");
    visibility("visible");
    pageShow(false);
    pageShow(true);
    expect(seen).toEqual([
      "hidden",
      "application-active",
      "hidden",
      "application-active-long",
      "hidden",
      "application-active",
      "application-active-long",
    ]);
    wall += 20_000;
    win.dispatchEvent(new Event("focus"));
    expect(seen).toHaveLength(8);
    expect(seen.at(-1)).toBe("application-active-long");
    stop();
    visibility("hidden");
    pageShow(true);
    expect(seen).toHaveLength(8);
  });
});

it.effect("does not give replacement credentials to the retired loopback endpoint", () =>
  Effect.gen(function* () {
    let port = 5173;
    const getLocalEnvironmentBearerToken = vi.fn(async () => {
      port = 5174;
      return "new-port-token";
    });
    vi.stubGlobal("window", {
      location: new URL("http://127.0.0.1:5173/"),
      desktopBridge: {
        getClientPlatform: () => "win32",
        getLocalEnvironmentEnabled: () => true,
        getLocalEnvironmentBootstraps: () => [
          {
            id: PRIMARY_LOCAL_ENVIRONMENT_ID,
            label: "Local",
            httpBaseUrl: "http://127.0.0.1:" + port,
            wsBaseUrl: "ws://127.0.0.1:" + port,
          },
        ],
        getLocalEnvironmentBearerToken,
      },
    });
    const auth = yield* ClientCapabilities.PrimaryEnvironmentAuth.pipe(Effect.provide(layer));
    const target = new PrimaryConnectionTarget({
      environmentId: EnvironmentId.make("primary"),
      label: "Local",
      httpBaseUrl: "http://127.0.0.1:5173",
      wsBaseUrl: "ws://127.0.0.1:5173",
    });
    if (!auth.bearerTokenFor) return yield* Effect.die("missing desktop target validation");
    expect(yield* Effect.flip(auth.bearerTokenFor(target))).toBeInstanceOf(
      ConnectionTransientError,
    );
    expect(yield* Effect.flip(auth.bearerTokenFor(target, "old-token"))).toBeInstanceOf(
      ConnectionTransientError,
    );
    expect(getLocalEnvironmentBearerToken).toHaveBeenCalledTimes(1);
  }),
);
