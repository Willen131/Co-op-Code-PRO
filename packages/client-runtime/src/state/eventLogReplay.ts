export type ReplaySynchronizedReason =
  | "event-log-mismatch"
  | "unverified-event-log"
  | "sequence-rollback"
  | "tainted-cache";

export type ReplaySynchronizedDecision =
  | {
      readonly kind: "synchronized";
      readonly sequence: number;
      readonly eventLogId: string | undefined;
    }
  | {
      readonly kind: "diverged";
      readonly reason: ReplaySynchronizedReason;
    };

export function normalizeEventLogId(value: string | undefined): string | undefined {
  if (value === undefined) return undefined;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

export function isEventLogDiverged(
  heldEventLogId: string | undefined,
  incomingEventLogId: string | undefined,
): boolean {
  const held = normalizeEventLogId(heldEventLogId);
  const incoming = normalizeEventLogId(incomingEventLogId);
  return held !== undefined && incoming !== undefined && held !== incoming;
}

export function reconcileReplaySynchronized(input: {
  readonly currentSequence: number;
  readonly currentEventLogId: string | undefined;
  readonly syncSequence: number | undefined;
  readonly syncEventLogId: string | undefined;
  readonly resumed: boolean;
  readonly receivedSnapshot: boolean;
  readonly allowTaintedLive?: boolean;
  readonly tainted: boolean;
}): ReplaySynchronizedDecision {
  const currentId = normalizeEventLogId(input.currentEventLogId);
  const syncId = normalizeEventLogId(input.syncEventLogId);

  if (isEventLogDiverged(currentId, syncId)) {
    return { kind: "diverged", reason: "event-log-mismatch" };
  }
  if (currentId === undefined && syncId !== undefined && input.resumed && !input.receivedSnapshot) {
    return { kind: "diverged", reason: "unverified-event-log" };
  }
  if (input.syncSequence !== undefined && input.syncSequence < input.currentSequence) {
    return { kind: "diverged", reason: "sequence-rollback" };
  }
  if (input.tainted && !input.receivedSnapshot && input.allowTaintedLive !== true) {
    return { kind: "diverged", reason: "tainted-cache" };
  }

  return {
    kind: "synchronized",
    sequence:
      input.syncSequence !== undefined
        ? Math.max(input.currentSequence, input.syncSequence)
        : input.currentSequence,
    eventLogId: syncId ?? currentId,
  };
}

export function buildResumeCursor(input: {
  readonly canResume: boolean;
  readonly tainted: boolean;
  readonly sequence: number;
  readonly eventLogId: string | undefined;
}): { readonly afterSequence: number; readonly eventLogId?: string } | undefined {
  if (!input.canResume || input.tainted) return undefined;
  const eventLogId = normalizeEventLogId(input.eventLogId);
  return {
    afterSequence: input.sequence,
    ...(eventLogId !== undefined ? { eventLogId } : {}),
  };
}

export function buildHttpShellResumeQuery(input: {
  readonly canResume: boolean;
  readonly tainted: boolean;
  readonly sequence: number;
  readonly eventLogId: string | undefined;
}): { readonly resumeFrom: number; readonly eventLogId?: string } | undefined {
  if (!input.canResume || input.tainted) return undefined;
  const eventLogId = normalizeEventLogId(input.eventLogId);
  return {
    resumeFrom: input.sequence,
    ...(eventLogId !== undefined ? { eventLogId } : {}),
  };
}

export function isKnownShellStreamEventKind(kind: string): boolean {
  return (
    kind === "project.updated" ||
    kind === "project.removed" ||
    kind === "thread.updated" ||
    kind === "thread.removed"
  );
}
