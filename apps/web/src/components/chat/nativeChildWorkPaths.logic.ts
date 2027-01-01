import type { NativeChildToolFamily } from "./nativeChildWorkMessages";

const READ_TOOLS = new Set([
  "read_file",
  "view_file",
  "read_slices",
  "view_file_outline",
  "view_code_item",
  "list_dir",
  "quick_outline",
  "read_resource",
  "list_resources",
  "read_terminal",
  "cat",
  "head",
  "tail",
]);

const SEARCH_TOOLS = new Set([
  "grep_search",
  "batch_search",
  "find_by_name",
  "search_web",
  "glob",
  "read_url_content",
  "search_marketplace",
  "ripgrep",
  "rg",
]);

const COMMAND_TOOLS = new Set([
  "run_command",
  "run_checks",
  "command_status",
  "send_command_input",
  "bash",
  "shell",
  "exec_command",
]);

const EDIT_TOOLS = new Set([
  "write_file",
  "edit_file",
  "apply_edits",
  "replace_file_content",
  "multi_replace_file_content",
  "write_to_file",
  "create_file",
  "delete_file",
  "patch_file",
  "apply_patch",
]);

const SUFFIX_FAMILIES: ReadonlyArray<readonly [string, NativeChildToolFamily]> = [
  ...Array.from(READ_TOOLS, (name) => [`_${name}`, "read"] as const),
  ...Array.from(SEARCH_TOOLS, (name) => [`_${name}`, "search"] as const),
  ...Array.from(COMMAND_TOOLS, (name) => [`_${name}`, "command"] as const),
  ...Array.from(EDIT_TOOLS, (name) => [`_${name}`, "edit"] as const),
];

export function classifyNativeChildToolFamily(toolName: string): NativeChildToolFamily {
  const normalized = toolName.trim().toLowerCase().replaceAll("-", "_");
  if (READ_TOOLS.has(normalized)) return "read";
  if (SEARCH_TOOLS.has(normalized)) return "search";
  if (COMMAND_TOOLS.has(normalized)) return "command";
  if (EDIT_TOOLS.has(normalized)) return "edit";
  for (const [suffix, family] of SUFFIX_FAMILIES) {
    if (normalized.endsWith(suffix)) return family;
  }
  return "other";
}

export function normalizeToolPathForCount(raw: string): string {
  let value = raw.trim();
  if (value === "") return "";
  const fileUriMatch = /^file:\/\/(?:localhost)?\/(.*)$/i.exec(value);
  if (fileUriMatch) {
    let rest = fileUriMatch[1] ?? "";
    try {
      rest = decodeURIComponent(rest);
    } catch {
      // Keep raw percent sequences when URI encoding is malformed.
    }
    value = /^[a-zA-Z]:/.test(rest) || rest.startsWith("/") ? rest : `/${rest}`;
  }
  value = value.replaceAll("\\", "/");
  value = value.replace(/^\/+([a-zA-Z]:\/)/, "$1");
  value = value.startsWith("//")
    ? `//${value.slice(2).replace(/\/{2,}/g, "/")}`
    : value.replace(/\/{2,}/g, "/");
  if (value.startsWith("./") && value.length > 2) {
    value = value.slice(2);
  }
  if (value.length > 1 && !/^[a-zA-Z]:\/$/.test(value)) {
    value = value.replace(/\/+$/, "");
  }
  if (/^[a-zA-Z]:(?:\/|$)/.test(value)) {
    value = value.toLowerCase();
  }
  return value;
}

const SINGLE_PATH_KEYS = [
  "Path",
  "AbsolutePath",
  "path",
  "file_path",
  "filePath",
  "TargetFile",
  "target_file",
  "SearchPath",
  "search_path",
  "DirectoryPath",
  "directory_path",
  "FilePath",
  "uri",
  "Uri",
] as const;

const TRUNCATED_PATH_RE =
  /"(?:Path|AbsolutePath|path|file_path|filePath|TargetFile|target_file|SearchPath|search_path|DirectoryPath|directory_path|FilePath)"\s*:\s*"((?:\\.|[^"\\])+)"/;

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

export function parseToolInputArgs(inputRaw: string): Record<string, unknown> | null {
  try {
    const parsed: unknown = JSON.parse(inputRaw);
    return isRecord(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

const stripLineRangeSuffix = (value: string) =>
  value.replace(/:\d+(?:-\d+)?(?:,\d+(?:-\d+)?)*$/, "");

export function extractToolPaths(
  inputRaw: string,
  parsedArgs: Record<string, unknown> | null,
): ReadonlyArray<string> {
  const results: Array<string> = [];
  const push = (candidate: unknown) => {
    if (typeof candidate !== "string") return;
    const trimmed = candidate.trim();
    if (trimmed !== "" && !results.includes(trimmed)) results.push(trimmed);
  };
  if (parsedArgs !== null) {
    for (const key of SINGLE_PATH_KEYS) {
      push(parsedArgs[key]);
    }
    for (const key of ["paths", "outlines"] as const) {
      const value = parsedArgs[key];
      if (Array.isArray(value)) {
        for (const item of value) push(item);
      }
    }
    for (const key of ["slices", "edits"] as const) {
      const value = parsedArgs[key];
      if (Array.isArray(value)) {
        for (const item of value) {
          if (isRecord(item)) push(item.path);
        }
      }
    }
    if (Array.isArray(parsedArgs.lineRanges)) {
      for (const item of parsedArgs.lineRanges) {
        if (typeof item === "string") push(stripLineRangeSuffix(item));
      }
    }
    return results;
  }
  const match = TRUNCATED_PATH_RE.exec(inputRaw);
  if (match?.[1]) {
    try {
      push(JSON.parse(`"${match[1]}"`));
    } catch {
      push(match[1]);
    }
  }
  return results;
}
