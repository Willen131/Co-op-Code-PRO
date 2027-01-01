import type {
  OrchestrationV2Subagent,
  OrchestrationV2ThreadTelemetry,
  ServerProviderSkill,
} from "@coop-code/contracts";
import {
  collectToolFilePaths,
  detectSkillToolInvocation,
  isFileReadTool,
  normalizeSkillFilePath,
  parseSkillFilePath,
  singleToolFilePath,
} from "@coop-code/shared/toolActivity";

import type {
  ChildItem,
  TelemetryDialogTurnItem,
  TelemetryJumpTarget,
  TelemetrySkillRow,
} from "./telemetryDialogTypes";
import { extractShellSkillReadPaths, MAX_SHELL_COMMAND_BYTES } from "./telemetrySkillShell";
import { epoch, field } from "./telemetryTime";

type MutableSkillRow = { -readonly [K in keyof TelemetrySkillRow]: TelemetrySkillRow[K] };

const SKILL_SCOPES = ["project", "user", "plugin", "builtin", "system"];
const BUILTIN_SLASH_COMMANDS = new Set(["compact", "clear", "help", "model", "resume"]);
const TERMINAL_TOOL_RE =
  /(?:^|_|-)(?:bash|shell|terminal|command|cmd|exec|run|powershell|pwsh)(?:$|_|-)/i;
const EXTRA_READ_TOOL_TOKENS = new Set([
  "read",
  "readfile",
  "readtextfile",
  "readmultiplefiles",
  "readfiles",
  "fileread",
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
const SKILL_TOOL_TOKENS = new Set([
  "skill",
  "useskill",
  "activateskill",
  "loadskill",
  "invokeskill",
]);
const MUTATION_OP_RE = /(?:write|edit|delete|remove|patch|replace|move|append|create)/i;
const PATH_KEY_TOKENS = new Set([
  "path",
  "file",
  "filename",
  "filepath",
  "paths",
  "files",
  "filepaths",
  "locations",
  "uri",
  "fileuri",
  "skillpath",
  "absolutepath",
  "relativepath",
  "targetfile",
  "targetfilepath",
  "targetpath",
  "filepathabsolute",
  "arguments",
  "input",
  "rawinput",
  "toolinput",
  "args",
  "params",
]);

function normalizeToken(value: string): string {
  return value.replace(/[_\s-]+/g, "").toLowerCase();
}

function isAsciiNameChar(ch: string): boolean {
  const code = ch.charCodeAt(0);
  return (
    (code >= 0x30 && code <= 0x39) ||
    (code >= 0x41 && code <= 0x5a) ||
    (code >= 0x61 && code <= 0x7a) ||
    ch === "-" ||
    ch === "_" ||
    ch === "." ||
    ch === ":"
  );
}

function isValidSkillName(name: string): boolean {
  if (!name || name.length > 256) return false;
  return name.split(":").every((part) => {
    if (!part) return false;
    const first = part.charCodeAt(0);
    const startsAlphaNum =
      (first >= 0x30 && first <= 0x39) ||
      (first >= 0x41 && first <= 0x5a) ||
      (first >= 0x61 && first <= 0x7a);
    if (!startsAlphaNum) return false;
    for (let i = 0; i < part.length; i += 1) {
      if (!isAsciiNameChar(part[i]!)) return false;
    }
    return true;
  });
}

function skillScope(row: MutableSkillRow): string {
  const scope = row.skill.scope?.toLowerCase() ?? "";
  return scope === "repo" ? "project" : scope;
}

function skillMirrorRoot(key: string, pluginName: string | undefined) {
  if (pluginName === "coop-user-agents-skills") return { scope: "user", root: ".agents" };
  if (pluginName) return { scope: "plugin", root: "plugins/" + pluginName };
  const root = key.split("/").slice(0, -3).join("/");
  if (/(?:^|\/)builtin$/.test(root)) return { scope: "builtin", root: "builtin" };
  if (/(?:^|\/)antigravity-cli$/.test(root)) return { scope: "user", root: "antigravity-cli" };
  if (/(?:^|\/)providers\/antigravity\/[^/]+\/config$/.test(root)) {
    return { scope: "user", root: "config" };
  }
  return undefined;
}

function skillIndex(rows: MutableSkillRow[]) {
  const names = new Map<string, MutableSkillRow[]>();
  const paths = new Map<string, MutableSkillRow>();
  const directories = new Map<string, MutableSkillRow[]>();
  const rank = (row: MutableSkillRow) => {
    const scope = SKILL_SCOPES.indexOf(skillScope(row));
    return scope < 0 ? SKILL_SCOPES.length : scope;
  };
  for (const row of rows) {
    const name = row.skill.name.toLowerCase();
    const matches = names.get(name) ?? [];
    matches.push(row);
    names.set(name, matches);
    const parsed = parseSkillFilePath(row.key, { allowDisabledSuffix: true });
    if (!parsed) continue;
    paths.set(parsed.normalizedPath, row);
    const siblings = directories.get(parsed.skillDirName) ?? [];
    siblings.push(row);
    directories.set(parsed.skillDirName, siblings);
  }
  for (const matches of names.values()) {
    matches.sort(
      (a, b) =>
        Number(b.enabled) - Number(a.enabled) || rank(a) - rank(b) || a.key.localeCompare(b.key),
    );
  }
  function byPath(path: string) {
    const parsed = parseSkillFilePath(path, { allowDisabledSuffix: true });
    if (!parsed) return;
    const key = parsed.normalizedPath;
    const historical = parsed.isDisabledFile
      ? key.slice(0, -".coop-disabled".length)
      : key + ".coop-disabled";
    const exact = paths.get(key) ?? paths.get(historical);
    if (exact || !parsed.isKnownSkillsLayout) return exact;
    const candidates = directories.get(parsed.skillDirName);
    if (!candidates) return;
    const mirror = skillMirrorRoot(key, parsed.pluginName);
    if (candidates.length === 1 && (!mirror || !candidates[0]!.skill.scope)) return candidates[0];
    const scope =
      mirror?.scope ??
      (key.startsWith("~/") ? "user" : !/^(?:\/|[a-z]:\/)/.test(key) ? "project" : null);
    const scoped = candidates.filter((row) => skillScope(row) === scope);
    if (scoped.length === 1) return scoped[0];
    const suffix = mirror
      ? "/" + mirror.root + "/skills/" + parsed.skillDirName + "/skill.md"
      : "/" + key.replace(/^~?\//, "").replace(/\.coop-disabled$/, "");
    const matching = (scoped.length ? scoped : candidates).filter((row) =>
      row.key.replace(/\.coop-disabled$/, "").endsWith(suffix),
    );
    return matching.length === 1 ? matching[0] : undefined;
  }
  return { names, byPath };
}

function collectCaseInsensitiveInputPaths(
  value: unknown,
  out: string[],
  seen: Set<string>,
  depth = 0,
): void {
  if (depth > 6 || out.length >= 16 || value == null) return;
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (trimmed && trimmed.length <= MAX_SHELL_COMMAND_BYTES && !seen.has(trimmed)) {
      seen.add(trimmed);
      out.push(trimmed);
    }
    return;
  }
  if (Array.isArray(value)) {
    for (const entry of value.slice(0, 64)) {
      collectCaseInsensitiveInputPaths(entry, out, seen, depth + 1);
      if (out.length >= 16) return;
    }
    return;
  }
  if (typeof value === "object") {
    let inspected = 0;
    for (const [key, child] of Object.entries(value)) {
      if (inspected >= 128 || out.length >= 16) return;
      inspected += 1;
      if (key.length > 32) continue;
      if (!PATH_KEY_TOKENS.has(normalizeToken(key))) continue;
      collectCaseInsensitiveInputPaths(child, out, seen, depth + 1);
    }
  }
}

function parseMaybeJsonInput(input: unknown): unknown {
  if (typeof input !== "string") return input;
  const trimmed = input.trimStart();
  if (!trimmed.startsWith("{") || trimmed.length > MAX_SHELL_COMMAND_BYTES) return input;
  try {
    return JSON.parse(trimmed) as unknown;
  } catch {
    return input;
  }
}

function resolveDynamicToolName(
  item: Extract<TelemetryDialogTurnItem, { type: "dynamic_tool" }>,
  parsedInput: unknown,
): { readonly effectiveName: string; readonly opToken: string; readonly rawOp: string } {
  const outer = item.toolName?.trim() || "";
  const isWrapper =
    !outer ||
    outer === "mcp" ||
    outer === "mcp_tool_call" ||
    outer === "call_tool" ||
    outer === "tools/call";
  const effectiveName = isWrapper
    ? field(parsedInput, "toolName", "tool", ...(outer ? ["name"] : [])) ||
      item.title?.trim() ||
      item.kind?.trim() ||
      field(parsedInput, "kind") ||
      outer
    : outer;
  const lower = effectiveName.trim().toLowerCase();
  const mcpDouble = lower.lastIndexOf("__");
  let rawOp = lower;
  if (mcpDouble >= 0) {
    rawOp = lower.slice(mcpDouble + 2);
  } else if (lower.startsWith("mcp_")) {
    const rest = lower.slice(4);
    const sep = rest.indexOf("_");
    if (sep >= 0) rawOp = rest.slice(sep + 1);
  }
  return { effectiveName, opToken: normalizeToken(rawOp), rawOp };
}

function scanUserPromptSkills(
  rawText: string,
  matchPath: (path: string) => void,
  matchName: (name: string) => void,
): void {
  for (const match of rawText.matchAll(
    /\[The user invoked this skill\. Follow the instructions at:\s*([^\]\r\n]+)\]/gi,
  )) {
    matchPath(match[1]!);
  }
  const text = rawText.trimStart();
  for (let index = 0; index < text.length; index += 1) {
    const sigil = text[index]!;
    if (sigil !== "$" && sigil !== "/") continue;
    if (index > 0) {
      const prev = text[index - 1]!;
      if (isAsciiNameChar(prev) || prev === "/" || prev === "\\" || prev === "$") continue;
    }
    let tail = text.slice(index + 1, index + 265);
    let isExplicitSkillSlash = false;
    if (sigil === "/") {
      if (tail.slice(0, 6).toLowerCase() === "skill:") {
        tail = tail.slice("skill:".length);
        isExplicitSkillSlash = true;
      } else if (index !== 0) {
        continue;
      }
    }
    let end = 0;
    while (end < tail.length && isAsciiNameChar(tail[end]!)) end += 1;
    const rawName = tail.slice(0, end).replace(/[.:]+$/, "");
    const nextChar = tail[end] ?? "";
    if (!rawName || nextChar === "/" || nextChar === "\\") continue;
    if (/^\d/.test(rawName)) continue;
    if (sigil === "/" && !isExplicitSkillSlash && BUILTIN_SLASH_COMMANDS.has(rawName.toLowerCase()))
      continue;
    if (sigil === "$" && /^[A-Z_]+$/.test(rawName)) continue;
    if (isValidSkillName(rawName)) matchName(rawName);
  }
}

export function buildSkillRows(
  items: readonly TelemetryDialogTurnItem[],
  skills: readonly ServerProviderSkill[],
  itemTarget: (item: TelemetryDialogTurnItem) => TelemetryJumpTarget,
  children: ReadonlyMap<ChildItem["subagentId"], OrchestrationV2Subagent>,
  childItems: ReadonlyMap<ChildItem["subagentId"], ChildItem>,
  isSubagentThread = false,
  telemetrySkillUsages?: OrchestrationV2ThreadTelemetry["skillUsages"],
): MutableSkillRow[] {
  const rows: MutableSkillRow[] = skills.map((skill) => ({
    skill,
    key: normalizeSkillFilePath(skill.path) || `${skill.scope}::${skill.name.toLowerCase()}`,
    enabled: skill.enabled,
    count: 0,
    mainCount: 0,
    subagentCount: 0,
    firstTriggerTarget: null,
    lastUsedAtMs: null,
  }));
  const hasTelemetryUsages = (telemetrySkillUsages?.length ?? 0) > 0;
  if (!rows.length && !hasTelemetryUsages) return rows;
  const { names, byPath } = skillIndex(rows);
  const childThreads = new Set<string>();
  for (const child of children.values()) {
    const thread = child.remoteChild?.threadId ?? child.childThreadId;
    if (thread) childThreads.add(thread);
  }
  const childItemIds = new Set<string>();
  for (const child of childItems.values()) {
    childItemIds.add(child.id);
    const thread = child.remoteChild?.threadId ?? child.childThreadId;
    if (thread) childThreads.add(thread);
  }
  for (const item of items) {
    const fromChild =
      isSubagentThread ||
      childThreads.has(item.threadId) ||
      (item.nodeId != null && (children.has(item.nodeId) || childItems.has(item.nodeId))) ||
      (item.parentItemId != null && childItemIds.has(item.parentItemId));
    if (!isSubagentThread && fromChild) childItemIds.add(item.id);
    if (
      item.type !== "user_message" &&
      item.type !== "command_execution" &&
      item.type !== "dynamic_tool"
    ) {
      continue;
    }
    const hits = new Set<MutableSkillRow>();
    const matchName = (text: string) => {
      const matches = names.get(text.toLowerCase());
      if (matches && !matches.some((row) => hits.has(row))) hits.add(matches[0]!);
    };
    const matchPath = (text: string) => {
      const row = byPath(text);
      if (row) hits.add(row);
    };
    const matchCommand = (text: string) => {
      for (const candidate of extractShellSkillReadPaths(text)) {
        matchPath(candidate);
      }
    };
    if (item.type === "user_message") {
      scanUserPromptSkills(item.text, matchPath, matchName);
      if (item.context?.records) {
        for (const record of item.context.records) {
          if (
            record.kind === "skill" &&
            "name" in record &&
            typeof record.name === "string" &&
            record.name.trim()
          ) {
            matchName(record.name.trim());
          }
        }
      }
    } else if (item.type === "command_execution") {
      matchCommand(item.input);
    } else if (item.type === "dynamic_tool") {
      const parsedInput = parseMaybeJsonInput(item.input);
      const { effectiveName, opToken, rawOp } = resolveDynamicToolName(item, parsedInput);
      const skillTool =
        SKILL_TOOL_TOKENS.has(opToken) || /(?:^|[._-])skill(?:$|[._-])/i.test(effectiveName);
      const readKind =
        (item.kind === "read" || field(parsedInput, "kind").toLowerCase() === "read") &&
        !MUTATION_OP_RE.test(rawOp);
      const readTool =
        isFileReadTool(effectiveName) || EXTRA_READ_TOOL_TOKENS.has(opToken) || readKind;
      if (skillTool || readTool) {
        const paths: string[] = [];
        const seenPaths = new Set<string>();
        for (const path of collectToolFilePaths(parsedInput)) {
          if (!seenPaths.has(path)) {
            seenPaths.add(path);
            paths.push(path);
          }
        }
        collectCaseInsensitiveInputPaths(parsedInput, paths, seenPaths);
        // A multi-file context load does not establish a specific invocation.
        const path = singleToolFilePath(paths);
        if (path) matchPath(path);
        if (skillTool && !hits.size) {
          const invocation = detectSkillToolInvocation({
            toolName: effectiveName,
            input: parsedInput,
          });
          const nestedArgs =
            parsedInput && typeof parsedInput === "object"
              ? (Reflect.get(parsedInput, "arguments") ?? parsedInput)
              : parsedInput;
          const arg =
            invocation?.name ?? field(nestedArgs, "skill", "skillName", "skill_name", "name");
          matchPath(arg);
          if (!hits.size) matchName(arg);
        }
      }
      if (TERMINAL_TOOL_RE.test(effectiveName) || TERMINAL_TOOL_RE.test(rawOp)) {
        matchCommand(field(parsedInput, "command", "cmd", "input"));
      }
    }
    const itemAtMs = epoch(item.completedAt) ?? epoch(item.updatedAt) ?? epoch(item.startedAt);
    for (const row of hits) {
      row.firstTriggerTarget ??= itemTarget(item);
      row.count += 1;
      if (fromChild) row.subagentCount += 1;
      else row.mainCount += 1;
      if (itemAtMs !== null && (row.lastUsedAtMs === null || itemAtMs > row.lastUsedAtMs)) {
        row.lastUsedAtMs = itemAtMs;
      }
    }
  }
  if (telemetrySkillUsages && telemetrySkillUsages.length > 0) {
    mergeTelemetrySkillUsages(rows, names, byPath, telemetrySkillUsages);
  }
  return rows;
}

function mergeTelemetrySkillUsages(
  rows: MutableSkillRow[],
  names: ReadonlyMap<string, MutableSkillRow[]>,
  byPath: (path: string) => MutableSkillRow | undefined,
  telemetrySkillUsages: NonNullable<OrchestrationV2ThreadTelemetry["skillUsages"]>,
): void {
  const byDisplayName = new Map<string, MutableSkillRow>();
  for (const row of rows) {
    const display = row.skill.displayName?.trim().toLowerCase();
    if (display && !byDisplayName.has(display)) byDisplayName.set(display, row);
  }
  const syntheticByName = new Map<string, MutableSkillRow>();
  for (const entry of telemetrySkillUsages) {
    const trimmed = entry.name.trim();
    if (!trimmed || !Number.isFinite(entry.usageCount) || entry.usageCount <= 0) continue;
    const usageCount = Math.floor(entry.usageCount);
    const lastUsedAtMs = epoch(entry.lastUsedAt);
    const lower = trimmed.toLowerCase();
    const matched =
      byPath(trimmed) ??
      names.get(lower)?.[0] ??
      byDisplayName.get(lower) ??
      syntheticByName.get(lower);
    if (matched) {
      matched.count = Math.max(matched.count, usageCount);
      if (
        lastUsedAtMs !== null &&
        (matched.lastUsedAtMs === null || lastUsedAtMs > matched.lastUsedAtMs)
      ) {
        matched.lastUsedAtMs = lastUsedAtMs;
      }
    } else {
      const synthetic: MutableSkillRow = {
        skill: { name: trimmed, path: "", enabled: true },
        key: `telemetry::${lower}`,
        enabled: true,
        count: usageCount,
        mainCount: 0,
        subagentCount: 0,
        firstTriggerTarget: null,
        lastUsedAtMs,
      };
      syntheticByName.set(lower, synthetic);
      rows.push(synthetic);
    }
  }
}
