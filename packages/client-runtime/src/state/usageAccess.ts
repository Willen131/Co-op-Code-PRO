import {
  AuthDiagnosticsReadScope,
  AuthOrchestrationReadScope,
  sessionGrantsScope,
  type SessionGrantInput,
} from "@coop-code/contracts";

import type { EnvironmentConnectionPhase } from "../connection/presentation.ts";
import { mFallback, msg } from "gt-i18n";
import type { MFunctionType } from "gt-i18n/types";

type UsageSession = SessionGrantInput & { readonly mobileAccess?: boolean | undefined };

export function sessionCanReadUsage(session: UsageSession | null) {
  return (
    session !== null &&
    (sessionGrantsScope(session, AuthDiagnosticsReadScope) ||
      (session.mobileAccess === true && sessionGrantsScope(session, AuthOrchestrationReadScope)))
  );
}

export function resolveUsageAccess(
  input: {
    readonly connectionPhase: EnvironmentConnectionPhase;
    readonly session: UsageSession | null;
    readonly hasSessionError: boolean;
  },
  resolve: MFunctionType = mFallback,
) {
  if (input.hasSessionError) {
    return {
      canReadUsage: false,
      isPending: false,
      error: resolve(msg("Could not check this connection's access to diagnostics and usage.")),
    };
  }
  if (input.session === null) {
    // An unprepared offline connection cannot finish its session check. Keep
    // it out of pending totals until the connection starts another attempt.
    const isPending =
      input.connectionPhase === "connected" ||
      input.connectionPhase === "connecting" ||
      input.connectionPhase === "reconnecting";
    return {
      canReadUsage: false,
      isPending,
      error: isPending ? null : resolve(msg("This environment is not connected.")),
    };
  }
  const canReadUsage = sessionCanReadUsage(input.session);
  return {
    canReadUsage,
    isPending: false,
    error: canReadUsage
      ? null
      : resolve(msg("This connection does not have access to diagnostics and usage.")),
  };
}
