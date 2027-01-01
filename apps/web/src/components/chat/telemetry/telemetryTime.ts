import * as DateTime from "effect/DateTime";

import type { DialogTurn, Interval } from "./telemetryDialogTypes";

export function toPercent(part: number, total: number): number {
  if (total <= 0 || part <= 0) return 0;
  return Math.min(100, Math.max(0, (part / total) * 100));
}

export function isActive(status: string): boolean {
  return (
    status === "pending" ||
    status === "preparing" ||
    status === "starting" ||
    status === "running" ||
    status === "waiting"
  );
}

export function terminalFailure(status: string): "failed" | "interrupted" | null {
  if (status === "failed") return "failed";
  if (status === "cancelled" || status === "interrupted") return "interrupted";
  return null;
}

export function isSettled(
  owner: { readonly status: string; readonly completedAt?: unknown } | undefined,
): boolean {
  return Boolean(
    owner &&
    (owner.completedAt != null ||
      owner.status === "completed" ||
      terminalFailure(owner.status) !== null),
  );
}

export function isRunClosedForThinking(
  run: { readonly status: string; readonly completedAt?: unknown } | undefined,
): boolean {
  return Boolean(isSettled(run) || run?.status === "waiting");
}

export function epoch(value: DialogTurn["startedAt"] | unknown): number | null {
  if (value == null) return null;
  if (typeof value === "string") {
    const ms = Date.parse(value);
    return Number.isFinite(ms) ? ms : null;
  }
  if (DateTime.isDateTime(value)) {
    const ms = DateTime.toEpochMillis(value);
    return Number.isFinite(ms) ? ms : null;
  }
  return null;
}

export function interval(
  row: Pick<DialogTurn, "startedAt" | "completedAt"> & { readonly status: string },
  now: number,
): Interval | null {
  const start = epoch(row.startedAt);
  const end = epoch(row.completedAt) ?? (isActive(row.status) ? now : null);
  return start !== null && end !== null && end >= start ? [start, end] : null;
}

export function duration(span: Interval | null): number | null {
  return span === null ? null : span[1] - span[0];
}

function unionMs(spans: Interval[]): number {
  let end = -Infinity;
  let total = 0;
  for (const [start, stop] of spans.sort((a, b) => a[0] - b[0])) {
    total += Math.max(0, stop - Math.max(start, end));
    end = Math.max(stop, end);
  }
  return total;
}

export function timing(output: number, turns: Interval[], tools: Interval[], other: Interval[]) {
  const totalDurationMs = turns.length ? unionMs(turns) : null;
  const limit = totalDurationMs ?? Infinity;
  const outputMs = output > 0 ? Math.min(limit, output) : null;
  const available = limit - (outputMs ?? 0);
  const waitMs = (spans: Interval[]) => {
    const total = unionMs(spans);
    if (!turns.length || !total) return total;
    // Background work may extend beyond a turn or bridge two disjoint turns.
    return Math.max(0, total + limit - unionMs([...turns, ...spans]));
  };
  const toolTime = waitMs(tools);
  const toolMs = tools.length ? Math.min(available, toolTime) : null;
  const otherMs = other.length
    ? Math.max(0, Math.min(available, waitMs([...tools, ...other])) - toolTime)
    : null;
  // TTFT starts at dispatch and can overlap generation. It is never an additive segment.
  const unattributedMs =
    totalDurationMs === null ? null : Math.max(0, available - (toolMs ?? 0) - (otherMs ?? 0));
  return { totalDurationMs, timing: { outputMs, toolMs, otherMs, unattributedMs } };
}

export function field(value: unknown, ...keys: string[]): string {
  if (typeof value === "string") return value.trim();
  if (value && typeof value === "object") {
    for (const key of keys) {
      const part: unknown = Reflect.get(value, key);
      if (typeof part === "string" && part.trim()) return part.trim();
    }
    const aliases = keys.map((key) => key.toLowerCase());
    for (const key of Object.keys(value)) {
      if (!aliases.includes(key.toLowerCase())) continue;
      const part: unknown = Reflect.get(value, key);
      if (typeof part === "string" && part.trim()) return part.trim();
    }
  }
  return "";
}

export function normalizePath(path: string): string {
  return path
    .replaceAll("\\", "/")
    .replace(/^\/([a-z]:\/)/i, "$1")
    .toLowerCase();
}

export function fileKey(path: string): string {
  const relative = path.replaceAll("\\", "/").replace(/^(?:\.\/)+/, "");
  return /^\/?[a-z]:\//i.test(relative) ? normalizePath(relative) : relative;
}
