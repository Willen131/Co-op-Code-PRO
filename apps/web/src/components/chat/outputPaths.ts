import type { ThreadStructure } from "@coop-code/client-runtime/state/shell";

const OUTPUT_FILE_EXTENSION_RE =
  /(?:\.(?:md|txt|pdf|html|json|csv|py|ts|tsx|js|jsx|css|scss|sql|sh|ps1|yaml|yml|xml|toml|rs|go|java|c|cpp|h|docx|xlsx|png|jpg|jpeg|webp|svg|gif|mp4|mov|wav|mp3|vue|svelte|mjs|cjs|mts|cts|kt|swift|rb|php|bat|cmd|zip|tsv)|\.env\.example)$/i;

const INTERNAL_PATH_RE = /(?:^|\/)(?:\.git|git~1|\.coop-code)[. ]*(?:\/|$)/i;
const NOISE_PATH_SEGMENT_RE =
  /(?:^|\/)(?:node_modules|\.git|\.coop|\.coop-code|\.tmp|\.plans|\.gemini|server\.asar|antigravity-acp)(?:\/|$)/i;

const TRAILING_LINK_TITLE_RE = /\s+(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\((?:\\.|[^()\\])*\))$/;

const WINDOWS_PATH_RE = /^(?:[A-Za-z]:|\/\/)/;
const ABSOLUTE_PATH_RE = /^(?:\/|[A-Za-z]:\/)/;

export function outputPath(candidate: string): string | null {
  let value = candidate.trim();
  if (!value) return null;
  value = value.replace(TRAILING_LINK_TITLE_RE, "").trim();
  if (value.startsWith("<") && value.endsWith(">")) {
    value = value.slice(1, -1).trim();
  }
  if (!value) return null;
  const parsed = parseFilePath(value);
  if (!parsed || NOISE_PATH_SEGMENT_RE.test(parsed)) return null;
  value = parsed.replace(/(?:#L\d+(?:-L?\d+)?|:\d+(?::\d+)?)$/i, "");
  return OUTPUT_FILE_EXTENSION_RE.test(value) ? value : null;
}

function normalizeSeparators(value: string) {
  return value
    .replaceAll("\\", "/")
    .replace(/^\/\/\?\/unc\//i, "//")
    .replace(/^\/\/\?\/(?=[a-z]:\/)/i, "")
    .replace(/^\/([a-z]:\/)/i, "$1");
}

function parseFilePath(value: string) {
  if (/^file:\/\//i.test(value)) {
    try {
      const url = new URL(value);
      value =
        (url.hostname ? "//" + url.hostname : "") +
        decodeURIComponent(url.pathname).replace(/^\/(?=[A-Za-z]:\/)/, "");
    } catch {
      return null;
    }
  }
  value = normalizeSeparators(value);
  if (/^[a-z][\w+.-]*:/i.test(value) && !/^[a-z]:\//i.test(value)) return null;
  if (!value.trim() || /[\0\r\n]/.test(value) || /(?:^|\/)\.{0,2}$/.test(value)) return null;
  return INTERNAL_PATH_RE.test(value) ? null : value;
}

function collapseDotSegments(segments: readonly string[]): string[] {
  const stack: string[] = [];
  for (const segment of segments) {
    if (segment === "" || segment === ".") continue;
    if (segment === "..") {
      if (stack.length > 0) stack.pop();
    } else {
      stack.push(segment);
    }
  }
  return stack;
}

function normalizeAbsolutePath(path: string): string {
  const driveMatch = /^([A-Za-z]:)(?:\/(.*))?$/.exec(path);
  if (driveMatch) {
    const rest = driveMatch[2] ? collapseDotSegments(driveMatch[2].split("/")) : [];
    return `${driveMatch[1]}/${rest.join("/")}`;
  }
  const uncMatch = /^\/\/([^/]+)\/([^/]+)(?:\/(.*))?$/.exec(path);
  if (uncMatch) {
    const rest = uncMatch[3] ? collapseDotSegments(uncMatch[3].split("/")) : [];
    return rest.length > 0
      ? `//${uncMatch[1]}/${uncMatch[2]}/${rest.join("/")}`
      : `//${uncMatch[1]}/${uncMatch[2]}`;
  }
  const rest = collapseDotSegments(path.slice(1).split("/"));
  return `/${rest.join("/")}`;
}

export function normalizeWorkspaceRoot(root?: string | null) {
  const path = root && normalizeSeparators(root.trim());
  return path && ABSOLUTE_PATH_RE.test(path) ? normalizeAbsolutePath(path) : null;
}

function computeDirectoryLabel(displayPath: string): string {
  let pathForDirs = displayPath;
  if (pathForDirs.startsWith("//")) {
    const withoutPrefix = pathForDirs.slice(2);
    const firstSlash = withoutPrefix.indexOf("/");
    pathForDirs = firstSlash === -1 ? "" : withoutPrefix.slice(firstSlash + 1);
  }
  const segments = pathForDirs.split("/");
  segments.pop();
  const dirs = segments.filter((segment, index) => {
    if (segment.length === 0) return false;
    if (index === 0 && /^[A-Za-z]:$/.test(segment)) return false;
    return true;
  });
  if (dirs.length === 0) return "";
  if (dirs.length <= 2) return dirs.join("/");
  if (dirs[0] === "packages" || dirs[0] === "apps") {
    return dirs.length === 3 ? `${dirs[1]}/${dirs[2]}` : `${dirs[1]}/…/${dirs.at(-1)}`;
  }
  return `${dirs[0]}/…/${dirs.at(-1)}`;
}

function pathKey(path: string) {
  return WINDOWS_PATH_RE.test(path) ? path.toLowerCase() : path;
}

export function isInOutputRepository(fullPath: string, repositoryRoot: string) {
  return pathKey(fullPath).startsWith(pathKey(repositoryRoot.replace(/\/$/, "") + "/"));
}

export function resolveOutputLocation(
  candidate: string,
  activeCwd: string | null,
  repositoryRoot?: string | null,
) {
  const base = repositoryRoot ?? activeCwd;
  const path = parseFilePath(candidate);
  if (!path) return null;
  let absolute = path;
  if (!ABSOLUTE_PATH_RE.test(path)) {
    if (!base) return null;
    absolute = base.replace(/\/$/, "") + "/" + path;
  }
  const fullPath = normalizeAbsolutePath(absolute);
  if (INTERNAL_PATH_RE.test(fullPath)) return null;
  // Checkpoint entries are Git paths. They cannot grant access to another checkout.
  if (repositoryRoot && !isInOutputRepository(fullPath, repositoryRoot)) return null;
  const prefix = activeCwd && activeCwd.replace(/\/$/, "") + "/";
  const key = pathKey(fullPath);
  const relative =
    prefix &&
    key.startsWith(pathKey(prefix)) &&
    fullPath.length > prefix.length &&
    WINDOWS_PATH_RE.test(fullPath) === WINDOWS_PATH_RE.test(prefix)
      ? fullPath.slice(prefix.length)
      : null;
  const displayPath = relative ?? fullPath;
  // The gateway expands a leading tilde. Git treats it as a literal path component.
  const relativePath = relative === "~" || relative?.startsWith("~/") ? null : relative;
  return {
    key: relativePath && prefix ? "rel:" + key.slice(prefix.length) : "abs:" + key,
    name: displayPath.split("/").at(-1) ?? displayPath,
    fullPath,
    relativePath,
    displayPath,
    directoryLabel: computeDirectoryLabel(displayPath),
  };
}

const FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;

function stripFencedCodeBlocks(text: string): string {
  const lines = text.split(/\r?\n/);
  const visible: string[] = [];
  let fenceChar: "`" | "~" | null = null;
  let fenceLength = 0;

  for (const line of lines) {
    if (fenceChar === null) {
      const open = FENCE_OPEN_RE.exec(line);
      if (open) {
        const marker = open[1]!;
        const info = open[2] ?? "";
        const char = marker[0] as "`" | "~";
        if (char === "~" || !info.includes("`")) {
          fenceChar = char;
          fenceLength = marker.length;
          continue;
        }
      }
      visible.push(line);
      continue;
    }

    const trimmed = line.replace(/^ {0,3}/, "");
    if (trimmed.length >= fenceLength && trimmed[0] === fenceChar) {
      let count = 0;
      while (count < trimmed.length && trimmed[count] === fenceChar) count += 1;
      if (count >= fenceLength && /^[ \t]*$/.test(trimmed.slice(count))) {
        fenceChar = null;
        fenceLength = 0;
      }
    }
  }

  return visible.join("\n");
}

function findLinkDestinationEnd(line: string, start: number): number {
  let i = start;
  while (i < line.length && (line[i] === " " || line[i] === "\t")) i += 1;
  if (line[i] === "<") {
    i += 1;
    let closedAngle = false;
    while (i < line.length) {
      if (line[i] === "\\") {
        i += 2;
        continue;
      }
      if (line[i] === ">") {
        i += 1;
        closedAngle = true;
        break;
      }
      i += 1;
    }
    if (!closedAngle) return -1;
  }

  let depth = 0;
  let quote: '"' | "'" | null = null;
  for (; i < line.length; i += 1) {
    const ch = line[i]!;
    if (quote !== null) {
      if (ch === "\\") {
        i += 1;
      } else if (ch === quote) {
        quote = null;
      }
      continue;
    }
    if (ch === "\\") {
      i += 1;
      continue;
    }
    if ((ch === '"' || ch === "'") && i > start && /\s/.test(line[i - 1]!)) {
      quote = ch;
      continue;
    }
    if (ch === "(") {
      depth += 1;
    } else if (ch === ")") {
      if (depth === 0) return i;
      depth -= 1;
    }
  }
  return -1;
}

function extractMarkdownLinks(text: string): readonly string[] {
  const stripped = stripFencedCodeBlocks(text);
  const found: string[] = [];
  for (const line of stripped.split("\n")) {
    let i = 0;
    let minBracket = 0;
    while (i < line.length) {
      const marker = line.indexOf("](", i);
      if (marker === -1) break;
      const openBracket = line.lastIndexOf("[", marker - 1);
      if (openBracket < minBracket) {
        i = marker + 2;
        continue;
      }
      const start = marker + 2;
      const end = findLinkDestinationEnd(line, start);
      if (end === -1) {
        i = start;
        continue;
      }
      const raw = line.slice(start, end);
      if (raw.length > 0) found.push(raw);
      i = end + 1;
      minBracket = i;
    }
  }
  return found;
}

export type Message = Pick<ThreadStructure["messages"][number], "role" | "streaming" | "text"> & {
  readonly runId?: string | null | undefined;
};
const links = new WeakMap<Message, readonly string[]>();

export function getMessageLinks(message: Message): readonly string[] {
  let found = links.get(message);
  if (!found) {
    found = extractMarkdownLinks(message.text);
    links.set(message, found);
  }
  return found;
}
