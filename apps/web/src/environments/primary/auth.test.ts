import {
  EnvironmentAuthInvalidError,
  PRIMARY_LOCAL_ENVIRONMENT_ID,
  type DesktopBridge,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";

import { installEnvironmentHttpTest } from "../../../test/environmentHttpTest";
import { __setPrimaryHttpRunnerForTests } from "../../lib/runtime";
import { __resetServerAuthBootstrapForTests, resolveInitialServerAuthGateState } from "./auth";

const DESKTOP_AUTH = {
  policy: "desktop-managed-local",
  bootstrapMethods: ["desktop-bootstrap"],
  sessionMethods: ["browser-session-cookie"],
  sessionCookieName: "coop_session",
} as const;

const SESSION_EXPIRES_AT = DateTime.makeUnsafe("2026-04-05T00:00:00.000Z");

describe("primary desktop bootstrap retry", () => {
  let disposeHttpTest: (() => Promise<void>) | undefined;

  afterEach(async () => {
    await disposeHttpTest?.();
    disposeHttpTest = undefined;
    __resetServerAuthBootstrapForTests();
    __setPrimaryHttpRunnerForTests();
    vi.unstubAllGlobals();
  });

  it("refreshes the desktop bootstrap token once when the sync snapshot credential is rejected", async () => {
    let authenticated = false;
    const testApi = await installEnvironmentHttpTest({
      session: () =>
        Effect.succeed(
          authenticated
            ? {
                authenticated: true,
                auth: DESKTOP_AUTH,
                sessionMethod: "browser-session-cookie",
                expiresAt: SESSION_EXPIRES_AT,
              }
            : { authenticated: false, auth: DESKTOP_AUTH },
        ),
      browserSession: ({ credential }) => {
        if (credential !== "fresh-bootstrap-token") {
          return Effect.fail(
            new EnvironmentAuthInvalidError({
              code: "auth_invalid",
              reason: "invalid_credential",
              traceId: "trace-stale-desktop-bootstrap",
            }),
          );
        }
        authenticated = true;
        return Effect.succeed({
          authenticated: true,
          scopes: ["orchestration:read", "access:write"],
          sessionMethod: "browser-session-cookie",
          expiresAt: SESSION_EXPIRES_AT,
        });
      },
    });
    disposeHttpTest = testApi.dispose;

    vi.stubGlobal("document", { title: "Co-op Code" });
    vi.stubGlobal("window", {
      location: new URL("http://localhost/"),
      history: { state: null, replaceState: vi.fn() },
      desktopBridge: {
        getLocalEnvironmentBootstraps: () => [
          {
            id: PRIMARY_LOCAL_ENVIRONMENT_ID,
            label: "Local",
            httpBaseUrl: "http://127.0.0.1:3773",
            wsBaseUrl: "ws://127.0.0.1:3773",
            bootstrapToken: "stale-bootstrap-token",
          },
        ],
        readLocalEnvironmentBootstraps: async () => [
          {
            id: PRIMARY_LOCAL_ENVIRONMENT_ID,
            label: "Local",
            httpBaseUrl: "http://127.0.0.1:3773",
            wsBaseUrl: "ws://127.0.0.1:3773",
            bootstrapToken: "fresh-bootstrap-token",
          },
        ],
      } as unknown as DesktopBridge,
    });

    await expect(resolveInitialServerAuthGateState()).resolves.toEqual({ status: "authenticated" });
    expect(testApi.calls.browserSession).toEqual([
      { credential: "stale-bootstrap-token" },
      { credential: "fresh-bootstrap-token" },
    ]);
  });
});
