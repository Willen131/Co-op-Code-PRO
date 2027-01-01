import * as Context from "effect/Context";
import * as Layer from "effect/Layer";
import type * as Stream from "effect/Stream";

export type ConnectionWakeup =
  | "application-active"
  | "application-active-probe"
  | "application-active-long"
  | "application-focused"
  | "credentials-changed"
  | "network-changed";

export const LONG_RESUME_HIDDEN_THRESHOLD_MS = 30_000;

export function isLongResumeWakeup(reason: ConnectionWakeup): boolean {
  return reason === "application-active-long";
}

export function classifyApplicationActiveWakeup(
  hiddenDurationMs: number | undefined,
): "application-active" | "application-active-long" {
  return hiddenDurationMs !== undefined && hiddenDurationMs >= LONG_RESUME_HIDDEN_THRESHOLD_MS
    ? "application-active-long"
    : "application-active";
}

export function nativeResumeWakeup(_reason: "suspend" | "power"): "application-active-long" {
  return "application-active-long";
}

function isApplicationActiveWakeup(reason: ConnectionWakeup): boolean {
  return (
    reason === "application-active" ||
    reason === "application-active-probe" ||
    reason === "application-active-long"
  );
}

export function resetsRetryBackoff(reason: ConnectionWakeup): boolean {
  return isApplicationActiveWakeup(reason) || reason === "network-changed";
}

export function shouldResubscribeAfterWakeup(reason: ConnectionWakeup): boolean {
  return isApplicationActiveWakeup(reason);
}

// A brief app switch (the mobile probe) does not justify listing the whole account again.

// Focus fires on every window switch; any wakeup would arm a running probe's silent-socket check.
export function reachesConnectionSupervisor(reason: ConnectionWakeup): boolean {
  return reason !== "application-focused";
}

export class ConnectionWakeups extends Context.Service<
  ConnectionWakeups,
  {
    readonly changes: Stream.Stream<ConnectionWakeup>;
  }
>()("@coop-code/client-runtime/connection/wakeups/ConnectionWakeups") {}

const make = (service: ConnectionWakeups["Service"]) => ConnectionWakeups.of(service);

export const layer = (service: ConnectionWakeups["Service"]) =>
  Layer.succeed(ConnectionWakeups, make(service));
