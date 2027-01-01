import {
  AuthFilesystemReadScope,
  AuthFilesystemWriteScope,
  AuthOrchestrationReadScope,
  type AuthSessionState,
} from "@coop-code/contracts";
import { AsyncResult } from "effect/reactivity";
import { expect, it } from "vite-plus/test";
import { sessionHasScope } from "./session";

it.each([true, false])("guards host file controls for mobileAccess=%s", (mobileAccess) => {
  const session = AsyncResult.success<AuthSessionState>({
    authenticated: true,
    mobileAccess,
    auth: {
      policy: "remote-reachable",
      bootstrapMethods: [],
      sessionMethods: [],
      sessionCookieName: "test",
    },
    permissions: [AuthFilesystemReadScope, AuthFilesystemWriteScope, AuthOrchestrationReadScope],
  });
  expect(sessionHasScope(session, AuthFilesystemReadScope)).toBe(!mobileAccess);
  expect(sessionHasScope(session, AuthFilesystemWriteScope)).toBe(!mobileAccess);
  expect(sessionHasScope(session, AuthOrchestrationReadScope)).toBe(true);
});
