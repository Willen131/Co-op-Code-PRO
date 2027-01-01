import type {
  EnvironmentId,
  TerminalActivity,
  TerminalAttachStreamEvent,
  TerminalMetadataStreamEvent,
  TerminalSessionSnapshot,
  TerminalSummary,
  ThreadId,
} from "@coop-code/contracts";
import { DEFAULT_MAX_TERMINAL_BUFFER_BYTES } from "@coop-code/contracts";
import {
  appendOutput,
  clearOutput,
  EMPTY_TERMINAL_OUTPUT_STATE,
  resetOutput,
  type TerminalOutputState,
} from "./terminalOutput.ts";

export {
  INITIAL_TERMINAL_OUTPUT_CURSOR,
  readTerminalOutputUpdate,
  terminalOutputText,
  type TerminalOutputCursor,
  type TerminalOutputState,
  type TerminalOutputUpdate,
} from "./terminalOutput.ts";
export { DEFAULT_MAX_TERMINAL_BUFFER_BYTES } from "@coop-code/contracts";

/** The PTY grid every renderer of a shared terminal draws. */
export interface TerminalGrid {
  readonly cols: number;
  readonly rows: number;
}

const TERMINAL_ACTIVITY_PRIORITY: Readonly<Record<TerminalActivity, number>> = Object.freeze({
  approval: 6,
  authentication: 5,
  input: 4,
  failed: 3,
  running: 2,
  completed: 1,
});

export function compareTerminalActivityPriority(
  left: TerminalActivity,
  right: TerminalActivity,
): number {
  return TERMINAL_ACTIVITY_PRIORITY[right] - TERMINAL_ACTIVITY_PRIORITY[left];
}

export function isDismissibleTerminalActivity(
  activity: TerminalActivity | null,
): activity is Extract<TerminalActivity, "completed" | "failed"> {
  return activity === "completed" || activity === "failed";
}

export interface TerminalSessionState {
  readonly summary: TerminalSummary | null;
  readonly output: TerminalOutputState;
  /** Null when the server predates shared terminal geometry. */
  readonly grid: TerminalGrid | null;
  readonly status: TerminalSessionSnapshot["status"] | "closed";
  readonly activity: TerminalActivity | null;
  readonly activityRevision?: string | undefined;
  readonly error: string | null;
  readonly hasRunningSubprocess: boolean;
  readonly updatedAt: string | null;
  readonly version: number;
  readonly lifecycleVersion: number;
}

export interface TerminalBufferState {
  readonly output: TerminalOutputState;
  readonly grid: TerminalGrid | null;
  readonly status: TerminalSessionSnapshot["status"] | "closed";
  readonly activity: TerminalActivity | null;
  readonly activityRevision?: string | undefined;
  readonly error: string | null;
  readonly updatedAt: string | null;
  readonly version: number;
  readonly lifecycleVersion: number;
}

export function resolveEffectiveTerminalActivity(
  state: Pick<TerminalSessionState, "activity" | "hasRunningSubprocess" | "status">,
): TerminalActivity | null {
  if (state.status === "closed") return null;
  if (state.status === "exited" || state.status === "error") {
    return isDismissibleTerminalActivity(state.activity) ? state.activity : null;
  }
  if (state.activity !== null) return state.activity;
  return state.hasRunningSubprocess ? "running" : null;
}

export interface KnownTerminalSessionTarget {
  readonly environmentId: EnvironmentId;
  readonly threadId: ThreadId;
  readonly terminalId: string;
}

export interface KnownTerminalSession {
  readonly target: KnownTerminalSessionTarget;
  readonly state: TerminalSessionState;
}

export function selectRunningSubprocessTerminalIds(
  sessions: ReadonlyArray<KnownTerminalSession>,
): ReadonlyArray<string> {
  return sessions
    .filter((session) => session.state.hasRunningSubprocess)
    .map((session) => session.target.terminalId);
}

export const EMPTY_TERMINAL_BUFFER_STATE = Object.freeze<TerminalBufferState>({
  output: EMPTY_TERMINAL_OUTPUT_STATE,
  grid: null,
  status: "closed",
  activity: null,
  error: null,
  updatedAt: null,
  version: 0,
  lifecycleVersion: 0,
});

export const EMPTY_TERMINAL_SESSION_STATE = Object.freeze<TerminalSessionState>({
  summary: null,
  output: EMPTY_TERMINAL_OUTPUT_STATE,
  grid: null,
  status: "closed",
  activity: null,
  error: null,
  hasRunningSubprocess: false,
  updatedAt: null,
  version: 0,
  lifecycleVersion: 0,
});

let terminalAttachGeneration = 0;

/** A reinstalled attach stream must not reuse an old renderer's output cursor. */
export function nextTerminalAttachSeedState(): TerminalBufferState {
  return {
    ...EMPTY_TERMINAL_BUFFER_STATE,
    output: {
      ...EMPTY_TERMINAL_OUTPUT_STATE,
      generation: ++terminalAttachGeneration,
    },
  };
}

function terminalBufferStateFromSnapshot(
  snapshot: TerminalSessionSnapshot,
  maxBufferBytes: number,
  current: TerminalBufferState = EMPTY_TERMINAL_BUFFER_STATE,
): TerminalBufferState {
  return {
    output: resetOutput(current.output, snapshot.history, maxBufferBytes),
    grid: nextGrid(current.grid, snapshot),
    status: snapshot.status,
    activity: snapshot.activity ?? null,
    activityRevision: snapshot.activityRevision,
    error: snapshot.error ?? null,
    updatedAt: snapshot.updatedAt,
    version: current.version + 1,
    lifecycleVersion: current.lifecycleVersion,
  };
}

function nextGrid(
  current: TerminalGrid | null,
  source: { readonly cols?: number | undefined; readonly rows?: number | undefined },
): TerminalGrid | null {
  if (source.cols === undefined || source.rows === undefined) return current;
  return current?.cols === source.cols && current.rows === source.rows
    ? current
    : { cols: source.cols, rows: source.rows };
}

function latestTimestamp(left: string | null, right: string | null): string | null {
  if (left === null) return right;
  if (right === null) return left;
  return Date.parse(left) >= Date.parse(right) ? left : right;
}

function activitySource(
  summary: TerminalSummary | null,
  buffer: TerminalBufferState,
): TerminalSummary | TerminalBufferState {
  if (summary === null || (buffer.version > 0 && buffer.status === "closed")) return buffer;
  if (buffer.version === 0) return summary;
  if (buffer.updatedAt !== null && Date.parse(buffer.updatedAt) > Date.parse(summary.updatedAt)) {
    return buffer;
  }
  return summary;
}

export function combineTerminalSessionState(
  summary: TerminalSummary | null,
  buffer: TerminalBufferState,
): TerminalSessionState {
  const source = activitySource(summary, buffer);
  return {
    summary,
    output: buffer.output,
    grid: buffer.grid,
    status: buffer.version > 0 ? buffer.status : (summary?.status ?? buffer.status),
    activity: source.activity ?? null,
    activityRevision: source.activityRevision,
    error: buffer.error,
    hasRunningSubprocess: summary?.hasRunningSubprocess ?? false,
    updatedAt: latestTimestamp(summary?.updatedAt ?? null, buffer.updatedAt),
    version: buffer.version,
    lifecycleVersion: buffer.lifecycleVersion,
  };
}

export function applyTerminalAttachStreamEvent(
  current: TerminalBufferState,
  event: TerminalAttachStreamEvent,
  maxBufferBytes = DEFAULT_MAX_TERMINAL_BUFFER_BYTES,
): TerminalBufferState {
  switch (event.type) {
    case "snapshot": {
      if (current.version === 0) {
        return terminalBufferStateFromSnapshot(event.snapshot, maxBufferBytes, current);
      }
      // A later snapshot is a new server attachment, as after a socket reconnect. It starts a
      // new generation because viewers replay their measured grid once per generation.
      const reattached = {
        ...current,
        output: { ...current.output, generation: ++terminalAttachGeneration },
      };
      return {
        ...terminalBufferStateFromSnapshot(event.snapshot, maxBufferBytes, reattached),
        lifecycleVersion: current.lifecycleVersion + 1,
      };
    }
    case "restarted":
      return {
        ...terminalBufferStateFromSnapshot(event.snapshot, maxBufferBytes, current),
        lifecycleVersion: current.lifecycleVersion + 1,
      };
    case "output":
      return {
        ...current,
        output: appendOutput(current.output, event.data, maxBufferBytes),
        status: current.status === "closed" ? "running" : current.status,
        error: null,
        version: current.version + 1,
      };
    case "cleared":
      return {
        ...current,
        output: clearOutput(current.output, maxBufferBytes),
        error: null,
        version: current.version + 1,
      };
    case "exited":
      return {
        ...current,
        status: "exited",
        activity: isDismissibleTerminalActivity(current.activity) ? current.activity : null,
        error: null,
        version: current.version + 1,
      };
    case "closed":
      return {
        ...current,
        status: "closed",
        activity: null,
        activityRevision: undefined,
        error: null,
        version: current.version + 1,
      };
    case "error":
      return {
        ...current,
        status: "error",
        activity: current.activity === "failed" ? "failed" : null,
        error: event.message,
        version: current.version + 1,
      };
    case "activity": {
      const grid = nextGrid(current.grid, event);
      return grid === current.grid ? current : { ...current, grid };
    }
  }
}

export function applyTerminalMetadataStreamEvent(
  current: ReadonlyArray<TerminalSummary>,
  event: TerminalMetadataStreamEvent,
): ReadonlyArray<TerminalSummary> {
  if (event.type === "snapshot") {
    return event.terminals;
  }
  if (event.type === "remove") {
    return current.filter(
      (terminal) =>
        terminal.threadId !== event.threadId || terminal.terminalId !== event.terminalId,
    );
  }
  const next = current.filter(
    (terminal) =>
      terminal.threadId !== event.terminal.threadId ||
      terminal.terminalId !== event.terminal.terminalId,
  );
  return [...next, event.terminal];
}
