import { deadlineAfter } from "@coop-code/client-runtime/clock";
import type { EnvironmentId } from "@coop-code/contracts";
import { useEffect, useState } from "react";

import { observeForeground } from "../connection/foreground";
import { useDeadlinePassed } from "./useDeadline";

const DISCONNECT_DELAY_MS = 20_000;
const FOREGROUND_GRACE_MS = 3_000;

function hidden() {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

export function useEnvironmentDisconnectDelay(unavailableEnvironmentId: EnvironmentId | null) {
  return useEnvironmentStateHeldFor(unavailableEnvironmentId, DISCONNECT_DELAY_MS);
}

function countdown(environmentId: EnvironmentId | null, delayMs: number) {
  return {
    environmentId,
    delayMs,
    deadline: environmentId === null || hidden() ? null : deadlineAfter(delayMs),
    remaining: delayMs,
  };
}

/** Hidden time never expires a warning or reveals a destructive disconnect action. */
export function useEnvironmentStateHeldFor(environmentId: EnvironmentId | null, delayMs: number) {
  const [held, setHeld] = useState(() => countdown(environmentId, delayMs));
  const changed = held.environmentId !== environmentId || held.delayMs !== delayMs;
  if (changed) setHeld(countdown(environmentId, delayMs));
  const elapsed = useDeadlinePassed(held.deadline);
  useEffect(() => {
    if (environmentId === null) return;
    return observeForeground((change) => {
      if (change === "application-focused") return;
      const now = Date.now();
      const paused = change === "hidden" || hidden();
      setHeld((current) => {
        if (current.environmentId !== environmentId || current.delayMs !== delayMs) return current;
        const remaining =
          change === "application-active-long"
            ? delayMs
            : current.deadline === null
              ? current.remaining
              : Math.max(0, current.deadline - now);
        return { ...current, deadline: paused ? null : now + remaining, remaining };
      });
    });
  }, [delayMs, environmentId]);
  return !changed && environmentId !== null && (elapsed || held.remaining === 0);
}

/** A failure may arrive in the first foreground frame, before reconnecting is published. */
export function useForegroundRecoveryGrace() {
  const [deadline, setDeadline] = useState<number | null>(null);
  useEffect(
    () =>
      observeForeground((change) => {
        if (change === "hidden") setDeadline(null);
        if (
          change === "application-active-long" ||
          (change === "application-active" && window.desktopBridge !== undefined)
        ) {
          setDeadline(deadlineAfter(FOREGROUND_GRACE_MS));
        }
      }),
    [],
  );
  const elapsed = useDeadlinePassed(deadline);
  return deadline !== null && !elapsed;
}
