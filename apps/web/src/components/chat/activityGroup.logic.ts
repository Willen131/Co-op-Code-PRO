import { COOP_TOOL_CALL_NAME, unwrapCoopGatewayToolCall } from "@coop-code/shared/mcpToolPrewarm";
import { formatWorkspaceRelativePath } from "../../filePathDisplay";

export interface IntegrationSourceLike {
  readonly key?: string | null | undefined;
  readonly name?: string | null | undefined;
}

export interface PollableActivityEntry {
  readonly id: string;
  readonly label?: string | undefined;
  readonly toolTitle?: string | undefined;
  readonly detail?: string | undefined;
  readonly tone?: string | undefined;
  readonly toolLifecycleStatus?: string | undefined;
  readonly input?: unknown;
  readonly output?: unknown;
  readonly toolData?: unknown;
  readonly structuredPayload?: unknown;
  readonly projectedItem?: unknown;
}

export type CollapsedActivityEntry<T extends PollableActivityEntry = PollableActivityEntry> = T & {
  readonly pollCount: number;
};

const INTERNAL_COOP_SOURCE_ALIASES = new Set([
  "coop-code",
  "coop_code",
  "coopcode",
  "coop-code-direct",
  "coop_code_direct",
  "coopcodedirect",
  "coop code direct",
  "coop code",
  "co-op code",
  "co-op code direct",
]);

const CJK_PATTERN = /[\u3400-\u9fff]/u;
const ASCII_LETTER_PATTERN = /[A-Za-z]/u;
const INTERNAL_TOOL_NAMESPACE_PREFIX =
  /^(?:mcp__(?:coop[-_]code(?:[-_]direct)?|coopcode)__|(?:co-op\s+code(?:\s+direct)?|coop[-_ ]code(?:[-_ ]direct)?|coopcode)(?:[.:/]|\s*·\s*))/iu;

function normalizeIntegrationToken(value: string | null | undefined): string {
  if (!value) return "";
  return value
    .trim()
    .toLowerCase()
    .replace(/^(?:mcp\s*:\s*|mcp__)/u, "")
    .replace(/\s+/gu, " ")
    .trim();
}

export function isInternalCoopIntegration(
  source: IntegrationSourceLike | null | undefined,
): boolean {
  if (!source) return false;
  return (
    INTERNAL_COOP_SOURCE_ALIASES.has(normalizeIntegrationToken(source.key)) ||
    INTERNAL_COOP_SOURCE_ALIASES.has(normalizeIntegrationToken(source.name))
  );
}

export function dedupeBilingualLabel(label: string, preferCjk = true): string {
  const trimmed = label.trim();
  if (!trimmed) return label;
  const separatorMatch = /^(.+?)\s+(?:·|\/)\s+(.+)$/u.exec(trimmed);
  if (!separatorMatch) return trimmed;
  const left = separatorMatch[1]?.trim() ?? "";
  const right = separatorMatch[2]?.trim() ?? "";
  if (!left || !right) return trimmed;

  const normalizeKey = (value: string) => value.toLowerCase().replace(/[_-]+/gu, " ").trim();
  if (left.toLowerCase() === right.toLowerCase() || normalizeKey(left) === normalizeKey(right)) {
    return left.includes("_") && !right.includes("_") ? right : left;
  }

  const leftHasCjk = CJK_PATTERN.test(left);
  const rightHasCjk = CJK_PATTERN.test(right);
  const leftIsAscii = !leftHasCjk && ASCII_LETTER_PATTERN.test(left);
  const rightIsAscii = !rightHasCjk && ASCII_LETTER_PATTERN.test(right);

  if (leftHasCjk && rightIsAscii) return preferCjk ? left : right;
  if (rightHasCjk && leftIsAscii) return preferCjk ? right : left;
  return trimmed;
}

const BUILTIN_TOOL_ZH_RULES: ReadonlyArray<{
  readonly pattern: RegExp;
  readonly zhPrefix: string;
}> = [
  {
    pattern: /^(?:analyz(?:e|ed|ing)[\s_-]+files?)(?:(?:\s*:\s*|\s+)(.+))?$/iu,
    zhPrefix: "分析文件",
  },
  {
    pattern:
      /^(?:search(?:ed|ing)?[\s_-]+files?|find(?:ing)?[\s_-]+files?)(?:(?:\s*:\s*|\s+)(.+))?$/iu,
    zhPrefix: "搜索文件",
  },
  {
    pattern: /^(?:read(?:ing)?[\s_-]+files?)(?:(?:\s*:\s*|\s+)(.+))?$/iu,
    zhPrefix: "读取文件",
  },
  {
    pattern:
      /^(?:list(?:ed|ing)?[\s_-]+(?:files|dir|directory)|list_dir|list_files)(?:(?:\s*:\s*|\s+)(.+))?$/iu,
    zhPrefix: "列出目录文件",
  },
  {
    pattern: /^(?:expert[\s_-]+context[\s_-]+preview)(?:(?:\s*:\s*|\s+)(.+))?$/iu,
    zhPrefix: "专家上下文预览",
  },
  {
    pattern: /^(?:api[\s_-]+delegate)(?:(?:\s*:\s*|\s+)(.+))?$/iu,
    zhPrefix: "委派专家任务",
  },
];

function formatToolSuffixPath(rawSuffix: string, workspaceRoot: string | undefined): string {
  const trimmed = rawSuffix.trim();
  const moreMatch = /^(.+?)(\s+\+\d+\s+more)$/iu.exec(trimmed);
  if (moreMatch?.[1] && moreMatch[2]) {
    return `${formatWorkspaceRelativePath(moreMatch[1].trim(), workspaceRoot)}${moreMatch[2]}`;
  }
  return formatWorkspaceRelativePath(trimmed, workspaceRoot);
}

export function localizeBuiltinToolLabel(
  rawLabel: string,
  workspaceRoot?: string,
  preferCjk = true,
): string {
  const deduped = dedupeBilingualLabel(rawLabel, preferCjk);
  const stripped = deduped
    .replace(INTERNAL_TOOL_NAMESPACE_PREFIX, "")
    .replace(/\s+(?:complete|completed)\s*$/iu, "")
    .trim();
  if (!preferCjk) return stripped || deduped;
  const candidate = stripped || deduped;
  for (const rule of BUILTIN_TOOL_ZH_RULES) {
    const match = rule.pattern.exec(candidate);
    if (!match) continue;
    const rawTarget = match[1]?.trim();
    if (!rawTarget) return rule.zhPrefix;
    return `${rule.zhPrefix} ${formatToolSuffixPath(rawTarget, workspaceRoot)}`;
  }
  return candidate;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function classifyDelegateToolKind(
  rawName: string | null | undefined,
): "api_delegate" | "expert_api_activity" | null {
  if (!rawName) return null;
  const cleaned = rawName
    .trim()
    .replace(/\s+(?:complete|completed)\s*$/iu, "")
    .replace(INTERNAL_TOOL_NAMESPACE_PREFIX, "")
    .trim();
  if (/^api[\s_-]*delegate$/iu.test(cleaned) || cleaned === "委派专家任务") {
    return "api_delegate";
  }
  if (/^expert[\s_-]*api[\s_-]*activity$/iu.test(cleaned)) {
    return "expert_api_activity";
  }
  return null;
}

function entryDelegateToolKind(
  entry: PollableActivityEntry,
): "api_delegate" | "expert_api_activity" | null {
  const payload = asRecord(entry.structuredPayload);
  const projected = asRecord(entry.projectedItem);
  const projectedItem = asRecord(projected?.item);
  const data = asRecord(entry.toolData);
  if (
    typeof data?.server === "string" &&
    data.server.trim().length > 0 &&
    !isInternalCoopIntegration({ key: data.server, name: data.server })
  ) {
    return null;
  }
  const candidates = [
    typeof payload?.toolName === "string" ? payload.toolName : undefined,
    typeof projectedItem?.toolName === "string" ? projectedItem.toolName : undefined,
    typeof data?.tool === "string" ? data.tool : undefined,
    typeof data?.toolName === "string" ? data.toolName : undefined,
    entry.toolTitle,
    entry.label,
  ];
  const rawInput =
    payload?.input ??
    projectedItem?.input ??
    entry.input ??
    data?.arguments ??
    data?.input ??
    data?.rawInput;
  for (const candidate of candidates) {
    const unwrapped = unwrapCoopGatewayToolCall(candidate, rawInput);
    const effective =
      unwrapped && !unwrapped.isHelp && unwrapped.tool !== COOP_TOOL_CALL_NAME
        ? unwrapped.tool
        : candidate;
    const kind = classifyDelegateToolKind(effective);
    if (kind) return kind;
  }
  return null;
}

function extractDelegateRunIdFromValue(value: unknown, depth = 0): string | null {
  if (depth > 5 || value === null || value === undefined) return null;
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed) return null;
    if (trimmed.startsWith("{") || trimmed.startsWith("[")) {
      try {
        const parsed: unknown = JSON.parse(trimmed);
        const fromJson = extractDelegateRunIdFromValue(parsed, depth + 1);
        if (fromJson) return fromJson;
      } catch {}
    }
    const regexMatch = /["']delegate_run_id["']\s*:\s*["']([^"'\s]+)["']/u.exec(trimmed);
    return regexMatch?.[1]?.trim() || null;
  }
  if (Array.isArray(value)) {
    for (const item of value) {
      const found = extractDelegateRunIdFromValue(item, depth + 1);
      if (found) return found;
    }
    return null;
  }
  const record = asRecord(value);
  if (!record) return null;
  if (typeof record.delegate_run_id === "string" && record.delegate_run_id.trim()) {
    return record.delegate_run_id.trim();
  }
  for (const nestedKey of [
    "status_query",
    "structuredContent",
    "args",
    "input",
    "arguments",
    "rawInput",
    "output",
    "result",
    "rawOutput",
    "content",
    "text",
  ]) {
    if (nestedKey in record) {
      const found = extractDelegateRunIdFromValue(record[nestedKey], depth + 1);
      if (found) return found;
    }
  }
  return null;
}

function extractEntryDelegateRunId(entry: PollableActivityEntry): string | null {
  const payload = asRecord(entry.structuredPayload);
  const projected = asRecord(entry.projectedItem);
  const projectedItem = asRecord(projected?.item);
  for (const source of [
    entry.input,
    payload?.input,
    projectedItem?.input,
    entry.toolData,
    entry.output,
    payload?.output,
    projectedItem?.output,
    entry.detail,
  ]) {
    const runId = extractDelegateRunIdFromValue(source);
    if (runId) return runId;
  }
  return null;
}

function mergePollingDelegateEntries<T extends PollableActivityEntry>(
  first: T,
  last: T,
  pollCount: number,
): CollapsedActivityEntry<T> {
  const firstPayload = asRecord(first.structuredPayload);
  const lastPayload = asRecord(last.structuredPayload);
  const mergedStructuredPayload =
    firstPayload && lastPayload
      ? {
          ...lastPayload,
          ...(firstPayload.id !== undefined ? { id: firstPayload.id } : {}),
          ...("input" in firstPayload ? { input: firstPayload.input } : {}),
        }
      : (last.structuredPayload ?? first.structuredPayload);

  const firstToolData = asRecord(first.toolData);
  const lastToolData = asRecord(last.toolData);
  const mergedToolData =
    firstToolData && lastToolData
      ? {
          ...firstToolData,
          ...lastToolData,
          ...("input" in firstToolData ? { input: firstToolData.input } : {}),
          ...("arguments" in firstToolData ? { arguments: firstToolData.arguments } : {}),
          ...("rawInput" in firstToolData ? { rawInput: firstToolData.rawInput } : {}),
        }
      : (last.toolData ?? first.toolData);

  const firstProjected = asRecord(first.projectedItem);
  const lastProjected = asRecord(last.projectedItem);
  const firstProjectedItem = asRecord(firstProjected?.item);
  const lastProjectedItem = asRecord(lastProjected?.item);
  const mergedProjectedItem =
    lastProjected && lastProjectedItem
      ? {
          ...lastProjected,
          item: {
            ...lastProjectedItem,
            ...(firstProjectedItem && "input" in firstProjectedItem
              ? { input: firstProjectedItem.input }
              : {}),
          },
        }
      : (last.projectedItem ?? first.projectedItem);

  return {
    ...first,
    ...(last.toolLifecycleStatus !== undefined
      ? { toolLifecycleStatus: last.toolLifecycleStatus }
      : {}),
    ...(last.tone !== undefined ? { tone: last.tone } : {}),
    ...(last.detail !== undefined ? { detail: last.detail } : {}),
    ...(last.output !== undefined ? { output: last.output } : {}),
    ...(mergedStructuredPayload !== undefined
      ? { structuredPayload: mergedStructuredPayload }
      : {}),
    ...(mergedToolData !== undefined ? { toolData: mergedToolData } : {}),
    ...(mergedProjectedItem !== undefined ? { projectedItem: mergedProjectedItem } : {}),
    pollCount,
  } as CollapsedActivityEntry<T>;
}

export function collapsePollingWorkEntries<T extends PollableActivityEntry>(
  entries: ReadonlyArray<T>,
): Array<CollapsedActivityEntry<T>> {
  const result: Array<CollapsedActivityEntry<T>> = [];
  let activeDelegate: {
    runId: string;
    resultIndex: number;
    first: T;
    count: number;
  } | null = null;

  for (const entry of entries) {
    const kind = entryDelegateToolKind(entry);
    if (kind === "api_delegate") {
      const runId = extractEntryDelegateRunId(entry);
      if (runId && activeDelegate && activeDelegate.runId === runId) {
        activeDelegate.count += 1;
        result[activeDelegate.resultIndex] = mergePollingDelegateEntries(
          activeDelegate.first,
          entry,
          activeDelegate.count - 1,
        );
        continue;
      }
      if (runId) {
        activeDelegate = { runId, resultIndex: result.length, first: entry, count: 1 };
        result.push({ ...entry, pollCount: 0 });
        continue;
      }
      activeDelegate = null;
      result.push({ ...entry, pollCount: 0 });
      continue;
    }
    if (kind !== "expert_api_activity") {
      activeDelegate = null;
    }
    result.push({ ...entry, pollCount: 0 });
  }

  return result;
}
