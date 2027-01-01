import type { ToolLifecycleItemType } from "@coop-code/contracts";
import {
  extractPlanPayload,
  formatPlanToolSummary,
  isPlanManagementToolName,
  parsePlanRecord,
} from "./planToolNormalizer.ts";

function asRecord(value: unknown): Record<string, unknown> | undefined {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

function asTrimmedString(value: unknown): string | undefined {
  if (typeof value !== "string") {
    return undefined;
  }
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

function claudeSkillInvocation(
  toolName: string | null | undefined,
  input: unknown,
): { readonly name: string; readonly args: string | undefined } | undefined {
  if (toolName !== "Skill") return undefined;
  const record = asRecord(input);
  const name = asTrimmedString(record?.skill);
  return name === undefined ? undefined : { name, args: asTrimmedString(record?.args) };
}

function isJavaScriptReplTool(toolName: string | null | undefined): boolean {
  return toolName === "js" || toolName === "cua_repl.js" || toolName === "node_repl.js";
}

export const COMPUTER_USE_TOOL_SOURCE = {
  key: "computer-use",
  name: "Computer Use",
  kind: "computer",
} as const;

export function dynamicToolSurface(toolName: string | null | undefined, input: unknown) {
  if (toolName === "cua_repl.js") return "computer" as const;
  const code = asRecord(input)?.code;
  return isJavaScriptReplTool(toolName) &&
    typeof code === "string" &&
    (/\bsky\s*\./u.test(code) || /["']@oai\/sky["']/u.test(code))
    ? ("computer" as const)
    : undefined;
}

export type DynamicToolTitle =
  | { readonly kind: "title"; readonly title: string }
  | { readonly kind: "computer-use" }
  | { readonly kind: "run-javascript" }
  | { readonly kind: "skill"; readonly name: string };

export function describeDynamicToolTitle(
  toolName: string | null | undefined,
  input: unknown,
  retainedTitle?: string | null,
): DynamicToolTitle | undefined {
  const planPayload = extractPlanPayload({
    toolName,
    title: retainedTitle,
    input,
  });
  if (planPayload) {
    return { kind: "title", title: planPayload.toolSummary };
  }
  if (isPlanManagementToolName(toolName) || isPlanManagementToolName(retainedTitle)) {
    const record = parsePlanRecord(input);
    const explicitSummary =
      asTrimmedString(record?.toolSummary) ??
      asTrimmedString(record?.summary) ??
      asTrimmedString(record?.explanation) ??
      asTrimmedString(record?.subject) ??
      asTrimmedString(record?.title);
    return { kind: "title", title: explicitSummary ?? formatPlanToolSummary([]) };
  }
  if (isJavaScriptReplTool(toolName)) {
    const title = asTrimmedString(retainedTitle);
    const meaningfulTitle =
      title && title.toLowerCase() !== "js" && title.toLowerCase() !== toolName?.toLowerCase()
        ? title
        : undefined;
    const shown = asTrimmedString(asRecord(input)?.title) ?? meaningfulTitle;
    if (shown) return { kind: "title", title: shown };
    return dynamicToolSurface(toolName, input) === "computer"
      ? { kind: "computer-use" }
      : { kind: "run-javascript" };
  }
  const skill = detectSkillToolInvocation({ toolName, input, title: retainedTitle });
  return skill === undefined ? undefined : { kind: "skill", name: skill.name };
}

export function dynamicToolTitle(
  toolName: string | null | undefined,
  input: unknown,
  retainedTitle?: string | null,
): string | undefined {
  const title = describeDynamicToolTitle(toolName, input, retainedTitle);
  switch (title?.kind) {
    case undefined:
      return undefined;
    case "title":
      return title.title;
    case "computer-use":
      return "Computer use";
    case "run-javascript":
      return "Run JavaScript";
    case "skill":
      return `Skill: ${title.name}`;
  }
}

function recordHasKeys(
  value: Record<string, unknown> | undefined,
): value is Record<string, unknown> {
  return value !== undefined && Object.keys(value).length > 0;
}

function normalizeCommandValue(value: unknown): string | undefined {
  const direct = asTrimmedString(value);
  if (direct) {
    return direct;
  }
  if (!Array.isArray(value)) {
    return undefined;
  }
  const parts: string[] = [];
  for (const entry of value) {
    const part = asTrimmedString(entry);
    if (part !== undefined) {
      parts.push(part);
    }
  }
  return parts.length > 0 ? parts.join(" ") : undefined;
}

function stripTrailingExitCode(value: string | undefined): string | undefined {
  const trimmed = value?.trim();
  if (!trimmed) {
    return undefined;
  }
  const match = /^(?<output>[\s\S]*?)(?:\s*<exited with exit code \d+>)\s*$/iu.exec(trimmed);
  const output = match?.groups?.output?.trim() ?? trimmed;
  return output.length > 0 ? output : undefined;
}

function extractCommandFromTitle(title: string | undefined): string | undefined {
  if (!title) {
    return undefined;
  }
  const backtickMatch = /`([^`]+)`/u.exec(title);
  return backtickMatch?.[1]?.trim() || undefined;
}

function extractToolCommand(data: Record<string, unknown> | undefined, title: string | undefined) {
  const item = asRecord(data?.item);
  const itemInput = asRecord(item?.input);
  const itemResult = asRecord(item?.result);
  const rawInput = asRecord(data?.rawInput);
  const candidates = [
    normalizeCommandValue(item?.command),
    normalizeCommandValue(itemInput?.command),
    normalizeCommandValue(itemResult?.command),
    normalizeCommandValue(data?.command),
    normalizeCommandValue(rawInput?.command),
  ];
  const direct = candidates.find((candidate) => candidate !== undefined);
  if (direct) {
    return direct;
  }
  const executable = asTrimmedString(rawInput?.executable);
  const args = normalizeCommandValue(rawInput?.args);
  if (executable && args) {
    return `${executable} ${args}`;
  }
  if (executable) {
    return executable;
  }
  return extractCommandFromTitle(title);
}

const PATH_KEYS = [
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
  "newPath",
  "oldPath",
] as const;

export interface ToolFilePathOptions {
  readonly workspaceRoot?: string | null | undefined;
}

const TOOL_PATH_LINE_SUFFIX = /(?:#l\d+(?:c\d+|-l?\d+)?|:\d+(?::\d+|-\d+)?)$/iu;

function stripOuterQuotes(value: string): string {
  return value.replace(/^(["'\x60])([\s\S]*)\1$/u, "$2").trim();
}

function decodeFileUriPath(value: string): string {
  if (!/^file:\/\//iu.test(value)) {
    return value;
  }
  let decoded = value.slice(7).replace(/^localhost\//iu, "/");
  try {
    decoded = decodeURIComponent(decoded);
  } catch {
    // Providers sometimes emit literal percent signs in file URIs.
  }
  decoded = decoded.replaceAll("\\", "/");
  if (!decoded.startsWith("/") && !/^[a-z]:\//iu.test(decoded)) {
    decoded = "//" + decoded;
  }
  return decoded.replace(/^\/+([a-z]:\/)/iu, "$1");
}

function collapsePathSegments(path: string): string {
  const root = /^(?:\/\/(?=[^/])|\/|[a-z]:\/|~\/)/iu.exec(path)?.[0] ?? "";
  const segments: string[] = [];
  const protectedSegments = root === "//" ? 2 : 0;
  for (const segment of path.slice(root.length).split("/")) {
    if (!segment || segment === ".") continue;
    if (segment === "..") {
      if (segments.length > protectedSegments && segments.at(-1) !== "..") segments.pop();
      else if (!root) segments.push(segment);
    } else {
      segments.push(segment);
    }
  }
  return root + segments.join("/");
}

function isWindowsPathLike(path: string): boolean {
  return /^[a-z]:(?:\/|$)|^\/\//iu.test(path);
}

function normalizeWorkspaceRoot(workspaceRoot: string | null | undefined): string | undefined {
  const trimmed = asTrimmedString(workspaceRoot);
  if (!trimmed) return undefined;
  let value = decodeFileUriPath(stripOuterQuotes(trimmed)).replaceAll("\\", "/");
  value = value
    .replace(/^\/+([a-z]:(?:\/|$))/iu, "$1")
    .replace(/^(?:\$home|%userprofile%|\$env:userprofile)\//iu, "~/");
  const collapsed = collapsePathSegments(value);
  if (!collapsed) return undefined;
  return collapsed === "/" || /^[a-z]:\/$/iu.test(collapsed)
    ? collapsed
    : collapsed.replace(/\/+$/u, "");
}

export function normalizeToolFilePathKey(rawPath: string, options?: ToolFilePathOptions): string {
  let value = stripOuterQuotes(rawPath.trim().replace(TOOL_PATH_LINE_SUFFIX, ""))
    .replace(TOOL_PATH_LINE_SUFFIX, "")
    .replaceAll("\\", "/");
  value = decodeFileUriPath(value)
    .replace(TOOL_PATH_LINE_SUFFIX, "")
    .replace(/^\/+([a-z]:(?:\/|$))/iu, "$1")
    .replace(/^(?:\$home|%userprofile%|\$env:userprofile)\//iu, "~/");

  const normalizedRoot = normalizeWorkspaceRoot(options?.workspaceRoot);
  const isRelative =
    value.length > 0 &&
    !value.startsWith("/") &&
    !value.startsWith("~/") &&
    value !== "~" &&
    !/^[a-z]:(?:\/|$)/iu.test(value);
  if (isRelative && normalizedRoot) {
    const prefix = normalizedRoot.endsWith("/") ? normalizedRoot : `${normalizedRoot}/`;
    value = `${prefix}${value}`;
  }
  const collapsed = collapsePathSegments(value);
  const caseInsensitive =
    isWindowsPathLike(collapsed) ||
    (normalizedRoot !== undefined && isWindowsPathLike(normalizedRoot));
  return caseInsensitive ? collapsed.toLowerCase() : collapsed;
}

function formatReadableToolFilePath(rawPath: string): string {
  const unquoted = stripOuterQuotes(rawPath.trim());
  if (/^file:\/\//iu.test(unquoted)) {
    return decodeFileUriPath(unquoted);
  }
  if (/^\/+[a-z]:[\\/]/iu.test(unquoted)) {
    return unquoted.replace(/^\/+([a-z]:[\\/])/iu, "$1");
  }
  return unquoted;
}

function toolFilePathReadabilityScore(rawPath: string, normalizedRoot: string | undefined): number {
  const trimmed = rawPath.trim();
  const unquoted = stripOuterQuotes(trimmed);
  let score = 0;
  if (/^file:\/\//iu.test(trimmed)) score -= 100;
  if (unquoted !== trimmed) score -= 40;
  if (/^\/+[a-z]:[\\/]/iu.test(unquoted)) score -= 25;
  if (TOOL_PATH_LINE_SUFFIX.test(unquoted)) score -= 15;
  const slashNormalized = unquoted.replaceAll("\\", "/");
  if (
    /^\.\.?\/|\/\.\.?\/|\/\.\.?$/u.test(slashNormalized) ||
    (!/^file:\/\//iu.test(trimmed) && slashNormalized.slice(2).includes("//"))
  ) {
    score -= 10;
  }
  const isRelative =
    !/^file:\/\//iu.test(trimmed) &&
    !slashNormalized.startsWith("/") &&
    !slashNormalized.startsWith("~/") &&
    !/^[a-z]:(?:\/|$)/iu.test(slashNormalized) &&
    !slashNormalized.startsWith("../");
  if (normalizedRoot && isRelative) score += 20;
  if (/^[A-Z]:/u.test(unquoted)) score += 2;
  const bodyWithoutDrive = slashNormalized.replace(/^[a-z]:/iu, "");
  if (/[A-Z]/u.test(bodyWithoutDrive)) score += 6;
  if (!unquoted.includes("\\")) score += 1;
  return score;
}

interface DedupPathEntry {
  readonly index: number;
  raw: string;
  score: number;
}

function addDedupedPath(
  candidate: string,
  paths: string[],
  seen: Map<string, DedupPathEntry>,
  options: ToolFilePathOptions | undefined,
  normalizedRoot: string | undefined,
): void {
  const key = normalizeToolFilePathKey(candidate, options);
  if (!key) return;
  const formatted = formatReadableToolFilePath(candidate);
  const score = toolFilePathReadabilityScore(candidate, normalizedRoot);
  const existing = seen.get(key);
  if (existing) {
    const existingSkill = parseSkillFilePath(existing.raw, { allowDisabledSuffix: true });
    const candidateSkill = parseSkillFilePath(candidate, { allowDisabledSuffix: true });
    if (existingSkill?.isKnownSkillsLayout && !candidateSkill?.isKnownSkillsLayout) {
      return;
    }
    if (score > existing.score) {
      existing.raw = candidate;
      existing.score = score;
      paths[existing.index] = formatted;
    }
    return;
  }
  if (paths.length >= 8) return;
  seen.set(key, { index: paths.length, raw: candidate, score });
  paths.push(formatted);
}

export function dedupeToolFilePaths(
  candidates: ReadonlyArray<string>,
  options?: ToolFilePathOptions,
): string[] {
  const paths: string[] = [];
  const seen = new Map<string, DedupPathEntry>();
  const normalizedRoot = normalizeWorkspaceRoot(options?.workspaceRoot);
  for (const raw of candidates) {
    const candidate = asTrimmedString(raw);
    if (!candidate) continue;
    addDedupedPath(candidate, paths, seen, options, normalizedRoot);
  }
  return paths;
}

function collectPaths(
  value: unknown,
  paths: string[],
  seen: Map<string, DedupPathEntry>,
  depth: number,
  options: ToolFilePathOptions | undefined,
  normalizedRoot: string | undefined,
): void {
  if (depth > 4) {
    return;
  }
  if (Array.isArray(value)) {
    for (const entry of value) {
      collectPaths(entry, paths, seen, depth + 1, options, normalizedRoot);
    }
    return;
  }
  const record = asRecord(value);
  if (!record) {
    return;
  }
  for (const key of PATH_KEYS) {
    const candidate = asTrimmedString(record[key]);
    if (!candidate) {
      continue;
    }
    addDedupedPath(candidate, paths, seen, options, normalizedRoot);
  }
  if (Array.isArray(record.paths)) {
    for (const entry of record.paths) {
      const candidate = asTrimmedString(entry);
      if (!candidate) continue;
      addDedupedPath(candidate, paths, seen, options, normalizedRoot);
    }
  }
  for (const nestedKey of ["rawInput", "input", "item", "locations", "result", "data", "changes"]) {
    if (!(nestedKey in record)) {
      continue;
    }
    collectPaths(record[nestedKey], paths, seen, depth + 1, options, normalizedRoot);
  }
}

export function collectToolFilePaths(data: unknown, options?: ToolFilePathOptions): string[] {
  const paths: string[] = [];
  const seen = new Map<string, DedupPathEntry>();
  collectPaths(data, paths, seen, 0, options, normalizeWorkspaceRoot(options?.workspaceRoot));
  return paths;
}

const SKILL_LINE_SUFFIX = /(?:#l\d+(?:-l?\d+)?|:\d+(?:-\d+)?)$/iu;

export function normalizeSkillFilePath(rawPath: string): string {
  let path = rawPath
    .trim()
    .replace(SKILL_LINE_SUFFIX, "")
    .replace(/^(["'\x60])([\s\S]*)\1$/u, "$2")
    .trim()
    .replaceAll("\\", "/");
  if (/^file:\/\//iu.test(path)) {
    path = path.slice(7).replace(/^localhost\//iu, "/");
    try {
      path = decodeURIComponent(path).replaceAll("\\", "/");
    } catch {
      // Providers sometimes send literal percent signs in file URIs.
    }
    if (!path.startsWith("/") && !/^[a-z]:\//iu.test(path)) path = "//" + path;
  }
  path = path
    .toLowerCase()
    .replace(/^\/([a-z]:\/)/u, "$1")
    .replace(SKILL_LINE_SUFFIX, "")
    .replace(/^(?:\$home|%userprofile%|\$env:userprofile)\//u, "~/");

  const root = /^(?:\/\/(?=[^/])|\/|[a-z]:\/|~\/)/u.exec(path)?.[0] ?? "";
  const segments: string[] = [];
  const protectedSegments = root === "//" ? 2 : 0;
  for (const segment of path.slice(root.length).split("/")) {
    if (!segment || segment === ".") continue;
    if (segment === "..") {
      if (segments.length > protectedSegments && segments.at(-1) !== "..") segments.pop();
      else if (!root) segments.push(segment);
    } else {
      segments.push(segment);
    }
  }
  return root + segments.join("/");
}

export interface ParsedSkillFilePath {
  readonly normalizedPath: string;
  readonly skillDirName: string;
  readonly inferredName: string;
  readonly isKnownSkillsLayout: boolean;
  readonly isDisabledFile: boolean;
  readonly pluginName?: string;
}

export function parseSkillFilePath(
  rawPath: string,
  options?: { readonly allowDisabledSuffix?: boolean },
): ParsedSkillFilePath | undefined {
  const normalizedPath = normalizeSkillFilePath(rawPath);
  const parts = normalizedPath.split("/");
  const basename = parts.at(-1);
  const isDisabledFile = basename === "skill.md.coop-disabled";
  if (basename !== "skill.md" && !(isDisabledFile && options?.allowDisabledSuffix))
    return undefined;
  const skillDirName = parts.at(-2);
  if (!skillDirName || /^(?:[a-z]:|~|\.{1,2}|skills)$/u.test(skillDirName)) return undefined;
  const isKnownSkillsLayout = parts.at(-3) === "skills";
  const pluginName = isKnownSkillsLayout && parts.at(-5) === "plugins" ? parts.at(-4) : undefined;
  return {
    normalizedPath,
    skillDirName,
    inferredName: skillDirName,
    isKnownSkillsLayout,
    isDisabledFile,
    ...(pluginName ? { pluginName } : {}),
  };
}

function explicitSkillInvocation(toolName: string | null | undefined, input: unknown) {
  if (!toolName || !/(?:^|[._-])skill(?:$|[._-])/iu.test(toolName)) return undefined;
  const direct = asRecord(input);
  const claude = claudeSkillInvocation(toolName, input);
  const keys = ["skill", "skillName", "skill_name", "name"] as const;
  const directName = claude?.name ?? firstInputString(direct, keys);
  const record = directName ? direct : toolInputRecord(direct);
  const name = directName ?? firstInputString(record, keys);
  if (!name) return undefined;
  const args = claude?.args ?? asTrimmedString(record?.args);
  return { kind: "tool" as const, name, ...(args ? { args } : {}) };
}

export function singleToolFilePath(paths: readonly string[], options?: ToolFilePathOptions) {
  const deduped = dedupeToolFilePaths(paths, options);
  return deduped.length === 1 ? deduped[0] : undefined;
}

function skillFileRead(paths: readonly string[], options?: ToolFilePathOptions) {
  const filePath = singleToolFilePath(paths, options);
  if (!filePath) return undefined;
  const parsed = parseSkillFilePath(filePath, { allowDisabledSuffix: true });
  if (!parsed?.isKnownSkillsLayout) return undefined;
  return { kind: "file_read" as const, name: parsed.inferredName, filePath };
}

export function detectSkillToolInvocation(input: {
  readonly toolName?: string | null | undefined;
  readonly input?: unknown;
  readonly changedFiles?: ReadonlyArray<string> | null;
  readonly title?: string | null | undefined;
}):
  | {
      readonly kind: "tool" | "file_read";
      readonly name: string;
      readonly filePath?: string;
      readonly args?: string;
    }
  | undefined {
  const toolName = input.toolName ?? input.title;
  const explicit = explicitSkillInvocation(toolName, input.input);
  if (explicit) return explicit;
  if (!isFileReadTool(toolName)) return undefined;
  const paths = collectToolFilePaths(input.input);
  return skillFileRead(input.changedFiles?.length ? [...input.changedFiles, ...paths] : paths);
}

/**
 * A null field clears it (ACP v2) and a nonempty rawInput replaces the previous one.
 * An empty rawInput keeps the previous one; later ACP updates often resend an empty object.
 */
export function mergeToolActivityData(
  previous: unknown,
  next: unknown,
): Record<string, unknown> | undefined {
  const previousRecord = asRecord(previous);
  const nextRecord = asRecord(next);
  if (!nextRecord) {
    return previousRecord;
  }
  const merged = { ...previousRecord, ...nextRecord };
  for (const [key, value] of Object.entries(merged)) {
    if (value === null) {
      delete merged[key];
    }
  }
  if (!previousRecord || nextRecord.rawInput === null) {
    return merged;
  }
  const previousInput = asRecord(previousRecord.rawInput);
  const nextInput = asRecord(nextRecord.rawInput);
  const rawInput = recordHasKeys(nextInput) ? nextInput : (previousInput ?? nextInput);
  if (recordHasKeys(rawInput)) {
    merged.rawInput = rawInput;
  } else {
    delete merged.rawInput;
  }
  return merged;
}

function normalizeEquivalentValue(value: string | undefined): string | undefined {
  const trimmed = asTrimmedString(value);
  if (!trimmed) {
    return undefined;
  }
  return trimmed
    .replace(/\s+/gu, " ")
    .replace(/\s+(?:complete|completed|started)\s*$/iu, "")
    .trim();
}

function isEquivalent(left: string | undefined, right: string | undefined): boolean {
  const normalizedLeft = normalizeEquivalentValue(left)?.toLowerCase();
  const normalizedRight = normalizeEquivalentValue(right)?.toLowerCase();
  return normalizedLeft !== undefined && normalizedLeft === normalizedRight;
}

export type ToolActivityAction = "command" | "read" | "file_change" | "search" | "other";

function toolNameToken(value: string | undefined): string | undefined {
  const trimmed = asTrimmedString(value);
  if (!trimmed || /__|[./]/u.test(trimmed)) {
    return undefined;
  }
  return trimmed.replace(/[_\s-]/gu, "").toLowerCase();
}

const FILE_READ_TOOLS = new Set([
  "read",
  "readfile",
  "readtextfile",
  "readmultiplefiles",
  "view",
  "viewfile",
  "clientviewfile",
  "open",
  "openfile",
  "cat",
  "getfile",
  "loadfile",
  "fetchfile",
  "inspectfile",
  "showfile",
  "fsget",
  "fsreadfile",
  "fsreadtextfile",
]);

export function isFileReadTool(name: string | null | undefined): boolean {
  return FILE_READ_TOOLS.has(toolNameToken(name ?? undefined) ?? "");
}

export function classifyToolActivity(input: {
  readonly itemType?: ToolLifecycleItemType | string | null | undefined;
  readonly requestKind?: string | null | undefined;
  readonly title?: string | undefined;
  readonly data?: Record<string, unknown> | undefined;
}): ToolActivityAction {
  const itemType = input.itemType ?? undefined;
  const requestKind = asTrimmedString(input.requestKind)?.toLowerCase();
  const kind = asTrimmedString(input.data?.kind)?.toLowerCase();
  const toolName = toolNameToken(
    asTrimmedString(input.data?.toolName) ?? asTrimmedString(asRecord(input.data?.item)?.tool),
  );

  if (itemType === "command_execution") {
    return "command";
  }
  if (itemType === "image_view") {
    return "read";
  }
  if (itemType === "file_change") {
    return "file_change";
  }
  if (itemType === "web_search") {
    return "search";
  }
  if (requestKind === "command" || kind === "execute") {
    return "command";
  }
  if (
    requestKind === "file-change" ||
    kind === "edit" ||
    kind === "move" ||
    kind === "delete" ||
    kind === "write" ||
    /^(?:write|edit|delete|move|replace|multiedit|create)(?:file)?$/u.test(toolName ?? "") ||
    toolName === "writetofile" ||
    toolName === "replacefilecontent" ||
    toolName === "multireplacefilecontent" ||
    toolName === "applypatch"
  ) {
    return "file_change";
  }
  if (
    kind === "search" ||
    toolName === "grepsearch" ||
    toolName === "findbyname" ||
    toolName === "search" ||
    toolName === "searchfiles" ||
    toolName === "find" ||
    toolName === "grep" ||
    toolName === "glob" ||
    toolName === "rg" ||
    toolName === "ls"
  ) {
    return "search";
  }
  if (requestKind === "file-read" || kind === "read") {
    return "read";
  }
  if (toolName === "terminal" || toolName === "bash" || toolName === "shell") {
    return "command";
  }
  if (FILE_READ_TOOLS.has(toolName ?? "")) {
    return "read";
  }
  return "other";
}

const SEARCH_QUERY_KEYS = ["pattern", "query", "searchTerm", "regex", "grep", "needle"] as const;
const SEARCH_GLOB_KEYS = [
  "glob",
  "globPattern",
  "glob_pattern",
  "include",
  "filePattern",
  "file_pattern",
] as const;
const SEARCH_TARGET_KEYS = [
  "path",
  "target_directory",
  "targetDirectory",
  "directory",
  "cwd",
  "root",
] as const;

function firstInputString(
  record: Record<string, unknown> | undefined,
  keys: readonly string[],
): string | undefined {
  if (!record) {
    return undefined;
  }
  for (const key of keys) {
    const value = asTrimmedString(record[key]);
    if (value) {
      return value;
    }
  }
  return undefined;
}

function toolInputRecord(
  data: Record<string, unknown> | undefined,
): Record<string, unknown> | undefined {
  return (
    [data?.rawInput, data?.input, asRecord(data?.item)?.input]
      .map(asRecord)
      .find((record) => recordHasKeys(record ?? undefined)) ?? data
  );
}

function searchTargetName(value: string | undefined): string | undefined {
  if (!value) {
    return undefined;
  }
  return value.split(/[\\/]/u).findLast((part) => part.length > 0 && part !== ".");
}

export function searchToolLabelParts(data: Record<string, unknown> | undefined) {
  const input = toolInputRecord(data);
  return {
    query: firstInputString(input, SEARCH_QUERY_KEYS),
    glob: firstInputString(input, SEARCH_GLOB_KEYS),
    target: searchTargetName(firstInputString(input, SEARCH_TARGET_KEYS)),
  };
}

export function formatSearchToolLabel(
  data: Record<string, unknown> | undefined,
): string | undefined {
  const { query, glob, target } = searchToolLabelParts(data);
  if (query && target) {
    return `Searched ${query} in ${target}`;
  }
  if (glob && target) {
    return `Searched files ${glob} in ${target}`;
  }
  if (glob) {
    return `Searched files ${glob}`;
  }
  if (query) {
    return `Searched ${query}`;
  }
  if (target) {
    return `Searched in ${target}`;
  }
  return undefined;
}

export function formatReadToolLabel(path: string, extraCount = 0): string {
  const trimmed = path.trim();
  const suffix = extraCount > 0 ? ` +${extraCount} more` : "";
  if (!trimmed) {
    return `Read file${suffix}`;
  }
  return `Read ${trimmed}${suffix}`;
}

export interface ToolActivityPresentationInput {
  readonly itemType?: ToolLifecycleItemType | null | undefined;
  readonly title?: string | null | undefined;
  readonly detail?: string | null | undefined;
  readonly data?: unknown;
  readonly fallbackSummary?: string | null | undefined;
  readonly workspaceRoot?: string | null | undefined;
}

export interface ToolActivityPresentation {
  readonly summary: string;
  readonly detail?: string | undefined;
}

export function deriveToolActivityPresentation(
  input: ToolActivityPresentationInput,
): ToolActivityPresentation {
  const title = asTrimmedString(input.title);
  const detail = stripTrailingExitCode(asTrimmedString(input.detail));
  const fallbackSummary = asTrimmedString(input.fallbackSummary) ?? "Tool";
  const data = asRecord(input.data);
  const toolName = asTrimmedString(data?.toolName) ?? asTrimmedString(asRecord(data?.item)?.tool);
  const planPayload = extractPlanPayload({
    toolName,
    title,
    input: data,
    rawInput: data?.rawInput,
    output: data?.output ?? data?.result ?? data?.rawOutput,
    content: data?.content,
  });
  if (planPayload) {
    return { summary: planPayload.toolSummary };
  }
  if (isPlanManagementToolName(toolName) || isPlanManagementToolName(title)) {
    return { summary: formatPlanToolSummary([]) };
  }
  const pathOptions =
    input.workspaceRoot !== undefined ? { workspaceRoot: input.workspaceRoot } : undefined;
  const command = extractToolCommand(data, title);
  const paths = collectToolFilePaths(data, pathOptions);
  const primaryPath = paths[0];
  const action = classifyToolActivity({
    itemType: input.itemType,
    title,
    data,
  });

  if (action === "command") {
    return {
      summary: "Ran command",
      ...(command ? { detail: command } : {}),
    };
  }

  if (action === "read" || action === "other") {
    const skill =
      explicitSkillInvocation(toolName ?? title, data) ??
      (action === "read" || isFileReadTool(toolName ?? title)
        ? skillFileRead(paths, pathOptions)
        : undefined);
    if (skill) return { summary: `Skill: ${skill.name}` };
  }

  if (action === "read") {
    if (primaryPath) {
      return {
        summary: formatReadToolLabel(primaryPath),
      };
    }
    return {
      summary: "Read file",
    };
  }

  if (action === "file_change") {
    return {
      summary: "Changed files",
      ...(primaryPath ? { detail: primaryPath } : {}),
    };
  }

  if (action === "search") {
    const searchLabel = formatSearchToolLabel(data);
    if (searchLabel) {
      return { summary: searchLabel };
    }
    return {
      summary: "Searched files",
    };
  }

  if (detail && !isEquivalent(detail, title) && !isEquivalent(detail, fallbackSummary)) {
    return {
      summary: title ?? fallbackSummary,
      detail,
    };
  }

  return {
    summary: title ?? fallbackSummary,
  };
}
