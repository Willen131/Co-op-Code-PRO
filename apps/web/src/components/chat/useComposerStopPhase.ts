import { useEffect, useImperativeHandle, useRef, useState, type Ref } from "react";

const STOP_PENDING_MAX_MS = 10_000;
// The action that takes Stop's place ignores clicks this long, so repeat Stop clicks can't resume.
const STOP_LANDED_CLICK_GUARD_MS = 500;

export type StopPhase = "pending" | "timedOut" | "landed" | null;

/** Lets the stop shortcut go through the same pending Stop state as a click. */
export interface ComposerStopHandle {
  requestStop: () => void;
}

interface StopPhaseState {
  readonly threadKey: string | null;
  readonly runId: string | null;
  readonly phase: StopPhase;
  readonly clicked: boolean;
  readonly attempt: number;
}

function isPromiseLike(value: unknown): value is PromiseLike<unknown> {
  return (
    (typeof value === "object" || typeof value === "function") &&
    value !== null &&
    "then" in value &&
    typeof value.then === "function"
  );
}

function isFailedInterruptOutcome(value: unknown): boolean {
  return typeof value === "object" && value !== null && "_tag" in value && value._tag === "Failure";
}

export function useStopPhase(input: {
  threadKey?: string | null;
  runId: string | null;
  canInterrupt: boolean;
  canOperateThread: boolean;
  isEnvironmentUnavailable: boolean;
  isRunning: boolean;
  onInterrupt?: () => unknown;
  stopRef?: Ref<ComposerStopHandle | null> | undefined;
}) {
  const {
    threadKey = null,
    runId,
    canInterrupt,
    canOperateThread,
    isEnvironmentUnavailable,
    isRunning,
    onInterrupt: boundInterrupt,
    stopRef,
  } = input;
  const [state, setState] = useState<StopPhaseState>({
    threadKey,
    runId,
    phase: null,
    clicked: false,
    attempt: 0,
  });
  const attemptRef = useRef(0);

  let current = state;
  if (current.threadKey !== threadKey) {
    current = { threadKey, runId, phase: null, clicked: false, attempt: current.attempt + 1 };
    setState(current);
  } else if (runId !== null && current.runId !== runId) {
    current = { ...current, runId, phase: null, clicked: false, attempt: current.attempt + 1 };
    setState(current);
  } else if (isEnvironmentUnavailable) {
    if (current.phase !== null) {
      current = { ...current, phase: null, clicked: false };
      setState(current);
    }
  } else if (canOperateThread) {
    // Losing permission also clears canInterrupt; it does not acknowledge the stop.
    if ((current.phase === "pending" || current.phase === "timedOut") && !canInterrupt) {
      // Only a clicked Stop needs the landed guard; a shortcut leaves no pointer over the swapped-in action.
      current = { ...current, phase: current.clicked ? "landed" : null, clicked: false };
      setState(current);
    } else if (current.phase === "landed" && canInterrupt) {
      current = { ...current, phase: null, clicked: false };
      setState(current);
    }
  } else if (!isRunning && !canInterrupt && current.phase !== null) {
    current = { ...current, phase: null, clicked: false };
    setState(current);
  }

  useEffect(() => {
    if (current.phase === "pending") {
      const timeout = setTimeout(() => {
        setState((prev) =>
          prev.threadKey === current.threadKey &&
          prev.attempt === current.attempt &&
          prev.phase === "pending"
            ? { ...prev, phase: "timedOut" }
            : prev,
        );
      }, STOP_PENDING_MAX_MS);
      return () => clearTimeout(timeout);
    }
    if (current.phase === "landed") {
      const timeout = setTimeout(() => {
        setState((prev) =>
          prev.threadKey === current.threadKey &&
          prev.attempt === current.attempt &&
          prev.phase === "landed"
            ? { ...prev, phase: null }
            : prev,
        );
      }, STOP_LANDED_CLICK_GUARD_MS);
      return () => clearTimeout(timeout);
    }
  }, [current.attempt, current.phase, current.threadKey]);

  const triggerStop = (onInterrupt: () => unknown, clicked = true) => {
    if (!canOperateThread || current.phase === "pending") return;
    const attempt = ++attemptRef.current;
    const targetThreadKey = threadKey;
    const resetIfCurrent = () => {
      if (attemptRef.current !== attempt) return;
      setState((prev) =>
        prev.threadKey === targetThreadKey && prev.phase === "pending"
          ? { ...prev, phase: null, clicked: false }
          : prev,
      );
    };
    if (!isEnvironmentUnavailable) {
      setState((prev) => ({
        threadKey: targetThreadKey,
        runId: runId ?? prev.runId,
        phase: "pending",
        clicked,
        attempt,
      }));
    }
    try {
      const outcome = onInterrupt();
      if (isPromiseLike(outcome)) {
        void Promise.resolve(outcome).then(
          (settled) => {
            if (isFailedInterruptOutcome(settled)) resetIfCurrent();
          },
          () => resetIfCurrent(),
        );
      } else if (isFailedInterruptOutcome(outcome)) {
        resetIfCurrent();
      }
    } catch {
      resetIfCurrent();
    }
  };

  useImperativeHandle(stopRef, () => ({
    requestStop: () => {
      if (boundInterrupt) triggerStop(boundInterrupt, false);
    },
  }));

  return [current.phase, triggerStop] as const;
}
