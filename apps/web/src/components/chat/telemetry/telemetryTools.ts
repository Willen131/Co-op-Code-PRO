import { turnItemNeedsDetailFetch } from "@coop-code/client-runtime/work-log/item-detail";

import { outputFileChanges, unsuccessfulChange } from "../outputFileChanges";
import type {
  BucketId,
  ChildItem,
  Interval,
  TelemetryDialogTurnItem,
  TelemetryToolCallRow,
  TelemetryToolStats,
  ToolDistributionBucket,
  ToolItem,
} from "./telemetryDialogTypes";
import {
  addTextCharStats,
  createTextCharStats,
  estimateTokensFromTextStats,
  estimateValueTextStats,
  type TextCharStats,
} from "./telemetryEstimate";
import { field, toPercent } from "./telemetryTime";

const READ_SEARCH_TOOL_RE =
  /(?:read|search|grep|glob|find|list|view|inspect|outline|dir|ls|cat|fetch|web|browse)/i;
const TERMINAL_TOOL_RE = /(?:^|_|-)(?:bash|shell|terminal|command|cmd|exec|run)(?:$|_|-)/i;
const SUBAGENT_MCP_TOOL_RE = /(?:subagent|delegate|swarm|workflow|mcp)/i;

export interface ToolStatsAccumulator {
  count: number;
  failedCount: number;
  text: TextCharStats;
}

function classifyDynamicTool(
  item: Extract<TelemetryDialogTurnItem, { readonly type: "dynamic_tool" }>,
): ToolDistributionBucket["id"] {
  if (item.toolSource?.kind === "integration") return "subagents_mcp";
  const name = item.toolName ?? "";
  if (SUBAGENT_MCP_TOOL_RE.test(name)) return "subagents_mcp";
  if (TERMINAL_TOOL_RE.test(name)) return "terminal_commands";
  if (READ_SEARCH_TOOL_RE.test(name)) return "file_read_search";
  return "subagents_mcp";
}

function createStats(): ToolStatsAccumulator {
  return { count: 0, failedCount: 0, text: createTextCharStats() };
}

export function createObjectStats(label: string) {
  return {
    label,
    ...createStats(),
    durationMs: null as number | null,
    exitCode: null as number | null,
    status: null as string | null,
    additions: 0,
    deletions: 0,
    fileCount: 0,
    outputChars: 0,
  };
}

export function createBucket(id: BucketId) {
  return {
    id,
    suspectedLoopCount: 0,
    calls: [] as TelemetryToolCallRow[],
    ...createStats(),
    tools: new Map<string, ToolStatsAccumulator>(),
    objects: new Map<string, ReturnType<typeof createObjectStats>>(),
    fileCount: 0,
    additions: 0,
    deletions: 0,
    omittedCount: 0,
  };
}

export type MutableBucket = ReturnType<typeof createBucket>;

function finishStats(
  { count, failedCount, text }: ToolStatsAccumulator,
  total: number,
): TelemetryToolStats {
  return {
    count,
    failedCount,
    percent: toPercent(count, total),
    estimatedTokens: estimateTokensFromTextStats(text),
  };
}

export function finishBucket(
  entry: MutableBucket,
  total: number,
  max: number,
): ToolDistributionBucket {
  const tools = Array.from(entry.tools, ([name, tool]) => ({
    name,
    ...finishStats(tool, entry.count),
  })).sort((a, b) => b.count - a.count);
  const ranked = [...entry.objects.values()].sort((a, b) => {
    if (entry.id === "terminal_commands") {
      return (
        b.failedCount - a.failedCount ||
        (b.durationMs ?? 0) - (a.durationMs ?? 0) ||
        b.outputChars - a.outputChars
      );
    }
    return (
      b.count - a.count ||
      b.additions + b.deletions - a.additions - a.deletions ||
      b.text.asciiChars + b.text.nonAsciiChars - (a.text.asciiChars + a.text.nonAsciiChars)
    );
  });
  if (entry.id === "terminal_commands" && ranked.length > 5) {
    const slowest = ranked.reduce((a, b) => ((a.durationMs ?? 0) >= (b.durationMs ?? 0) ? a : b));
    const largest = ranked.reduce((a, b) => (a.outputChars >= b.outputChars ? a : b));
    const highlights = new Set([ranked[0]!, slowest, largest]);
    for (const command of ranked) {
      if (highlights.size === 5) break;
      highlights.add(command);
    }
    ranked.splice(0, ranked.length, ...highlights);
  }
  const topObjects = ranked.slice(0, 5).map((obj) => ({
    ...finishStats(obj, entry.count),
    label: obj.label,
    durationMs: obj.durationMs,
    exitCode: obj.exitCode,
    status: obj.status,
    additions: obj.additions,
    deletions: obj.deletions,
    fileCount: obj.fileCount,
  }));
  return {
    id: entry.id,
    maxRatioPercent: toPercent(entry.count, max),
    ...finishStats(entry, total),
    suspectedLoopCount: entry.suspectedLoopCount,
    calls: entry.calls,
    tools,
    topObjects,
    omittedCount: entry.omittedCount,
    fileCount: entry.fileCount,
    additions: entry.additions,
    deletions: entry.deletions,
  };
}

export function dynamicPath(item: Extract<ToolItem, { type: "dynamic_tool" }>): string {
  if (item.viewedImagePath) return item.viewedImagePath;
  if (typeof item.input === "string" && /[\r\n]/.test(item.input)) return "";
  return field(item.input, "file_path", "filePath", "file", "filename", "path");
}

function isTurnItemOutputOmitted(item: Exclude<ToolItem, ChildItem>): boolean {
  if (item.type === "command_execution" || item.type === "dynamic_tool") {
    return turnItemNeedsDetailFetch(item) || item.outputOmitted === true;
  }
  return "outputOmitted" in item && item.outputOmitted === true;
}

export function describeTool(item: Exclude<ToolItem, ChildItem>) {
  const changes =
    item.type === "file_change" || item.type === "dynamic_tool" ? outputFileChanges(item) : null;
  let id: BucketId;
  let name: string = item.type;
  let labels: readonly string[];
  let payload: unknown;
  let output: unknown;
  let exitCode: number | null = null;
  switch (item.type) {
    case "command_execution":
      id = "terminal_commands";
      labels = [item.input];
      payload = item.input;
      output = item.output;
      exitCode = item.exitCode ?? null;
      break;
    case "file_change":
      id = "code_edits_writes";
      labels = [...new Set(changes?.map((change) => change.path))];
      payload = item.diffStr ?? item.newStr;
      break;
    case "file_search":
      id = "file_read_search";
      labels = [item.pattern ?? ""];
      payload = item.pattern;
      output = item.results;
      break;
    case "web_search":
      id = "file_read_search";
      labels = item.patterns ?? [];
      payload = item.patterns;
      output = item.results;
      break;
    case "dynamic_tool": {
      id = changes ? "code_edits_writes" : classifyDynamicTool(item);
      name = item.toolName ?? item.title ?? item.type;
      payload = item.input;
      output = item.output;
      if (id === "subagents_mcp") {
        name =
          item.toolSource?.name ??
          /^mcp__(.+?)__/i.exec(name)?.[1] ??
          /^mcp_([^_]+)_/i.exec(name)?.[1] ??
          name;
        labels = [name];
      } else if (id === "terminal_commands") {
        labels = [field(payload, "command", "cmd", "input")];
        const code: unknown =
          output && typeof output === "object"
            ? (Reflect.get(output, "exitCode") ?? Reflect.get(output, "exit_code"))
            : null;
        if (typeof code === "number" && Number.isInteger(code)) exitCode = code;
      } else if (changes) {
        labels = changes.map((change) => change.path);
      } else {
        labels = [
          item.viewedImagePath ?? (field(payload, "pattern", "query", "url") || dynamicPath(item)),
        ];
      }
      break;
    }
  }
  const failed =
    item.status === "failed" ||
    (exitCode !== null && exitCode !== 0) ||
    (item.type === "command_execution" && item.outputIndicatesFailure === true);
  return {
    id,
    name,
    labels,
    changes,
    payload,
    output,
    exitCode,
    failed,
    omitted: isTurnItemOutputOmitted(item),
    additions: item.type === "file_change" ? (item.additions ?? 0) : 0,
    deletions: item.type === "file_change" ? (item.deletions ?? 0) : 0,
  };
}

export type DescribedTool = ReturnType<typeof describeTool>;

export function addTool(
  entry: MutableBucket,
  call: DescribedTool,
  span: Interval | null,
  status: string,
  key?: string,
): number {
  const payloadStats = estimateValueTextStats(call.payload);
  const outputStats = estimateValueTextStats(call.output);
  const combinedStats = createTextCharStats();
  addTextCharStats(combinedStats, payloadStats);
  addTextCharStats(combinedStats, outputStats);
  const outputChars = outputStats.asciiChars + outputStats.nonAsciiChars;

  const record = (row: ToolStatsAccumulator) => {
    row.count += 1;
    if (call.failed) row.failedCount += 1;
    addTextCharStats(row.text, combinedStats);
  };
  record(entry);
  const tool = entry.tools.get(call.name) ?? createStats();
  record(tool);
  entry.tools.set(call.name, tool);
  if (call.omitted) entry.omittedCount += 1;
  const countChanges = !call.failed && !unsuccessfulChange(status);
  if (countChanges) {
    entry.additions += call.additions;
    entry.deletions += call.deletions;
  }
  for (const label of new Set(call.labels)) {
    if (!label) continue;
    const objectKey = key ?? label;
    const obj = entry.objects.get(objectKey) ?? createObjectStats(label);
    record(obj);
    obj.outputChars += outputChars;
    if (span) obj.durationMs = (obj.durationMs ?? 0) + span[1] - span[0];
    obj.exitCode = call.exitCode;
    obj.status = call.failed ? "failed" : status;
    if (entry.id === "file_read_search" && /read|view|cat|open/i.test(call.name)) obj.fileCount = 1;
    if (entry.id === "code_edits_writes" && countChanges) {
      obj.fileCount = 1;
      if (call.labels.length === 1) {
        obj.additions += call.additions;
        obj.deletions += call.deletions;
      }
    }
    entry.objects.set(objectKey, obj);
  }
  return estimateTokensFromTextStats(combinedStats);
}
