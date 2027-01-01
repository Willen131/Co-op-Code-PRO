import { isFileReadTool } from "@coop-code/shared/toolActivity";

import type { TelemetryToolCallRow, TelemetryTopStepRow, ToolItem } from "./telemetryDialogTypes";
import { field, normalizePath, toPercent } from "./telemetryTime";
import { dynamicPath, type DescribedTool, type MutableBucket } from "./telemetryTools";

const DECORATIVE_PARAM_KEYS = new Set([
  "description",
  "toolsummary",
  "summary",
  "reason",
  "explanation",
  "rationale",
  "thought",
  "note",
  "comment",
  "label",
  "title",
  "timeout",
  "timeoutms",
  "timeoutsec",
  "waitms",
  "waitmsbeforeasync",
  "notificationtimeoutseconds",
  "maxchars",
  "maxoutputchars",
  "maxverifychars",
  "requestid",
  "callid",
  "traceid",
  "correlationid",
  "timestamp",
  "idempotencykey",
  "yieldtimems",
  "background",
  "isdaemon",
]);

const READ_PAGINATION_KEYS = new Set([
  "startline",
  "endline",
  "fromline",
  "toline",
  "beginline",
  "offset",
  "lineoffset",
  "byteoffset",
  "limit",
  "linelimit",
  "maxlines",
  "numlines",
  "count",
  "lines",
  "page",
  "pagesize",
  "cursor",
  "ranges",
  "lineranges",
  "symbol",
  "section",
]);

const EDIT_RANGE_KEYS = new Set([
  "startline",
  "endline",
  "fromline",
  "toline",
  "line",
  "lines",
  "range",
  "ranges",
  "offset",
  "limit",
]);

const PATH_LIKE_KEYS = new Set([
  "path",
  "filepath",
  "file",
  "filename",
  "absolutepath",
  "targetfile",
  "directory",
  "targetdirectory",
  "cwd",
  "workdir",
  "workingdirectory",
  "root",
]);

function normalizeKey(key: string): string {
  return key.replace(/[_\s-]+/g, "").toLowerCase();
}

function stripDecorative(value: unknown, depth = 0): unknown {
  if (value == null || depth > 5) return value;
  if (Array.isArray(value)) return value.map((entry) => stripDecorative(entry, depth + 1));
  if (typeof value !== "object") return value;
  const result: Record<string, unknown> = {};
  for (const [key, entry] of Object.entries(value).sort(([a], [b]) => a.localeCompare(b))) {
    const normalized = normalizeKey(key);
    if (DECORATIVE_PARAM_KEYS.has(normalized)) continue;
    if (typeof entry === "string" && PATH_LIKE_KEYS.has(normalized)) {
      result[key] = normalizePath(entry.trim());
    } else {
      result[key] = stripDecorative(entry, depth + 1);
    }
  }
  return result;
}

function stableArgs(value: unknown): string {
  return JSON.stringify(value, (_, part: unknown) => {
    if (!part || typeof part !== "object" || Array.isArray(part)) return part;
    return Object.fromEntries(Object.entries(part).sort(([a], [b]) => a.localeCompare(b)));
  });
}

function shortDigest(text: string): string {
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    h1 ^= code;
    h1 = Math.imul(h1, 0x01000193);
    h2 ^= code;
    h2 = Math.imul(h2, 0x85ebca6b);
  }
  return (h1 >>> 0).toString(16).padStart(8, "0") + (h2 >>> 0).toString(16).padStart(8, "0");
}

function extractNormalizedSubset(
  value: unknown,
  allowedNormalizedKeys: ReadonlySet<string>,
): string {
  if (!value || typeof value !== "object" || Array.isArray(value)) return "";
  const subset: Record<string, unknown> = {};
  let found = false;
  for (const [key, entry] of Object.entries(value)) {
    const norm = normalizeKey(key);
    if (!allowedNormalizedKeys.has(norm) || entry == null || entry === "") continue;
    subset[norm] = entry;
    found = true;
  }
  return found ? stableArgs(subset) : "";
}

export function toolSignature(item: ToolItem, call: DescribedTool): string {
  const tool = item.type === "dynamic_tool" ? (item.toolName ?? call.name) : call.name;
  const key = tool
    .trim()
    .toLowerCase()
    .replace(/[\s-]+/g, "_");
  const prefix =
    (item.type === "dynamic_tool" ? (item.toolSource?.key ?? "") : "") + "\0" + key + "\0";

  if (call.id === "terminal_commands" && call.labels[0]) {
    const cmd = call.labels[0].trim().replace(/\s+/g, " ");
    const cwd =
      item.type === "dynamic_tool" && typeof item.input === "object"
        ? field(item.input, "cwd", "workdir", "workingDirectory", "working_directory")
        : "";
    return prefix + cmd + (cwd ? "\0" + normalizePath(cwd) : "");
  }

  if (item.type === "file_change") {
    const paths = call.labels.map(normalizePath).sort().join("\0");
    const body = item.diffStr ?? `${item.oldStr ?? ""}\0${item.newStr ?? ""}`;
    const ops =
      item.changes
        ?.map((c) => `${normalizePath(c.path)}:${c.operation}`)
        .sort()
        .join(",") ?? "";
    const digest = body || ops ? shortDigest(`${ops}\0${body}`) : "";
    return prefix + paths + (digest ? "\0" + digest : "");
  }

  if (item.type === "file_search" || item.type === "web_search") {
    return prefix + call.labels.map((label) => label.trim().replace(/\s+/g, " ")).join("\0");
  }

  if (item.type === "dynamic_tool") {
    if (call.id === "code_edits_writes") {
      const paths = call.labels.length
        ? call.labels.map(normalizePath).sort().join("\0")
        : normalizePath(dynamicPath(item));
      const range = extractNormalizedSubset(item.input, EDIT_RANGE_KEYS);
      const stripped = stripDecorative(item.input);
      const digest = stripped !== undefined ? shortDigest(stableArgs(stripped)) : "";
      return prefix + paths + "\0" + range + "\0" + digest;
    }

    if (call.id === "file_read_search") {
      const path = dynamicPath(item);
      const query =
        typeof item.input === "object"
          ? field(item.input, "pattern", "query", "regex", "needle", "glob", "url")
          : "";
      const hasQueries =
        typeof item.input === "object" &&
        item.input !== null &&
        Array.isArray(Reflect.get(item.input, "queries"));
      if (query || hasQueries || !isFileReadTool(tool)) {
        if (typeof item.input === "object" && item.input !== null) {
          return prefix + stableArgs(stripDecorative(item.input));
        }
        return prefix + normalizePath(path) + "\0" + query.replace(/\s+/g, " ");
      }
      const pagination = extractNormalizedSubset(item.input, READ_PAGINATION_KEYS);
      if (path) return prefix + normalizePath(path) + (pagination ? "\0" + pagination : "");
      if (call.labels[0]) return prefix + call.labels[0].trim().replace(/\s+/g, " ");
    }

    return prefix + stableArgs(stripDecorative(call.payload));
  }

  return prefix + stableArgs(stripDecorative(call.payload));
}

export interface LoadedCall {
  readonly bucket: MutableBucket;
  readonly signature: string;
  readonly segmentKey: string;
  readonly atMs: number | null;
  readonly row: TelemetryToolCallRow;
}

function latestAtMs(calls: readonly LoadedCall[], start: number, end: number): number | null {
  for (let i = end - 1; i >= start; i -= 1) {
    const atMs = calls[i]!.atMs;
    if (atMs !== null) return atMs;
  }
  return null;
}

function matchPeriodicCycle(
  calls: readonly LoadedCall[],
  start: number,
  segEnd: number,
  period: 2 | 3,
): { readonly cycles: number; readonly spanEnd: number } | null {
  if (segEnd - start < period * 3) return null;
  if (period === 2 && calls[start]!.signature === calls[start + 1]!.signature) return null;
  if (
    period === 3 &&
    calls[start]!.signature === calls[start + 1]!.signature &&
    calls[start + 1]!.signature === calls[start + 2]!.signature
  ) {
    return null;
  }
  let matchEnd = start + period;
  while (
    matchEnd < segEnd &&
    calls[matchEnd]!.signature === calls[start + ((matchEnd - start) % period)]!.signature
  ) {
    matchEnd += 1;
  }
  const cycles = Math.floor((matchEnd - start) / period);
  if (cycles < 3) return null;
  const spanEnd = start + cycles * period;
  let hasFailure = false;
  for (let k = start; k < spanEnd; k += 1) {
    if (calls[k]!.row.failed) {
      hasFailure = true;
      break;
    }
  }
  return hasFailure ? { cycles, spanEnd } : null;
}

export function rankCalls(
  calls: LoadedCall[],
  onLoop: (row: TelemetryToolCallRow, size: number, atMs: number | null) => void,
) {
  calls.sort((a, b) => a.row.stepOrdinal - b.row.stepOrdinal);
  const steps: Omit<TelemetryTopStepRow, "sharePercent">[] = [];

  const pushStep = (call: LoadedCall, loopStreak: number | null) => {
    const { bucket, row } = call;
    bucket.calls.push(loopStreak ? { ...row, loopStreak } : row);
    steps.push({
      bucketId: bucket.id,
      itemId: row.itemId,
      stepOrdinal: row.stepOrdinal,
      turnOrdinal: row.turnOrdinal,
      toolName: row.toolName,
      detailLabel: row.label,
      durationMs: row.durationMs,
      estimatedTokens: row.estimatedTokens,
      failed: row.failed,
      exitCode: row.exitCode,
      omitted: row.omitted,
      jumpTarget: row.jumpTarget,
    });
  };

  for (let segStart = 0; segStart < calls.length;) {
    const segKey = calls[segStart]!.segmentKey;
    let segEnd = segStart + 1;
    while (segEnd < calls.length && calls[segEnd]!.segmentKey === segKey) segEnd += 1;

    for (let i = segStart; i < segEnd;) {
      const first = calls[i]!;
      let end = i + 1;
      while (end < segEnd && calls[end]!.signature === first.signature) end += 1;
      if (end - i >= 3) {
        const cycles = end - i;
        first.bucket.suspectedLoopCount += 1;
        onLoop(first.row, cycles, latestAtMs(calls, i, end));
        for (; i < end; i += 1) pushStep(calls[i]!, cycles);
        continue;
      }

      const periodic =
        matchPeriodicCycle(calls, i, segEnd, 2) ?? matchPeriodicCycle(calls, i, segEnd, 3);
      if (periodic) {
        first.bucket.suspectedLoopCount += 1;
        onLoop(first.row, periodic.cycles, latestAtMs(calls, i, periodic.spanEnd));
        for (; i < periodic.spanEnd; i += 1) pushStep(calls[i]!, periodic.cycles);
        continue;
      }

      pushStep(first, null);
      i += 1;
    }
    segStart = segEnd;
  }

  function rank(key: "durationMs" | "estimatedTokens"): TelemetryTopStepRow[] {
    const ranked = steps
      .filter((s) => s[key] !== null)
      .sort((a, b) => b[key]! - a[key]!)
      .slice(0, 5);
    const max = ranked[0]?.[key] ?? 0;
    return ranked.map((row) => ({ ...row, sharePercent: toPercent(row[key]!, max) }));
  }
  return { topSlowSteps: rank("durationMs"), topTokenSteps: rank("estimatedTokens") };
}
