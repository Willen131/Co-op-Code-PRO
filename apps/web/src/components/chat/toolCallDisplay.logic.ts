import type {
  ClaudeTokClass,
  DelegateSourceItem,
  JsonSemanticKind,
  JsonToken,
  ParseApiDelegateOptions,
  ParsedApiDelegateData,
  ParsedToolError,
  ScalarBadge,
} from "./toolCallDisplay.types";

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (!isRecord(value)) return false;
  const proto: unknown = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

export function tryParseJson(text: string): unknown {
  const trimmed = text.trim();
  if (!trimmed) return undefined;
  try {
    return JSON.parse(trimmed);
  } catch {
    return undefined;
  }
}

function extractPlainTextFromMcp(raw: unknown, depth = 0): string | null {
  if (depth > 4 || raw === null || raw === undefined) return null;
  if (typeof raw === "string") return raw;
  if (Array.isArray(raw)) {
    const parts = raw
      .map((item) => extractPlainTextFromMcp(item, depth + 1))
      .filter((part): part is string => part !== null && part !== "");
    return parts.length > 0 ? parts.join("\n") : null;
  }
  if (!isRecord(raw)) return null;
  if ("_coopMcpApp" in raw && "result" in raw) {
    return extractPlainTextFromMcp(raw.result, depth + 1);
  }
  if (raw.type === "text" && typeof raw.text === "string") return raw.text;
  if (Array.isArray(raw.content)) {
    return extractPlainTextFromMcp(raw.content, depth + 1);
  }
  return null;
}

function unwrapToolObject(raw: unknown, depth = 0): Record<string, unknown> | null {
  if (depth > 4 || raw === null || raw === undefined) return null;
  if (typeof raw === "string") {
    const parsed = tryParseJson(raw);
    return isRecord(parsed) ? parsed : null;
  }
  if (!isRecord(raw)) return null;
  if ("_coopMcpApp" in raw && "result" in raw) {
    return unwrapToolObject(raw.result, depth + 1);
  }
  if (isRecord(raw.structuredContent)) {
    return raw.structuredContent;
  }
  if (Array.isArray(raw.content)) {
    const text = extractPlainTextFromMcp(raw.content, depth + 1);
    if (text !== null) {
      const parsed = tryParseJson(text);
      if (isRecord(parsed)) return parsed;
    }
    const ownKeys = Object.keys(raw).filter(
      (key) =>
        key !== "content" && key !== "structuredContent" && key !== "isError" && key !== "is_error",
    );
    if (ownKeys.length === 0) return null;
  }
  return raw;
}

export function toCleanRelativePath(rawPath: string, workspaceRoot?: string): string {
  const normalized = rawPath
    .trim()
    .replaceAll("\\", "/")
    .replace(/^\/([A-Za-z]:\/)/, "$1");
  if (workspaceRoot && workspaceRoot.trim()) {
    const rootNorm = workspaceRoot
      .trim()
      .replaceAll("\\", "/")
      .replace(/^\/([A-Za-z]:\/)/, "$1")
      .replace(/\/+$/, "");
    const isWin = /^[A-Za-z]:/.test(rootNorm) || /^[A-Za-z]:/.test(normalized);
    const pathCmp = isWin ? normalized.toLowerCase() : normalized;
    const rootCmp = isWin ? rootNorm.toLowerCase() : rootNorm;
    if (pathCmp === rootCmp) return ".";
    if (pathCmp.startsWith(`${rootCmp}/`)) {
      return normalized.slice(rootNorm.length + 1);
    }
  }
  return normalized.replace(/^\.\/+/, "");
}

export function isApiDelegateTool(toolName: string | null | undefined): boolean {
  if (!toolName) return false;
  const trimmed = toolName.trim();
  if (!trimmed) return false;
  return /(?:^|[.:/_-])api_delegate$/i.test(trimmed);
}

const DELEGATE_STATUS_LABELS: Readonly<Record<string, string>> = {
  preparing: "准备中",
  reading_sources: "读取资料中",
  awaiting_model: "等待模型",
  running_tool: "执行工具中",
  awaiting_approval: "等待审批",
  finalizing: "整理结论中",
  unchanged: "进行中",
  completed: "已完成",
  finished: "已完成",
  ok: "已完成",
  needs_clarification: "待补充信息",
  partial_timeout: "部分超时",
  failed: "失败",
  blocked_secret: "失败",
  unavailable: "失败",
};

const FAILED_DELEGATE_STATUSES = new Set(["failed", "blocked_secret", "unavailable"]);
const WARNING_DELEGATE_STATUSES = new Set(["needs_clarification", "partial_timeout"]);

function trimNonEmpty(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function truncateObjectiveHeading(raw: string): string {
  const cleaned = raw.replace(/\s+/g, " ").trim();
  const chars = Array.from(cleaned);
  return chars.length > 30 ? `${chars.slice(0, 30).join("")}…` : cleaned;
}

function formatContextRefs(rawRefs: unknown, workspaceRoot?: string): ReadonlyArray<string> {
  if (!Array.isArray(rawRefs)) return [];
  const items: Array<string> = [];
  for (const ref of rawRefs) {
    if (!isRecord(ref) || typeof ref.kind !== "string") continue;
    if (ref.kind === "file" && typeof ref.path === "string" && ref.path.trim()) {
      const rel = toCleanRelativePath(ref.path, workspaceRoot);
      const lines = isRecord(ref.lines) ? ref.lines : null;
      const start = typeof lines?.start === "number" ? lines.start : null;
      const end = typeof lines?.end === "number" ? lines.end : null;
      items.push(
        start !== null && end !== null
          ? `${rel}:${start}-${end}`
          : start !== null
            ? `${rel}:${start}`
            : rel,
      );
    } else if (ref.kind === "git_diff") {
      const paths = Array.isArray(ref.paths)
        ? ref.paths
            .filter((p): p is string => typeof p === "string" && p.trim().length > 0)
            .map((p) => toCleanRelativePath(p, workspaceRoot))
        : [];
      items.push(paths.length > 0 ? `git diff ${paths.join(", ")}` : "git diff");
    } else if (ref.kind === "image" && typeof ref.path === "string" && ref.path.trim()) {
      items.push(toCleanRelativePath(ref.path, workspaceRoot));
    } else if (ref.kind === "parent_history") {
      const mode = trimNonEmpty(ref.parent_history_mode) ?? "summary";
      items.push(`会话历史 (${mode})`);
    }
  }
  return items;
}

function extractDelegateSources(
  outputObj: Record<string, unknown> | null,
): ReadonlyArray<DelegateSourceItem> {
  if (!outputObj) return [];
  const nested = isRecord(outputObj.result) ? outputObj.result.sources : undefined;
  const rawList = Array.isArray(nested)
    ? nested
    : Array.isArray(outputObj.sources)
      ? outputObj.sources
      : [];
  const sources: Array<DelegateSourceItem> = [];
  for (const entry of rawList) {
    if (!isRecord(entry)) continue;
    const url = trimNonEmpty(entry.url);
    if (!url) continue;
    const title = trimNonEmpty(entry.title) ?? url;
    sources.push({ title, url });
  }
  return sources;
}

export function parseApiDelegateData(
  rawInput: unknown,
  rawOutput: unknown,
  options?: ParseApiDelegateOptions,
): ParsedApiDelegateData {
  const inputObj = unwrapToolObject(rawInput);
  const outputObj = unwrapToolObject(rawOutput);
  const taskObj = isRecord(inputObj?.task) ? inputObj.task : null;
  const govObj = isRecord(inputObj?.governance) ? inputObj.governance : null;
  const displayTitle = trimNonEmpty(taskObj?.display_title);
  const objective = trimNonEmpty(taskObj?.objective) ?? trimNonEmpty(inputObj?.prompt);
  const hasStatusQueryOnly = Boolean(isRecord(inputObj?.status_query) && !taskObj && !objective);

  const collapsedTitle = displayTitle
    ? `委派专家：${displayTitle}`
    : objective
      ? `委派专家：${truncateObjectiveHeading(objective)}`
      : hasStatusQueryOnly
        ? "查询专家任务进度"
        : "委派专家任务";
  const hasSpecificTitle = Boolean(displayTitle || objective || hasStatusQueryOnly);

  const purpose = trimNonEmpty(taskObj?.purpose) ?? trimNonEmpty(inputObj?.purpose);
  const access = trimNonEmpty(govObj?.access);
  const accessLabel = access === "workspace_write" ? "读写" : "只读";
  const purposeLabel = purpose === "research" || purpose === "compare_sources" ? "调研" : "分析";
  const headerCategory = `API 委派 · ${accessLabel}${purposeLabel}`;

  const resultObj = isRecord(outputObj?.result) ? outputObj.result : null;
  const rawStatus =
    trimNonEmpty(resultObj?.status) &&
    (outputObj?.stage === "finished" || outputObj?.stage === undefined)
      ? trimNonEmpty(resultObj?.status)
      : (trimNonEmpty(outputObj?.status) ?? trimNonEmpty(outputObj?.stage));
  const statusLabel = rawStatus ? (DELEGATE_STATUS_LABELS[rawStatus] ?? rawStatus) : null;
  const isFailedStatus = rawStatus !== null && FAILED_DELEGATE_STATUSES.has(rawStatus);
  const isWarningStatus = rawStatus !== null && WARNING_DELEGATE_STATUSES.has(rawStatus);
  const maxToolRounds = typeof govObj?.max_tool_rounds === "number" ? govObj.max_tool_rounds : null;
  const maxToolRoundsLabel = maxToolRounds !== null ? `最多 ${maxToolRounds} 轮` : null;
  const pollCount = options?.pollCount;
  const pollCountLabel =
    typeof pollCount === "number" && pollCount > 0 ? `已轮询 ${pollCount} 次` : null;
  const searchQuery = trimNonEmpty(taskObj?.search_query) ?? trimNonEmpty(inputObj?.searchQuery);
  const constraints = Array.isArray(taskObj?.constraints)
    ? taskObj.constraints.map(trimNonEmpty).filter((c): c is string => c !== null)
    : [];
  const resultSummary =
    trimNonEmpty(resultObj?.summary) ??
    trimNonEmpty(outputObj?.summary) ??
    trimNonEmpty(outputObj?.answerMarkdown);

  return {
    collapsedTitle,
    hasSpecificTitle,
    headerCategory,
    statusLabel,
    isFailedStatus,
    isWarningStatus,
    maxToolRoundsLabel,
    pollCountLabel,
    objective,
    searchQuery,
    constraints,
    contextRefs: formatContextRefs(inputObj?.context_refs, options?.workspaceRoot),
    resultSummary,
    sources: extractDelegateSources(outputObj),
  };
}

const ERROR_PREFIX_PATTERNS: ReadonlyArray<RegExp> = [
  /^\s*tool\s+call\s+error:\s*tool\s+call\s+failed\s+for\s+(?:`[^`]+`|'[^']+'|"[^"]+"|\S+)\s*(?:caused\s+by:\s*)?/i,
  /^\s*tool\s+call\s+failed\s+for\s+(?:`[^`]+`|'[^']+'|"[^"]+"|\S+)\s*(?:caused\s+by:\s*)?/i,
  /^\s*tool\s+call\s+error:\s*/i,
  /^\s*caused\s+by:\s*/i,
  /^\s*mcp\s+error:?\s*-?\d+:\s*/i,
  /^\s*mcp\s+error:\s*/i,
  /^\s*rpc\s+error:?\s*(?:code\s*=\s*\S+\s*desc\s*=\s*|-?\d+:\s*)?/i,
];

function unescapeFirstPass(text: string): string {
  return text.replace(/\\(r\\n|n|r|t|"|\\)/g, (_m, seq: string) => {
    if (seq === "r\\n" || seq === "n" || seq === "r") return "\n";
    if (seq === "t") return "  ";
    if (seq === '"') return '"';
    return "\\";
  });
}

function unescapeSecondPass(text: string): string {
  return text.replace(
    /((?<![A-Za-z0-9_])[A-Za-z]:\\[^\s"]*)|\\(r\\n|n|r|t|")/g,
    (full, winPath?: string, seq?: string) => {
      if (winPath) return winPath;
      if (seq === "r\\n" || seq === "n" || seq === "r") return "\n";
      if (seq === "t") return "  ";
      if (seq === '"') return '"';
      return full;
    },
  );
}

function extractNestedErrorJson(text: string): string | null {
  const parsed = tryParseJson(text);
  if (typeof parsed === "string") return parsed;
  if (!isRecord(parsed)) return null;
  if (typeof parsed.error === "string" && parsed.error.trim()) return parsed.error;
  if (
    isRecord(parsed.error) &&
    typeof parsed.error.message === "string" &&
    parsed.error.message.trim()
  ) {
    return parsed.error.message;
  }
  if (typeof parsed.message === "string" && parsed.message.trim()) return parsed.message;
  return null;
}

function unescapeEscapedText(text: string): string {
  const pass1 = unescapeFirstPass(text);
  return /\\(?:r\\n|n|r|t|")/.test(pass1) ? unescapeSecondPass(pass1) : pass1;
}

function stripErrorPrefixes(text: string): string {
  let current = text.trim();
  for (let i = 0; i < 5; i += 1) {
    let changed = false;
    for (const pattern of ERROR_PREFIX_PATTERNS) {
      const next = current.replace(pattern, "");
      if (next !== current && next.trim().length > 0) {
        current = next.trim();
        changed = true;
      }
    }
    if (!changed) break;
  }
  return current;
}

function normalizeAndStripErrorText(raw: string): string {
  let current = stripErrorPrefixes(raw.replace(/\r\n/g, "\n"));
  for (let round = 0; round < 3; round += 1) {
    const nested = extractNestedErrorJson(current);
    if (nested !== null && nested !== current) {
      current = stripErrorPrefixes(nested.replace(/\r\n/g, "\n"));
      continue;
    }
    break;
  }
  const unescaped = stripErrorPrefixes(unescapeEscapedText(current));
  const nestedAfter = extractNestedErrorJson(unescaped);
  const resolved =
    nestedAfter !== null ? stripErrorPrefixes(unescapeEscapedText(nestedAfter)) : unescaped;
  return resolved.trim() || raw.trim();
}

function extractRawErrorCandidate(
  rawOutput: unknown,
  explicitError?: string | null,
): string | null {
  if (typeof explicitError === "string" && explicitError.trim().length > 0) {
    return explicitError;
  }
  if (rawOutput === null || rawOutput === undefined) return null;
  const target =
    isRecord(rawOutput) && "_coopMcpApp" in rawOutput && "result" in rawOutput
      ? rawOutput.result
      : rawOutput;
  const isMcpErr = isRecord(target) && (target.isError === true || target.is_error === true);
  const obj = unwrapToolObject(target);
  if (obj) {
    const nestedErr = isRecord(obj.result) ? obj.result.error : undefined;
    const errVal = obj.error ?? nestedErr;
    if (typeof errVal === "string" && errVal.trim()) return errVal;
    if (isRecord(errVal) && typeof errVal.message === "string" && errVal.message.trim()) {
      return errVal.message;
    }
  }
  const plain = extractPlainTextFromMcp(target);
  if (plain && plain.trim()) {
    if (isMcpErr || /^(?:mcp\s+error|tool\s+call\s+error|rpc\s+error)\b/i.test(plain.trim())) {
      return plain;
    }
  }
  if (isMcpErr && isRecord(target)) return JSON.stringify(target);
  return null;
}

export function parseReadableToolError(
  rawOutput: unknown,
  explicitError?: string | null,
): ParsedToolError | null {
  const candidate = extractRawErrorCandidate(rawOutput, explicitError);
  if (!candidate || !candidate.trim()) return null;
  const cleaned = normalizeAndStripErrorText(candidate);
  const lines = cleaned
    .split("\n")
    .map((line) => line.replace(/\s+$/, ""))
    .filter((line) => line.trim().length > 0);
  if (lines.length === 0) return null;
  const first = lines[0]!.trim();
  if (first.endsWith(":") && first.length <= 40 && lines.length >= 2) {
    return {
      headline: `${first} ${lines[1]!.trim()}`,
      detailLines: lines.slice(2),
      rawText: cleaned,
    };
  }
  return { headline: first, detailLines: lines.slice(1), rawText: cleaned };
}

export function extractScalarBadges(input: unknown): ReadonlyArray<ScalarBadge> | null {
  if (!isPlainObject(input)) return null;
  const entries = Object.entries(input).filter(([, value]) => value !== undefined);
  if (entries.length < 1 || entries.length > 4) return null;
  const badges: Array<ScalarBadge> = [];
  for (const [key, value] of entries) {
    if (!key || key.length > 64 || /[\r\n]/.test(key)) return null;
    if (typeof value === "string") {
      if (value.length > 80 || /[\r\n]/.test(value)) return null;
      badges.push({ key, value: value === "" ? '""' : value });
    } else if (typeof value === "number") {
      if (!Number.isFinite(value)) return null;
      badges.push({ key, value: String(value) });
    } else if (typeof value === "boolean") {
      badges.push({ key, value: String(value) });
    } else if (value === null) {
      badges.push({ key, value: "null" });
    } else {
      return null;
    }
  }
  return badges;
}

const LOSSY_SCAN_REGEX = /"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/g;

function hasLossyJsonNumber(json: string): boolean {
  for (const [tok] of json.matchAll(LOSSY_SCAN_REGEX)) {
    if (tok.startsWith('"')) continue;
    const num = Number(tok);
    if (!Number.isFinite(num) || (Number.isInteger(num) && !Number.isSafeInteger(num))) return true;
  }
  return false;
}

function toPrettyJsonOrPlain(
  value: unknown,
): { readonly isJson: boolean; readonly text: string } | null {
  if (value === undefined) return null;
  if (typeof value === "string") {
    if (!value.trim()) return null;
    const trimmed = value.trim();
    const parsed = tryParseJson(trimmed);
    if (parsed !== undefined) {
      const pretty = hasLossyJsonNumber(trimmed) ? trimmed : JSON.stringify(parsed, null, 2);
      return { isJson: true, text: pretty };
    }
    return { isJson: false, text: value };
  }
  try {
    const serialized = JSON.stringify(value, null, 2);
    return serialized === undefined ? null : { isJson: true, text: serialized };
  } catch {
    return { isJson: false, text: String(value) };
  }
}

const JSON_TOKEN_REGEX =
  /(\s+)|("(?:\\.|[^"\\])*")(?=\s*:)|("(?:\\.|[^"\\])*")|(-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?)|(\b(?:true|false)\b)|(\bnull\b)|([{}[\]:,])/g;

function pushToken(
  out: Array<JsonToken>,
  kind: JsonSemanticKind,
  type: ClaudeTokClass,
  value: string,
) {
  if (value) out.push({ kind, type, value });
}

export function tokenizeSoftJson(value: unknown): ReadonlyArray<JsonToken> {
  const prepared = toPrettyJsonOrPlain(value);
  if (!prepared) return [];
  if (!prepared.isJson) return [{ kind: "plain", type: "plain", value: prepared.text }];
  const src = prepared.text;
  const tokens: Array<JsonToken> = [];
  let cursor = 0;
  for (const match of src.matchAll(JSON_TOKEN_REGEX)) {
    const idx = match.index ?? 0;
    if (idx > cursor) pushToken(tokens, "plain", "plain", src.slice(cursor, idx));
    if (match[1] !== undefined) pushToken(tokens, "whitespace", "plain", match[1]);
    else if (match[2] !== undefined) pushToken(tokens, "key", "flag", match[2]);
    else if (match[3] !== undefined) pushToken(tokens, "string", "str", match[3]);
    else if (match[4] !== undefined) pushToken(tokens, "number", "cmd", match[4]);
    else if (match[5] !== undefined) pushToken(tokens, "boolean", "cmd", match[5]);
    else if (match[6] !== undefined) pushToken(tokens, "null", "comment", match[6]);
    else if (match[7] !== undefined) pushToken(tokens, "punct", "op", match[7]);
    cursor = idx + match[0].length;
  }
  if (cursor < src.length) pushToken(tokens, "plain", "plain", src.slice(cursor));
  return tokens;
}

export function isSafeHttpUrl(url: string | null | undefined): boolean {
  return typeof url === "string" && /^https?:\/\//i.test(url.trim());
}

export function formatGenericToolHeader(toolName: string | null | undefined): string {
  const raw = toolName?.trim();
  if (!raw) return "工具调用";
  const mcpMatch = /^mcp__([^_]+(?:_[^_]+)*)__(.+)$/i.exec(raw);
  if (mcpMatch) return `MCP · ${mcpMatch[1]} / ${mcpMatch[2]}`;
  const dotIdx = raw.indexOf(".");
  if (dotIdx > 0 && dotIdx < raw.length - 1) {
    return `MCP · ${raw.slice(0, dotIdx)} / ${raw.slice(dotIdx + 1)}`;
  }
  return `工具 · ${raw}`;
}

export function formatGenericToolTitle(
  toolName: string | null | undefined,
  fileSearchPattern?: string | null,
  webSearchPatterns?: ReadonlyArray<string>,
): string {
  const filePat = fileSearchPattern?.trim();
  if (filePat) return `搜索文件：${filePat}`;
  const webPats = (webSearchPatterns ?? []).map((p) => p.trim()).filter(Boolean);
  if (webPats.length > 0) return `网页搜索：${webPats.join("、")}`;
  const raw = toolName?.trim();
  if (!raw) return "工具调用";
  const mcpMatch = /^mcp__([^_]+(?:_[^_]+)*)__(.+)$/i.exec(raw);
  if (mcpMatch) return `${mcpMatch[1]} · ${mcpMatch[2]}`;
  return raw;
}

export const TOOL_CARD_UI_LABELS = {
  copy: "复制",
  rawJson: "原始 JSON",
  structuredView: "结构化视图",
  loadingOutput: "正在加载输出…",
  fileSearchHeader: "文件搜索",
  webSearchHeader: "网页搜索",
  fallbackWebItem: "搜索结果",
} as const;

export function formatSearchQueryBadge(query: string): string {
  return `检索：${query}`;
}

export function formatSearchCountBadge(count: number): string {
  return `${count} 条结果`;
}

export function unwrapToolDisplayOutput(
  rawOutput: unknown,
): { readonly isJson: boolean; readonly value: unknown; readonly text: string } | null {
  if (rawOutput === undefined || rawOutput === null) return null;
  const target =
    isRecord(rawOutput) && "_coopMcpApp" in rawOutput && "result" in rawOutput
      ? rawOutput.result
      : rawOutput;
  if (target === undefined || target === null) return null;
  if (typeof target === "string") {
    const trimmed = target.trim();
    if (!trimmed) return null;
    if (tryParseJson(trimmed) !== undefined) {
      const pretty = hasLossyJsonNumber(trimmed)
        ? trimmed
        : JSON.stringify(tryParseJson(trimmed), null, 2);
      return { isJson: true, value: trimmed, text: pretty };
    }
    return { isJson: false, value: target, text: target };
  }
  if (isRecord(target)) {
    if (isRecord(target.structuredContent) && Object.keys(target.structuredContent).length > 0) {
      const text = JSON.stringify(target.structuredContent, null, 2);
      return { isJson: true, value: target.structuredContent, text };
    }
    if (Array.isArray(target.content)) {
      const plain = extractPlainTextFromMcp(target.content);
      return plain ? unwrapToolDisplayOutput(plain) : null;
    }
  }
  try {
    const serialized = JSON.stringify(target, null, 2);
    if (!serialized || serialized === "{}" || serialized === "[]") return null;
    return { isJson: true, value: target, text: serialized };
  } catch {
    const fallback = String(target);
    return fallback.trim() ? { isJson: false, value: fallback, text: fallback } : null;
  }
}
