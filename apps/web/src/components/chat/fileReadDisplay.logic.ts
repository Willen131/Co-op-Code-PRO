import { parseFileUrlHref, splitFilePathPosition } from "@coop-code/shared/fileLinks";
import {
  fileBasename,
  isWindowsAbsolutePath,
  stripSlashPrefixedWindowsDrive,
} from "@coop-code/shared/path";
import { dedupeToolFilePaths } from "@coop-code/shared/toolActivity";

import { formatWorkspaceRelativePath } from "../../filePathDisplay";

export const FILE_READ_UI_LABELS = {
  readFailedNoOutput: "读取失败，未返回文件内容",
  requestedPath: "路径",
  requestedRange: "行范围",
  requestedParams: "参数",
} as const;

export interface FileReadFailureParam {
  readonly key: string;
  readonly value: string;
}

export interface FileReadFailureDetails {
  readonly paths: ReadonlyArray<string>;
  readonly range: string | null;
  readonly params: ReadonlyArray<FileReadFailureParam>;
  readonly rawInputText: string | null;
  readonly hasContext: boolean;
}

export interface FileReadLine {
  readonly lineNumber: number;
  readonly text: string;
}

export interface ParseFileReadContentInput {
  readonly rawText: string | null | undefined;
  readonly filePath?: string | undefined;
  readonly workspaceRoot?: string | undefined;
  readonly startLine?: number | undefined;
  readonly endLine?: number | undefined;
  readonly extraFileCount?: number | undefined;
}

export interface ParsedFileReadContent {
  readonly cleanPath: string;
  readonly shortPath: string;
  readonly collapsedTitle: string;
  readonly rangeBadge: string | null;
  readonly startLine: number | undefined;
  readonly endLine: number | undefined;
  readonly totalLines: number | undefined;
  readonly lines: ReadonlyArray<FileReadLine>;
  readonly copyText: string;
}

export interface DeriveThinkingSummaryOptions {
  readonly active?: boolean | undefined;
  readonly durationSeconds?: number | null | undefined;
}

export interface ThinkingSummary {
  readonly title: string;
  readonly cleanMarkdown: string;
}

const FILE_OPEN_TAG_RE = /^<file(?:\s+([^>]*))?>$/i;
const FILE_PATH_ATTR_RE = /\bpath=(?:"([^"]+)"|'([^']+)')/i;
const FILE_CLOSE_TAG_RE = /^<\/file>$/i;
const TIMESTAMP_META_RE = /^(?:Created|Completed)\s+At:\s+\d{4}-\d{2}-\d{2}T\S+$/i;
const RANGE_HEADER_RE =
  /^\s*[([]?\s*(?:Showing\s+lines?|Lines?)\s+(\d+)\s*(?:[-–—]|to)\s*(\d+)(?:\s+of\s+(\d+))?(?:\s+[^)\]\r\n]*)?[)\]]?\s*$/i;
const EOF_TOTAL_RE = /^\(\s*End\s+of\s+file\s*[-–—]\s*total\s+(\d+)\s+lines?\s*\)$/i;

const COLON_LINE_RE = /^\s*(\d+):(?: (.*)|$)/;
const PIPE_LINE_RE = /^\s*(\d+)\s*\|(?: (.*)|$)/;
const ARROW_LINE_RE = /^\s*(\d+)→(.*)$/;
const TAB_LINE_RE = /^\s*(\d+)\t(.*)$/;

function isRawAbsolutePathHeader(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed || trimmed.startsWith("//") || trimmed.startsWith("/*")) return false;
  if (/^\/+[A-Za-z]:[\\/][^\r\n]+$/.test(trimmed)) return true;
  if (/^[A-Za-z]:[\\/][^\r\n]+$/.test(trimmed)) return true;
  if (/^\\\\[^\\/\r\n]+[\\/][^\r\n]+$/.test(trimmed)) return true;
  if (
    /^\/(?:Users|home|workspace|workspaces|root|var|tmp|opt|etc|mnt|Volumes|private|srv)\/[^\r\n]+$/.test(
      trimmed,
    )
  ) {
    return true;
  }
  return /^\/[\w.@+-]+(?:\/[\w.@+\s\u4e00-\u9fff-]+)+\.[A-Za-z0-9]+(?::\d+(?:-\d+)?)?$/.test(
    trimmed,
  );
}

const HASH_POSITION_SUFFIX_RE = /(#L\d+(?:C\d+|-L?\d+)?)$/i;

function unwrapFilePathForDisplay(rawPath: string): {
  readonly path: string;
  readonly hash: string;
} {
  const unquoted = rawPath
    .trim()
    .replace(/^(["'\x60])([\s\S]*)\1$/u, "$2")
    .trim();
  const parsedUri = parseFileUrlHref(unquoted);
  if (parsedUri) {
    let decoded = parsedUri.path;
    try {
      decoded = decodeURIComponent(decoded);
    } catch {
      // Keep literal percent sequences from malformed file URIs.
    }
    return { path: decoded, hash: parsedUri.hash };
  }
  const hashMatch = HASH_POSITION_SUFFIX_RE.exec(unquoted);
  if (hashMatch?.[1]) {
    return {
      path: unquoted.slice(0, -hashMatch[1].length),
      hash: hashMatch[1],
    };
  }
  return { path: unquoted, hash: "" };
}

function cleanWorkspacePath(rawPath: string, workspaceRoot: string | undefined) {
  const trimmed = rawPath.trim();
  if (!trimmed) {
    return { cleanPath: "", shortPath: "" };
  }
  const unwrapped = unwrapFilePathForDisplay(trimmed);
  const normalizedSlashes = stripSlashPrefixedWindowsDrive(unwrapped.path.replaceAll("\\", "/"));
  const pos = splitFilePathPosition(normalizedSlashes, unwrapped.hash);
  const cleanRoot = workspaceRoot?.trim()
    ? stripSlashPrefixedWindowsDrive(workspaceRoot.trim())
    : undefined;
  let cleanPath = formatWorkspaceRelativePath(pos.path, cleanRoot).replace(/^\.\/+/, "");
  if (cleanRoot) {
    const normalizedRoot = cleanRoot.replaceAll("\\", "/").replace(/\/+$/, "");
    const rootLabel = fileBasename(normalizedRoot);
    if (rootLabel) {
      const prefix = `${rootLabel}/`;
      const matchesPrefix = isWindowsAbsolutePath(normalizedRoot)
        ? cleanPath.toLowerCase().startsWith(prefix.toLowerCase())
        : cleanPath.startsWith(prefix);
      if (matchesPrefix && cleanPath.length > prefix.length) {
        cleanPath = cleanPath.slice(prefix.length);
      }
    }
  }
  const segments = cleanPath
    .split("/")
    .filter(
      (seg, idx, arr) =>
        seg.length > 0 && !(idx === 0 && arr.length > 1 && /^[A-Za-z]:$/.test(seg)),
    );
  const base = segments.at(-1) ?? fileBasename(cleanPath);
  const lastTwo = segments.length >= 2 ? `${segments.at(-2)}/${base}` : base;
  const shortPath = Array.from(lastTwo).length > 38 ? base : lastTwo;
  return {
    cleanPath,
    shortPath,
    ...(pos.line !== undefined ? { posStartLine: pos.line } : {}),
    ...(pos.endLine !== undefined ? { posEndLine: pos.endLine } : {}),
  };
}

function matchAnyNumberedLine(line: string): boolean {
  return (
    COLON_LINE_RE.test(line) ||
    PIPE_LINE_RE.test(line) ||
    ARROW_LINE_RE.test(line) ||
    TAB_LINE_RE.test(line)
  );
}

function parseBodyLines(
  bodyLines: ReadonlyArray<string>,
  fallbackStartLine: number,
): ReadonlyArray<FileReadLine> {
  if (bodyLines.length === 0) return [];
  const patterns = [ARROW_LINE_RE, PIPE_LINE_RE, TAB_LINE_RE, COLON_LINE_RE];
  for (const regex of patterns) {
    const parsed: Array<FileReadLine> = [];
    let prevLine = 0;
    let valid = true;
    for (const rawLine of bodyLines) {
      const match = regex.exec(rawLine);
      if (!match?.[1]) {
        valid = false;
        break;
      }
      const lineNumber = Number.parseInt(match[1], 10);
      if (!Number.isFinite(lineNumber) || lineNumber < 1 || lineNumber < prevLine) {
        valid = false;
        break;
      }
      prevLine = lineNumber;
      parsed.push({ lineNumber, text: match[2] ?? "" });
    }
    if (valid) return parsed;
  }
  return bodyLines.map((text, index) => ({
    lineNumber: fallbackStartLine + index,
    text,
  }));
}

export function parseFileReadContent(input: ParseFileReadContentInput): ParsedFileReadContent {
  const normalized = (input.rawText ?? "").replace(/\r\n?/g, "\n");
  const rawLines = normalized.length > 0 ? normalized.split("\n") : [];
  if (normalized.endsWith("\n") && rawLines.at(-1) === "") {
    rawLines.pop();
  }

  let start = 0;
  let end = rawLines.length;
  let fallbackPath = "";
  let strippedPathHeader = false;
  let hadFileTag = false;
  let headerStart: number | undefined;
  let headerEnd: number | undefined;
  let headerTotal: number | undefined;

  while (start < end) {
    const trimmed = rawLines[start]!.trim();
    if (
      !trimmed &&
      start + 1 < end &&
      (FILE_OPEN_TAG_RE.test(rawLines[start + 1]!.trim()) ||
        TIMESTAMP_META_RE.test(rawLines[start + 1]!.trim()))
    ) {
      start += 1;
      continue;
    }
    const openTagMatch = FILE_OPEN_TAG_RE.exec(trimmed);
    if (openTagMatch) {
      hadFileTag = true;
      const attrMatch = openTagMatch[1] ? FILE_PATH_ATTR_RE.exec(openTagMatch[1]) : null;
      const tagPath = attrMatch?.[1] ?? attrMatch?.[2];
      if (tagPath && !fallbackPath) fallbackPath = tagPath;
      start += 1;
      continue;
    }
    if (TIMESTAMP_META_RE.test(trimmed)) {
      start += 1;
      continue;
    }
    const rangeMatch = RANGE_HEADER_RE.exec(trimmed);
    if (rangeMatch?.[1] && rangeMatch[2]) {
      headerStart = Number.parseInt(rangeMatch[1], 10);
      headerEnd = Number.parseInt(rangeMatch[2], 10);
      if (rangeMatch[3]) headerTotal = Number.parseInt(rangeMatch[3], 10);
      start += 1;
      continue;
    }
    if (!strippedPathHeader && isRawAbsolutePathHeader(trimmed)) {
      strippedPathHeader = true;
      if (!fallbackPath) fallbackPath = trimmed;
      start += 1;
      continue;
    }
    if (start > 0 && !trimmed && start + 1 < end && matchAnyNumberedLine(rawLines[start + 1]!)) {
      start += 1;
      continue;
    }
    break;
  }

  if (end > start && FILE_CLOSE_TAG_RE.test(rawLines[end - 1]!.trim())) {
    hadFileTag = true;
    end -= 1;
  }
  const eofMatch = end > start ? EOF_TOTAL_RE.exec(rawLines[end - 1]!.trim()) : null;
  if (eofMatch?.[1]) {
    headerTotal ??= Number.parseInt(eofMatch[1], 10);
    end -= 1;
  }
  if ((hadFileTag || eofMatch) && end > start && rawLines[end - 1] === "") {
    const remaining = rawLines.slice(start, end - 1);
    if (remaining.length > 0 && remaining.every(matchAnyNumberedLine)) {
      end -= 1;
    }
  }

  const pathInfo = cleanWorkspacePath(input.filePath?.trim() || fallbackPath, input.workspaceRoot);
  const startLine = input.startLine ?? headerStart ?? pathInfo.posStartLine;
  const endLine = input.endLine ?? headerEnd ?? pathInfo.posEndLine;
  const totalLines = headerTotal;
  const lines = parseBodyLines(rawLines.slice(start, end), startLine ?? 1);
  const copyText = lines.map((line) => line.text).join("\n");
  const extraCount =
    input.extraFileCount !== undefined && input.extraFileCount > 0 ? input.extraFileCount : 0;

  const collapsedTitle = !pathInfo.shortPath
    ? extraCount > 0
      ? `读取 ${extraCount + 1} 个文件`
      : "读取文件"
    : extraCount > 0
      ? `读取 ${pathInfo.shortPath} 等 ${extraCount + 1} 个文件`
      : startLine !== undefined && endLine !== undefined
        ? `读取 ${pathInfo.shortPath} (第 ${startLine}–${endLine} 行)`
        : `读取 ${pathInfo.shortPath}`;

  const rangeBadge =
    startLine !== undefined && endLine !== undefined && totalLines !== undefined
      ? `${startLine}–${endLine} / 共 ${totalLines} 行`
      : startLine !== undefined && endLine !== undefined
        ? `第 ${startLine}–${endLine} 行`
        : totalLines !== undefined
          ? `共 ${totalLines} 行`
          : lines.length > 0
            ? `共 ${lines.length} 行`
            : null;

  return {
    cleanPath: pathInfo.cleanPath,
    shortPath: pathInfo.shortPath,
    collapsedTitle,
    rangeBadge,
    startLine,
    endLine,
    totalLines,
    lines,
    copyText,
  };
}

const READ_PATH_PARAM_KEYS = new Set([
  "path",
  "Path",
  "TargetFile",
  "targetFile",
  "AbsolutePath",
  "absolutePath",
  "filePath",
  "file_path",
  "file",
  "skillPath",
  "skill_path",
  "relativePath",
  "filename",
  "fileName",
  "paths",
  "locations",
]);

function asPlainRecord(value: unknown): Record<string, unknown> | undefined {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

function unwrapFailureInputRecord(rawInput: unknown): Record<string, unknown> | undefined {
  const record = asPlainRecord(rawInput);
  if (!record) return undefined;
  const nested = asPlainRecord(record.rawInput) ?? asPlainRecord(record.input);
  if (nested && Object.keys(nested).length > 0) {
    return nested;
  }
  return record;
}

function formatParamValue(value: unknown): string | null {
  if (value === undefined) return null;
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value) ?? String(value);
  } catch {
    return String(value);
  }
}

export function deriveFileReadFailureDetails(input: {
  readonly filePath?: string | undefined;
  readonly filePaths?: ReadonlyArray<string> | undefined;
  readonly workspaceRoot?: string | undefined;
  readonly startLine?: number | undefined;
  readonly endLine?: number | undefined;
  readonly rawInput?: unknown;
}): FileReadFailureDetails {
  const rawPaths = [...(input.filePaths ?? []), ...(input.filePath ? [input.filePath] : [])];
  const dedupedRawPaths = dedupeToolFilePaths(rawPaths, { workspaceRoot: input.workspaceRoot });
  const paths: string[] = [];
  const seenDisplayPaths = new Set<string>();
  for (const raw of dedupedRawPaths) {
    const cleaned = cleanWorkspacePath(raw, input.workspaceRoot).cleanPath || raw;
    if (!cleaned || seenDisplayPaths.has(cleaned)) continue;
    seenDisplayPaths.add(cleaned);
    paths.push(cleaned);
  }

  const range =
    input.startLine !== undefined && input.endLine !== undefined
      ? `${input.startLine}–${input.endLine}`
      : input.startLine !== undefined
        ? `${input.startLine}+`
        : input.endLine !== undefined
          ? `1–${input.endLine}`
          : null;

  const params: Array<FileReadFailureParam> = [];
  let rawInputText: string | null = null;
  const inputRecord = unwrapFailureInputRecord(input.rawInput);
  if (inputRecord) {
    for (const [key, value] of Object.entries(inputRecord)) {
      if (paths.length > 0 && READ_PATH_PARAM_KEYS.has(key)) continue;
      const formatted = formatParamValue(value);
      if (formatted === null) continue;
      params.push({ key, value: formatted });
    }
  } else if (typeof input.rawInput === "string") {
    const trimmed = input.rawInput.trim();
    if (trimmed) rawInputText = trimmed;
  } else if (Array.isArray(input.rawInput) && input.rawInput.length > 0) {
    rawInputText = formatParamValue(input.rawInput);
  }

  return {
    paths,
    range,
    params,
    rawInputText,
    hasContext: paths.length > 0 || range !== null || params.length > 0 || rawInputText !== null,
  };
}

function truncateCodePoints(text: string, maxChars: number): string {
  const chars = Array.from(text);
  if (chars.length <= maxChars) return text;
  return `${chars
    .slice(0, Math.max(1, maxChars - 1))
    .join("")
    .trimEnd()}…`;
}

function extractFirstSentence(cleanMarkdown: string): string {
  let inFence = false;
  for (const rawLine of cleanMarkdown.split("\n")) {
    const trimmed = rawLine.trim();
    if (/^(?:```|~~~)/.test(trimmed)) {
      inFence = !inFence;
      continue;
    }
    if (inFence || !trimmed || /^(?:---+|\*\*\*+|___+)$/.test(trimmed)) {
      continue;
    }
    const stripped = trimmed
      .replace(/^#{1,6}\s+/, "")
      .replace(/^>\s*/, "")
      .replace(/^(?:[-*+]|\d+[.)])\s+/, "")
      .replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1")
      .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
      .replace(/`([^`]+)`/g, "$1")
      .replace(/(\*\*|__|~~)(.*?)\1/g, "$2")
      .replace(/(\*|_)(.*?)\1/g, "$2")
      .replace(/\s+/g, " ")
      .trim();
    if (!stripped) continue;
    const sentenceMatch = /^(.+?)(?:[。！？；]|[.!?](?=\s|$))/.exec(stripped);
    const candidate = (sentenceMatch?.[1] ?? stripped)
      .replace(/[:：,，、.。!！?？;；]+$/, "")
      .trim();
    if (candidate) return candidate;
  }
  return "";
}

export function deriveThinkingSummary(
  markdown: string | null | undefined,
  options?: DeriveThinkingSummaryOptions,
): ThinkingSummary {
  const cleanMarkdown = (markdown ?? "").replace(/\r\n?/g, "\n").trim();
  const firstSentence = cleanMarkdown ? extractFirstSentence(cleanMarkdown) : "";

  let summaryTitle = "已思考";
  if (options?.active) {
    summaryTitle = firstSentence ? truncateCodePoints(firstSentence, 36) : "思考中…";
  } else if (
    options?.durationSeconds != null &&
    Number.isFinite(options.durationSeconds) &&
    options.durationSeconds >= 1
  ) {
    summaryTitle = `已思考 ${Math.round(options.durationSeconds)} 秒`;
  } else if (firstSentence) {
    summaryTitle = truncateCodePoints(`已思考 · ${firstSentence}`, 36);
  }

  return {
    title: summaryTitle,
    cleanMarkdown,
  };
}
