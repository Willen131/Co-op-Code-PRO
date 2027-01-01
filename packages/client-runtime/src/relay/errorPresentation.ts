import type { DpopFailureReason } from "@coop-code/contracts";
import { type RelayProtectedError } from "@coop-code/contracts/relay";
import { mFallback, msg } from "gt-i18n";
import type { MFunctionType } from "gt-i18n/types";

import { type MarkedText, resolveMarkedText } from "../errors/translatable.ts";

export const DPOP_CLOCK_HINT = msg(
  "Hint: Check that automatic date and time is enabled on both devices, then try again.",
);

/** Older servers omit the DPoP category, but newer servers can also omit it for
 * a credential failure that happens after proof verification. */
export const DPOP_UNKNOWN_HINT = msg(
  "Hint: Try again. If it still fails, clock skew may be the cause; check that automatic date and time is enabled on both devices.",
);

export const DPOP_RETRY_HINT = msg("Hint: Try again. If the problem continues, copy the trace ID.");

function dpopFailureHint(reason: DpopFailureReason | undefined): string {
  if (reason === "time_window") return DPOP_CLOCK_HINT;
  if (reason === undefined) return DPOP_UNKNOWN_HINT;
  return DPOP_RETRY_HINT;
}

export function dpopFailureText(
  message: string,
  reason: DpopFailureReason | undefined,
): MarkedText {
  return [message, dpopFailureHint(reason)];
}

/** The relay's refusal as marked sentences, for errors that carry `i18nMessage`. */
export function relayProtectedErrorText(error: RelayProtectedError): MarkedText {
  switch (error._tag) {
    case "RelayAuthInvalidError":
      switch (error.reason) {
        case "missing_bearer":
        case "invalid_bearer":
          return [msg("Relay rejected the cloud session token.")];
        case "invalid_dpop":
          return dpopFailureText(msg("Relay rejected the DPoP proof."), error.dpopFailureReason);
        case "not_authorized":
          return [msg("Relay rejected the authenticated request.")];
      }
    default:
      return [msg("Offline")];
  }
}

export function relayProtectedErrorMessage(
  error: RelayProtectedError,
  resolve: MFunctionType = mFallback,
): string {
  return resolveMarkedText(relayProtectedErrorText(error), resolve);
}

// The relay cuts off a request it cannot finish in time with a 504 that no
// endpoint declares, so the client sees only the status.
const RELAY_GATEWAY_TIMEOUT_MESSAGE = msg(
  "Relay timed out before it finished the request (HTTP 504). Try again in a few minutes. If it keeps failing, copy the trace ID when you report it.",
);

export function relayRequestFailureText(error: {
  readonly relayError?: RelayProtectedError | undefined;
  readonly status?: number | undefined;
}): MarkedText | null {
  if (error.relayError) return relayProtectedErrorText(error.relayError);
  if (error.status === 504) return [RELAY_GATEWAY_TIMEOUT_MESSAGE];
  if (error.status !== undefined)
    return [msg("Relay returned an unexpected HTTP {status}.", { status: error.status })];
  return null;
}
