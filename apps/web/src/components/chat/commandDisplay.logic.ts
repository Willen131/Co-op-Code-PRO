import type {
  AlignedStdoutRow,
  CodeToken,
  CodeTokenType,
  ParsedStdout,
  ShellLabel,
  UnwrappedCommand,
} from "./commandDisplay.types";

const POWERSHELL_EXEC_RE =
  /^(?:"[^"]*?(?:powershell|pwsh)(?:\.exe)?"|'[^']*?(?:powershell|pwsh)(?:\.exe)?'|(?:[\w./\\:-]*[\\/])?(?:powershell|pwsh)(?:\.exe)?)(?=\s|$)([\s\S]*)$/i;
const POWERSHELL_CMD_FLAG_RE =
  /^\s+(?:-(?:ExecutionPolicy|ep|WindowStyle|w|InputFormat|if|OutputFormat|of)\s+\S+\s+|-(?!c\b|command\b)[A-Za-z]+\s+)*-(?:Command|c)\s+([\s\S]+)$/i;
const POWERSHELL_ENCODED_FLAG_RE = /(?:^|\s)-(?:e|ec|encodedcommand)\b/i;

const BASH_WRAPPER_RE =
  /^(?:"[^"]*?\/(?:bash|sh)"|'[^']*?\/(?:bash|sh)'|\/usr\/bin\/env\s+(?:-S\s+)?(?:bash|sh)|(?:\/[\w./-]*\/)?(?:bash|sh))\s+(?:--[a-z-]+\s+|-[a-zA-Z]+\s+)*-(?:[a-zA-Z]*c)\s+([\s\S]+)$/;

const CMD_WRAPPER_RE =
  /^(?:"[^"]*?cmd(?:\.exe)?"|'[^']*?cmd(?:\.exe)?'|(?:[\w./\\:-]*[\\/])?cmd(?:\.exe)?)\s+(?:\/[a-zA-Z](?::[a-zA-Z]+)?\s+)*\/c\s+([\s\S]+)$/i;

const DIRECT_PYTHON_C_RE =
  /^(?:"[^"]*?(?:python3?|py)(?:\.exe)?"|'[^']*?(?:python3?|py)(?:\.exe)?'|\/usr\/bin\/env\s+(?:python3?|py)|(?:[\w./\\:-]*[\\/])?(?:python3?|py)(?:\.exe)?)\s+(?:-[a-zA-Z0-9]+\s+)*-c\s+([\s\S]+)$/i;

const DIRECT_PYTHON_CMD_RE =
  /^(?:"[^"]*?(?:python3?|py)(?:\.exe)?"|'[^']*?(?:python3?|py)(?:\.exe)?'|\/usr\/bin\/env\s+(?:python3?|py)|(?:[\w./\\:-]*[\\/])?(?:python3?|py)(?:\.exe)?)(?=\s|$)/i;

const PIPE_TO_PYTHON_RE =
  /\|\s*(?:"[^"]*?(?:python3?|py)(?:\.exe)?"|'[^']*?(?:python3?|py)(?:\.exe)?'|(?:[\w./\\:-]*[\\/])?(?:python3?|py)(?:\.exe)?)(?=\s|$|[;|&)])/i;

const POWERSHELL_HINT_RE =
  /\$OutputEncoding|\$ErrorActionPreference|\[Console\]::|\[Text\.UTF8Encoding\]|@['"]\r?\n|\b(?:Get-ChildItem|Select-Object|Select-String|Get-FileHash|Get-Content|Get-Date|ForEach-Object|Where-Object|Unregister-ScheduledTask|Get-ScheduledTask|Get-ScheduledTaskInfo|Set-Location|Write-Output)\b/i;

function unwrapDoubleQuoted(raw: string, mode: "windows" | "posix" | "cmd"): string | null {
  if (raw.length < 2 || !raw.startsWith('"') || !raw.endsWith('"')) {
    return null;
  }
  if (mode !== "cmd") {
    let i = 1;
    while (i < raw.length - 1) {
      const ch = raw[i];
      const next = raw[i + 1];
      if (
        ch === "\\" &&
        (next === "\\" || next === '"' || (mode === "posix" && (next === "$" || next === "`")))
      ) {
        if (i + 1 === raw.length - 1) {
          return null;
        }
        i += 2;
        continue;
      }
      if (mode === "windows" && ch === '"' && next === '"' && i + 1 < raw.length - 1) {
        i += 2;
        continue;
      }
      if (ch === '"') {
        return null;
      }
      i += 1;
    }
  }
  const inner = raw.slice(1, -1);
  if (mode === "posix") {
    return inner.replace(/\\([\\"$`])/g, "$1");
  }
  const unescaped = inner.replace(/\\([\\"])/g, "$1");
  return inner.includes('\\"') ? unescaped : unescaped.replace(/""/g, '"');
}

function unwrapSingleQuoted(raw: string, mode: "powershell" | "posix"): string | null {
  if (raw.length < 2 || !raw.startsWith("'") || !raw.endsWith("'")) {
    return null;
  }
  let i = 1;
  while (i < raw.length - 1) {
    if (raw.slice(i, i + 4) === "'\\''") {
      i += 4;
      continue;
    }
    if (mode === "powershell" && raw[i] === "'" && raw[i + 1] === "'" && i + 1 < raw.length - 1) {
      i += 2;
      continue;
    }
    if (raw[i] === "'") {
      return null;
    }
    i += 1;
  }
  const unescapedPosix = raw.slice(1, -1).replace(/'\\''/g, "'");
  return mode === "powershell" ? unescapedPosix.replace(/''/g, "'") : unescapedPosix;
}

const DEFAULT_SHELL: ShellLabel = "Terminal";

export function unwrapShellCommand(rawCommand: string): UnwrappedCommand {
  const normalized = rawCommand.replace(/\r\n/g, "\n").trim();
  if (!normalized) {
    return { shellLabel: DEFAULT_SHELL, cleanCode: "" };
  }

  let baseLabel: ShellLabel | null = null;
  let body = normalized;

  const psMatch = POWERSHELL_EXEC_RE.exec(normalized);
  if (psMatch) {
    baseLabel = "PowerShell";
    const rest = psMatch[1] ?? "";
    if (!POWERSHELL_ENCODED_FLAG_RE.test(rest)) {
      const cmdMatch = POWERSHELL_CMD_FLAG_RE.exec(rest);
      if (cmdMatch?.[1]) {
        const arg = cmdMatch[1].trim();
        body = (
          unwrapDoubleQuoted(arg, "windows") ??
          unwrapSingleQuoted(arg, "powershell") ??
          arg
        ).trim();
      }
    }
  }
  if (baseLabel === null) {
    const bashMatch = BASH_WRAPPER_RE.exec(normalized);
    if (bashMatch?.[1]) {
      baseLabel = "Bash";
      const arg = bashMatch[1].trim();
      body = (unwrapSingleQuoted(arg, "posix") ?? unwrapDoubleQuoted(arg, "posix") ?? arg).trim();
    }
  }

  if (baseLabel === null) {
    const cmdMatch = CMD_WRAPPER_RE.exec(normalized);
    if (cmdMatch?.[1]) {
      baseLabel = "CMD";
      const arg = cmdMatch[1].trim();
      body = (unwrapDoubleQuoted(arg, "cmd") ?? unwrapSingleQuoted(arg, "posix") ?? arg).trim();
    }
  }

  const pyCMatch = DIRECT_PYTHON_C_RE.exec(body);
  if (pyCMatch?.[1]) {
    const pyArg = pyCMatch[1].trim();
    const cleanPy = (
      unwrapSingleQuoted(pyArg, "posix") ??
      unwrapDoubleQuoted(pyArg, "posix") ??
      pyArg
    ).trim();
    return { shellLabel: "Python", cleanCode: cleanPy };
  }

  if (PIPE_TO_PYTHON_RE.test(body)) {
    const isPs = baseLabel === "PowerShell" || POWERSHELL_HINT_RE.test(body);
    return { shellLabel: isPs ? "PowerShell · Python" : "Python", cleanCode: body };
  }

  if (baseLabel !== null) {
    return { shellLabel: baseLabel, cleanCode: body };
  }

  if (POWERSHELL_HINT_RE.test(body)) {
    return { shellLabel: "PowerShell", cleanCode: body };
  }

  if (DIRECT_PYTHON_CMD_RE.test(body)) {
    return { shellLabel: "Python", cleanCode: body };
  }

  return { shellLabel: DEFAULT_SHELL, cleanCode: body };
}

const GENERIC_DESCRIPTIONS = new Set([
  "ran command",
  "command",
  "run command",
  "running command",
  "executed command",
  "已运行命令",
  "运行命令",
  "执行命令",
]);

function truncateSummary(text: string, maxChars = 42): string {
  const clean = text.replace(/\s+/g, " ").trim();
  const chars = Array.from(clean);
  if (chars.length <= maxChars) {
    return clean;
  }
  return `${chars
    .slice(0, maxChars - 1)
    .join("")
    .trimEnd()}…`;
}

function splitTopLevelStatements(code: string): Array<string> {
  const statements: Array<string> = [];
  let start = 0;
  let i = 0;
  let depth = 0;
  let quote: "'" | '"' | "@'" | '@"' | null = null;

  while (i < code.length) {
    const ch = code[i]!;
    const next = code[i + 1];

    if (quote === "@'" || quote === '@"') {
      const closeChar = quote[1];
      if ((i === 0 || code[i - 1] === "\n") && ch === closeChar && next === "@") {
        quote = null;
        i += 2;
        continue;
      }
      i += 1;
      continue;
    }
    if (quote === "'") {
      if (ch === "'" && next === "'") {
        i += 2;
        continue;
      }
      if (ch === "'") {
        quote = null;
      }
      i += 1;
      continue;
    }
    if (quote === '"') {
      if ((ch === "\\" || ch === "`") && next !== undefined) {
        i += 2;
        continue;
      }
      if (ch === '"') {
        quote = null;
      }
      i += 1;
      continue;
    }
    if (ch === "#") {
      while (i < code.length && code[i] !== "\n") {
        i += 1;
      }
      continue;
    }
    if (
      ch === "@" &&
      (next === "'" || next === '"') &&
      (code[i + 2] === "\n" || code[i + 2] === "\r")
    ) {
      quote = next === "'" ? "@'" : '@"';
      i += 2;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      i += 1;
      continue;
    }
    if (ch === "(" || ch === "{") {
      depth += 1;
      i += 1;
      continue;
    }
    if ((ch === ")" || ch === "}") && depth > 0) {
      depth -= 1;
      i += 1;
      continue;
    }
    if (depth === 0) {
      if (ch === "\n" || ch === ";") {
        const piece = code.slice(start, i).trim();
        if (piece) {
          statements.push(piece);
        }
        start = i + 1;
        i += 1;
        continue;
      }
      if ((ch === "&" && next === "&") || (ch === "|" && next === "|")) {
        const piece = code.slice(start, i).trim();
        if (piece) {
          statements.push(piece);
        }
        start = i + 2;
        i += 2;
        continue;
      }
    }
    i += 1;
  }

  const tail = code.slice(start).trim();
  if (tail) {
    statements.push(tail);
  }
  return statements;
}

function firstPipelineStage(stmt: string): string {
  let quote: "'" | '"' | null = null;
  let depth = 0;
  for (let i = 0; i < stmt.length; i += 1) {
    const ch = stmt[i]!;
    const next = stmt[i + 1];
    if (quote === "'") {
      if (ch === "'" && next === "'") {
        i += 1;
      } else if (ch === "'") {
        quote = null;
      }
      continue;
    }
    if (quote === '"') {
      if ((ch === "\\" || ch === "`") && next !== undefined) {
        i += 1;
      } else if (ch === '"') {
        quote = null;
      }
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
    } else if (ch === "(" || ch === "{") {
      depth += 1;
    } else if ((ch === ")" || ch === "}") && depth > 0) {
      depth -= 1;
    } else if (depth === 0 && ch === "|" && next !== "|") {
      return stmt.slice(0, i).trim();
    }
  }
  return stmt.trim();
}

function parseWords(stage: string): Array<string> {
  const words: Array<string> = [];
  const wordRe = /'([^']*(?:''[^']*)*)'|"((?:\\[\s\S]|`[\s\S]|[^"\\`])*)"|(\S+)/g;
  for (const m of stage.matchAll(wordRe)) {
    const val =
      m[1] !== undefined
        ? m[1].replace(/''/g, "'")
        : m[2] !== undefined
          ? m[2].replace(/\\([\\"])/g, "$1").replace(/`(["'$])/g, "$1")
          : (m[3] ?? "");
    if (val) {
      words.push(val);
    }
  }
  return words;
}

function basenameOfPath(rawPath: string): string {
  const cleaned = rawPath.replace(/^['"]+|['",;]+$/g, "").replace(/[\\/]+$/g, "");
  if (!cleaned) {
    return "";
  }
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? cleaned;
}

function shortTargetPath(rawPath: string): string {
  const cleaned = rawPath.replace(/^['"]+|['",;]+$/g, "").replace(/[\\/]+$/g, "");
  if (!cleaned || cleaned === "." || cleaned === "./" || cleaned === ".\\") {
    return "";
  }
  if (!/^[A-Za-z]:[\\/]/.test(cleaned) && !cleaned.startsWith("/") && cleaned.length <= 18) {
    return cleaned;
  }
  return basenameOfPath(cleaned);
}
function extractExecutableName(raw: string): string {
  const trimmed = raw.replace(/^[(&]+/, "").split(")")[0] ?? raw;
  const base = basenameOfPath(trimmed).replace(/\.(?:exe|cmd|bat|ps1)$/i, "");
  const match = /^[A-Za-z0-9._-]+/.exec(base);
  return match?.[0] ?? "shell";
}

function extractPathArgs(
  words: ReadonlyArray<string>,
  skipValueFlags: ReadonlySet<string>,
  allowSlashFlags = false,
): Array<string> {
  const results: Array<string> = [];
  const pushSplit = (raw: string) => {
    for (const part of raw.split(",")) {
      const cleaned = part.trim();
      if (cleaned) {
        results.push(cleaned);
      }
    }
  };

  for (let i = 1; i < words.length; i += 1) {
    const word = words[i]!;
    const lower = word.toLowerCase();
    if (lower === "-path" || lower === "-literalpath") {
      const next = words[i + 1];
      if (next !== undefined) {
        pushSplit(next);
        i += 1;
      }
      continue;
    }
    if (lower.startsWith("-path:") || lower.startsWith("-literalpath:")) {
      pushSplit(word.slice(word.indexOf(":") + 1));
      continue;
    }
    if (skipValueFlags.has(lower)) {
      i += 1;
      continue;
    }
    if (word.startsWith("-") || (allowSlashFlags && /^\/[a-zA-Z0-9?:]+$/.test(word))) {
      continue;
    }
    pushSplit(word);
  }
  return results;
}

const LIST_SKIP_FLAGS = new Set([
  "-filter",
  "-include",
  "-exclude",
  "-depth",
  "-erroraction",
  "-ea",
]);
const READ_SKIP_FLAGS = new Set([
  "-totalcount",
  "-head",
  "-tail",
  "-first",
  "-last",
  "-encoding",
  "-erroraction",
  "-ea",
  "-n",
  "-c",
  "-lines",
]);
const HASH_SKIP_FLAGS = new Set(["-algorithm", "-erroraction", "-ea"]);
const GIT_GLOBAL_VALUE_FLAGS = new Set(["-c", "-C", "--git-dir", "--work-tree", "--namespace"]);
const GIT_LS_TREE_VALUE_FLAGS = new Set(["--format", "--abbrev"]);
const GIT_LS_FILES_VALUE_FLAGS = new Set([
  "-x",
  "--exclude",
  "-X",
  "--exclude-from",
  "--exclude-per-directory",
  "--with-tree",
  "--abbrev",
]);
const GIT_SHOW_VALUE_FLAGS = new Set([
  "--format",
  "--pretty",
  "-U",
  "--unified",
  "--diff-filter",
  "--color",
  "--encoding",
]);
const GIT_SIMPLE_SUBCOMMANDS: Record<string, string> = {
  status: "检查仓库工作区变更",
  diff: "检查仓库工作区变更",
  log: "查看提交历史",
  branch: "查看 Git 分支",
  "rev-parse": "查询 Git 版本引用",
  blame: "查看代码行追溯",
  remote: "查看 Git 远程仓库",
  tag: "查看 Git 标签",
  stash: "管理 Git 暂存栈",
};

interface StatementSummary {
  readonly full: string;
  readonly compact: string;
  readonly generic?: boolean;
}

function shortRepoPath(rawPath: string): string {
  const cleaned = rawPath
    .replace(/^['"]+|['",;]+$/g, "")
    .replace(/^(?:\.[\\/])+/, "")
    .replace(/[\\/]+$/g, "");
  if (!cleaned || cleaned === ".") {
    return "";
  }
  const normalized = cleaned.replace(/\\/g, "/");
  if (!/^[A-Za-z]:\//.test(normalized) && !normalized.startsWith("/") && normalized.length <= 18) {
    return normalized;
  }
  const parts = normalized.split("/").filter(Boolean);
  if (parts.length >= 2) {
    const tailTwo = `${parts[parts.length - 2]}/${parts[parts.length - 1]}`;
    if (tailTwo.length <= 20) {
      return tailTwo;
    }
  }
  return parts[parts.length - 1] ?? normalized;
}

function splitGitSubArgs(
  subArgs: ReadonlyArray<string>,
  valueFlags: ReadonlySet<string>,
): { readonly beforeDash: Array<string>; readonly afterDash: Array<string> } {
  const beforeDash: Array<string> = [];
  const afterDash: Array<string> = [];
  let seenDashDash = false;
  for (let i = 0; i < subArgs.length; i += 1) {
    const w = subArgs[i]!;
    if (seenDashDash) {
      afterDash.push(w);
      continue;
    }
    if (w === "--") {
      seenDashDash = true;
      continue;
    }
    if (valueFlags.has(w)) {
      i += 1;
      continue;
    }
    if (w.startsWith("-")) {
      continue;
    }
    beforeDash.push(w);
  }
  return { beforeDash, afterDash };
}

function summarizeGitCommand(words: ReadonlyArray<string>): StatementSummary {
  let sub = "";
  let subIdx = -1;
  for (let i = 1; i < words.length; i += 1) {
    const w = words[i]!;
    if (GIT_GLOBAL_VALUE_FLAGS.has(w)) {
      i += 1;
      continue;
    }
    if (w.startsWith("-")) {
      continue;
    }
    sub = w.toLowerCase();
    subIdx = i;
    break;
  }
  if (!sub) {
    return { full: "执行 git 命令", compact: "执行 git", generic: true };
  }
  const subArgs = words.slice(subIdx + 1);

  if (sub === "ls-tree") {
    const { beforeDash, afterDash } = splitGitSubArgs(subArgs, GIT_LS_TREE_VALUE_FLAGS);
    const treeIsh = beforeDash[0] ?? "";
    const colonIdx = treeIsh.indexOf(":");
    const treeSubpath = colonIdx > 0 ? treeIsh.slice(colonIdx + 1) : "";
    const explicitPath = afterDash[0] ?? beforeDash[1] ?? "";
    const combined =
      treeSubpath && explicitPath ? `${treeSubpath}/${explicitPath}` : treeSubpath || explicitPath;
    const target = combined ? shortRepoPath(combined) : "";
    return target
      ? { full: `列出仓库目录文件 (${target})`, compact: "列出仓库目录文件" }
      : { full: "列出仓库目录文件", compact: "列出仓库目录文件" };
  }
  if (sub === "ls-files") {
    const { beforeDash, afterDash } = splitGitSubArgs(subArgs, GIT_LS_FILES_VALUE_FLAGS);
    const rawTarget = afterDash[0] ?? beforeDash[0] ?? "";
    const target = rawTarget ? shortRepoPath(rawTarget) : "";
    return target
      ? { full: `列出仓库跟踪文件 (${target})`, compact: "列出仓库跟踪文件" }
      : { full: "列出仓库跟踪文件", compact: "列出仓库跟踪文件" };
  }
  if (sub === "show") {
    const { beforeDash, afterDash } = splitGitSubArgs(subArgs, GIT_SHOW_VALUE_FLAGS);
    let fileTarget = afterDash[0] ?? "";
    if (!fileTarget) {
      for (const arg of beforeDash) {
        if (/^[A-Za-z]:[\\/]/.test(arg)) {
          fileTarget = arg;
          break;
        }
        const colonMatch = /^(?:[^:]+|:\d):(.+)$/.exec(arg);
        if (colonMatch?.[1]) {
          fileTarget = colonMatch[1];
          break;
        }
      }
    }
    if (!fileTarget && beforeDash.length >= 2 && /[.\\/]/.test(beforeDash[1]!)) {
      fileTarget = beforeDash[1]!;
    }
    const shortFile = fileTarget ? shortRepoPath(fileTarget) : "";
    if (shortFile) {
      return { full: `查看指定版本文件 (${shortFile})`, compact: "查看指定版本文件" };
    }
    const rawRef = beforeDash[0]?.replace(/:$/, "") ?? "";
    if (rawRef) {
      const shortRef = /^[0-9a-f]{8,40}$/i.test(rawRef)
        ? rawRef.slice(0, 7)
        : truncateSummary(rawRef, 16);
      return { full: `查看提交详情 (${shortRef})`, compact: "查看提交详情" };
    }
    return { full: "查看提交详情", compact: "查看提交详情" };
  }
  const simpleLabel = GIT_SIMPLE_SUBCOMMANDS[sub];
  if (simpleLabel !== undefined) {
    return { full: simpleLabel, compact: simpleLabel };
  }
  return /^[a-z0-9][a-z0-9-]*$/.test(sub)
    ? { full: `执行 git ${sub}`, compact: `git ${sub}`, generic: true }
    : { full: "执行 git 命令", compact: "执行 git", generic: true };
}

const RG_SHORT_VALUE_FLAGS = new Set([
  "-g",
  "-t",
  "-T",
  "-A",
  "-B",
  "-C",
  "-m",
  "-M",
  "-d",
  "-j",
  "-f",
]);
const RG_LONG_VALUE_FLAGS = new Set([
  "--glob",
  "--iglob",
  "--type",
  "--type-not",
  "--type-add",
  "--context",
  "--after-context",
  "--before-context",
  "--max-count",
  "--max-columns",
  "--max-depth",
  "--max-filesize",
  "--threads",
  "--color",
  "--colors",
  "--encoding",
  "--file",
  "--ignore-file",
  "--path-separator",
  "--replace",
  "--sort",
  "--sortr",
  "--include",
  "--exclude",
  "--exclude-dir",
]);
const SELECT_STRING_VALUE_FLAGS = new Set([
  "-path",
  "-literalpath",
  "-include",
  "-exclude",
  "-encoding",
  "-context",
  "-culture",
  "-erroraction",
  "-ea",
  "-outvariable",
  "-ov",
]);

function summarizeSearchCommand(
  words: ReadonlyArray<string>,
  isSelectString: boolean,
): StatementSummary {
  if (!isSelectString && words.includes("--files")) {
    let rawTarget = "";
    let seenDashDash = false;
    for (let i = 1; i < words.length; i += 1) {
      const w = words[i]!;
      if (seenDashDash) {
        rawTarget = w;
        break;
      }
      if (w === "--") {
        seenDashDash = true;
        continue;
      }
      if (RG_SHORT_VALUE_FLAGS.has(w) || RG_LONG_VALUE_FLAGS.has(w.toLowerCase())) {
        i += 1;
        continue;
      }
      if (w.startsWith("-")) {
        continue;
      }
      rawTarget = w;
      break;
    }
    const target = rawTarget ? shortRepoPath(rawTarget) : "";
    return target
      ? { full: `列出目录文件 (${target})`, compact: "列出目录文件" }
      : { full: "列出目录文件", compact: "列出目录文件" };
  }

  let explicitPattern: string | null = null;
  let positionalPattern: string | null = null;
  let seenDashDash = false;
  for (let i = 1; i < words.length; i += 1) {
    const w = words[i]!;
    const wLower = w.toLowerCase();
    if (seenDashDash) {
      positionalPattern ??= w;
      continue;
    }
    if (w === "--") {
      seenDashDash = true;
      continue;
    }
    if (isSelectString) {
      if (wLower === "-pattern") {
        explicitPattern ??= words[i + 1] ?? null;
        i += 1;
      } else if (wLower.startsWith("-pattern:")) {
        explicitPattern ??= w.slice(w.indexOf(":") + 1);
      } else if (SELECT_STRING_VALUE_FLAGS.has(wLower)) {
        i += 1;
        while (words[i]?.endsWith(",") && i + 1 < words.length) {
          i += 1;
        }
      } else if (!w.startsWith("-")) {
        positionalPattern ??= w;
      }
      continue;
    }
    if (w === "-e" || wLower === "--regexp") {
      explicitPattern ??= words[i + 1] ?? null;
      i += 1;
    } else if (wLower.startsWith("--regexp=")) {
      explicitPattern ??= w.slice(w.indexOf("=") + 1);
    } else if (RG_SHORT_VALUE_FLAGS.has(w) || RG_LONG_VALUE_FLAGS.has(wLower)) {
      i += 1;
    } else if (!w.startsWith("-")) {
      positionalPattern ??= w;
    }
  }

  const chosen = (explicitPattern ?? positionalPattern ?? "")
    .replace(/^['"]+|['"]+$/g, "")
    .replace(/\s+/g, " ")
    .trim();
  if (!chosen) {
    return { full: "检索代码关键字", compact: "检索代码关键字" };
  }
  return { full: `检索代码关键字 (${truncateSummary(chosen, 16)})`, compact: "检索代码关键字" };
}

function isBoilerplateStatement(stmt: string): boolean {
  const trimmed = stmt.trim();
  if (!trimmed || trimmed.startsWith("#")) {
    return true;
  }
  if (
    /^(?:\$OutputEncoding|\$ErrorActionPreference|\$ProgressPreference|\$WarningPreference|\$InformationPreference|\$PSStyle|\[Console\]::(?:Output|Input)Encoding)\b/i.test(
      trimmed,
    )
  ) {
    return true;
  }
  if (/^(?:Set-Location|Push-Location|Pop-Location|cd|chcp)\b/i.test(trimmed)) {
    return true;
  }
  return /^\$[A-Za-z_][\w]*\s*=\s*(?:'[^']*'|"[^"]*"|\d+|\$(?:true|false|null))\s*$/i.test(trimmed);
}

function summarizeStatement(stmt: string): StatementSummary {
  if (PIPE_TO_PYTHON_RE.test(stmt)) {
    return { full: "运行内联 Python 校验脚本", compact: "运行内联 Python 脚本" };
  }
  const strippedAssign = stmt.replace(/^\$[A-Za-z_][\w]*\s*=\s*(?!=)/, "").replace(/^&\s+/, "");
  const stage = firstPipelineStage(strippedAssign);
  const rawWords = parseWords(stage);
  let startIdx = 0;
  while (startIdx < rawWords.length && /^[A-Za-z_][\w]*=/.test(rawWords[startIdx]!)) {
    startIdx += 1;
  }
  const words = rawWords.slice(startIdx);
  const rawProg = words[0] ?? "";
  const prog = extractExecutableName(rawProg);
  const lower = prog.toLowerCase();

  if (lower === "python" || lower === "python3" || lower === "py") {
    if (words.includes("-c")) {
      return { full: "运行内联 Python 校验脚本", compact: "运行内联 Python 脚本" };
    }
    const pyArg = words.slice(1).find((w) => !w.startsWith("-"));
    const scriptName = pyArg ? basenameOfPath(pyArg) : "";
    return scriptName
      ? { full: `执行脚本 ${scriptName}`, compact: `执行脚本 ${scriptName}` }
      : { full: "执行 python 命令", compact: "执行 python", generic: true };
  }
  if (lower === "get-childitem" || lower === "gci" || lower === "ls" || lower === "dir") {
    const targets = extractPathArgs(words, LIST_SKIP_FLAGS, lower === "dir");
    const target = targets[0] ? shortTargetPath(targets[0]) : "";
    return target
      ? { full: `列出目录文件 (${target})`, compact: "列出目录文件" }
      : { full: "列出目录文件", compact: "列出目录文件" };
  }
  if (
    lower === "get-content" ||
    lower === "gc" ||
    lower === "cat" ||
    lower === "head" ||
    lower === "tail"
  ) {
    const files = extractPathArgs(words, READ_SKIP_FLAGS).map(basenameOfPath).filter(Boolean);
    if (files.length === 0) {
      return { full: "读取文件内容", compact: "读取文件" };
    }
    if (files.length === 1) {
      return { full: `读取文件 ${files[0]}`, compact: "读取文件" };
    }
    return { full: `读取 ${files[0]} 等 ${files.length} 个文件`, compact: "读取多个文件" };
  }
  if (lower === "get-filehash") {
    const targets = extractPathArgs(words, HASH_SKIP_FLAGS);
    const file = targets[0] ? basenameOfPath(targets[0]) : "";
    return file
      ? { full: `计算文件哈希 (${file})`, compact: "计算文件哈希" }
      : { full: "计算文件哈希", compact: "计算文件哈希" };
  }
  if (
    lower === "unregister-scheduledtask" ||
    lower === "get-scheduledtask" ||
    lower === "get-scheduledtaskinfo"
  ) {
    return { full: "清理或核验计划任务", compact: "清理或核验计划任务" };
  }
  if (lower === "git") {
    return summarizeGitCommand(words);
  }
  if (
    lower === "rg" ||
    lower === "ripgrep" ||
    lower === "select-string" ||
    lower === "sls" ||
    lower === "grep"
  ) {
    return summarizeSearchCommand(words, lower === "select-string" || lower === "sls");
  }

  const second = words[1]?.toLowerCase() ?? "";
  const third = words[2]?.toLowerCase() ?? "";
  const isPkgRunner =
    lower === "vp" || lower === "npm" || lower === "pnpm" || lower === "yarn" || lower === "bun";
  if (
    lower === "vitest" ||
    ((lower === "npx" || lower === "pnpx") && second === "vitest") ||
    (isPkgRunner && (second === "test" || (second === "run" && third === "test")))
  ) {
    return { full: "运行单元测试", compact: "运行单元测试" };
  }
  if (
    lower === "tsc" ||
    lower === "tsgo" ||
    ((lower === "npx" || lower === "pnpx") && second === "tsc") ||
    (isPkgRunner && (second === "typecheck" || (second === "run" && third === "typecheck")))
  ) {
    return { full: "运行类型检查", compact: "运行类型检查" };
  }

  return { full: `执行 ${prog} 命令`, compact: `执行 ${prog}`, generic: true };
}

const INLINE_PYTHON_SUMMARY = "运行内联 Python 校验脚本";
const POWERSHELL_FALLBACK_SUMMARY = "执行 PowerShell 命令";
const MULTILINE_PYTHON_RE =
  /^(?:from\s+[\w.]+\s+import\b|import\s+[\w.]+\b|def\s+[A-Za-z_]\w*\s*\(|class\s+[A-Za-z_]\w*|with\s+open\()/m;

export function deriveCommandSummary(rawCommand: string, explicitDescription?: string): string {
  const { shellLabel, cleanCode } = unwrapShellCommand(rawCommand);
  const rawTrimmed = rawCommand.replace(/\r\n/g, "\n").trim();

  if (explicitDescription !== undefined) {
    const desc = explicitDescription.replace(/\s+/g, " ").trim();
    if (
      desc.length > 0 &&
      desc !== rawTrimmed &&
      desc !== cleanCode &&
      !GENERIC_DESCRIPTIONS.has(desc.toLowerCase())
    ) {
      return truncateSummary(desc, 42);
    }
  }
  if (!cleanCode) {
    return "执行终端命令";
  }

  if (
    shellLabel === "PowerShell · Python" ||
    (shellLabel === "Python" &&
      (!DIRECT_PYTHON_CMD_RE.test(cleanCode) || PIPE_TO_PYTHON_RE.test(cleanCode))) ||
    (cleanCode.includes("\n") && MULTILINE_PYTHON_RE.test(cleanCode))
  ) {
    return INLINE_PYTHON_SUMMARY;
  }

  const allStatements = splitTopLevelStatements(cleanCode);
  const coreStatements = allStatements.filter((s) => !isBoilerplateStatement(s));

  if (coreStatements.length === 0) {
    const firstRaw = allStatements[0] ?? "";
    if (/^(?:\$OutputEncoding|\[Console\]::)/i.test(firstRaw)) {
      return POWERSHELL_FALLBACK_SUMMARY;
    }
    return firstRaw ? truncateSummary(summarizeStatement(firstRaw).full, 42) : "执行终端命令";
  }

  if (coreStatements.length === 1) {
    return truncateSummary(summarizeStatement(coreStatements[0]!).full, 42);
  }

  const count = coreStatements.length;
  const actions = coreStatements.map(summarizeStatement);
  const specificActions = actions.filter((a) => !a.generic);
  const pool = specificActions.length > 0 ? specificActions : actions;
  const first = pool[0]!;
  const second = pool.find((a) => a.full !== first.full);

  if (!second) {
    return truncateSummary(`${first.full} 等 ${count} 条命令`, 42);
  }

  const suffix = count === 2 ? "" : ` 等 ${count} 条命令`;
  const fullJoined = `${first.full}与${second.full}${suffix}`;
  if (Array.from(fullJoined).length <= 42) {
    return fullJoined;
  }

  if (count >= 3) {
    const primaryCountJoined = `${first.full} 等 ${count} 条命令`;
    if (Array.from(primaryCountJoined).length <= 42) {
      return primaryCountJoined;
    }
  } else {
    const halfCompactJoined = `${first.full}与${second.compact}`;
    if (Array.from(halfCompactJoined).length <= 42) {
      return halfCompactJoined;
    }
  }

  const compactJoined =
    first.compact !== second.compact
      ? `${first.compact}与${second.compact}${suffix}`
      : `${first.compact} 等 ${count} 条命令`;
  return truncateSummary(compactJoined, 42);
}

const TOKEN_SCAN_RE =
  /(@['"](?=\r?\n)|(?:^|(?<=\n))['"]@)|(#[^\r\n]*)|('[^']*(?:''[^']*)*'|"(?:\\[\s\S]|`[\s\S]|[^"\\`])*")|(\[[A-Za-z_][\w.]*(?:\[\])?\])|(\$(?:\{[^}\r\n]+\}|[A-Za-z_][\w]*(?::[A-Za-z_][\w]*)?))|(\|\||&&|::|\|(?!\|)|(?:^|(?<=\s))-(?:f|eq|ne)(?![\w-]))|((?<=\s)(?:--[\w-]+|-[A-Za-z][\w-]*))|((?<![\w.-])(?:Get-ChildItem|Select-Object|Select-String|Get-FileHash|Get-Content|Get-Date|ForEach-Object|Where-Object|Unregister-ScheduledTask|Get-ScheduledTaskInfo|Get-ScheduledTask|Set-Location|Write-Output|[Pp]ower[Ss]hell\.exe|pwsh|python3|python|git|node|vp|npm|pnpm|rg|from|import|print|def|return)(?![\w.\\/-]))|([\s\S])/g;

export function tokenizeShellCode(code: string): Array<CodeToken> {
  if (!code) {
    return [];
  }
  const tokens: Array<CodeToken> = [];
  for (const match of code.matchAll(TOKEN_SCAN_RE)) {
    const value = match[0];
    let type: CodeTokenType = "plain";
    if (match[2] !== undefined) {
      type = "comment";
    } else if (match[3] !== undefined) {
      type = "str";
    } else if (match[4] !== undefined) {
      type = "type";
    } else if (match[5] !== undefined) {
      type = "var";
    } else if (match[6] !== undefined) {
      type = "op";
    } else if (match[7] !== undefined) {
      type = "flag";
    } else if (match[8] !== undefined) {
      type = "cmd";
    }

    const prev = tokens[tokens.length - 1];
    if (type === "plain" && prev?.type === "plain") {
      tokens[tokens.length - 1] = { type: "plain", value: prev.value + value };
    } else {
      tokens.push({ type, value });
    }
  }
  return tokens;
}

const DASH_COLUMNS_RE = /^\s*-{3,}(?:\s+-{3,})+\s*$/;
const DASH_SOLO_RE = /^\s*-{4,}\s*$/;
const FOOTER_ISO_TS_RE =
  /^\s*(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})(?:\.(\d+))?(Z|[+-]\d{2}:\d{2})\s*$/i;
const ALIGNED_BYTES_ROW_RE = /^\s*(\S(?:.*?\S)?)\s{2,}(\d+)\s*$/;

function formatHumanBytes(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

export function parseCleanStdout(stdout: string): ParsedStdout {
  const normalized = stdout.replace(/\r\n/g, "\n");
  const lines = normalized
    .split("\n")
    .filter((line) => !DASH_COLUMNS_RE.test(line) && !DASH_SOLO_RE.test(line));

  let footerTimestamp: string | undefined;
  let lastNonEmpty = lines.length - 1;
  while (lastNonEmpty >= 0 && lines[lastNonEmpty]!.trim() === "") {
    lastNonEmpty -= 1;
  }
  if (lastNonEmpty >= 0) {
    const tsMatch = FOOTER_ISO_TS_RE.exec(lines[lastNonEmpty]!);
    if (tsMatch) {
      const base = tsMatch[1]!;
      const frac = tsMatch[2];
      const tz = tsMatch[3]!.toUpperCase();
      footerTimestamp = frac !== undefined ? `${base}.${frac.slice(0, 3)}${tz}` : `${base}${tz}`;
      lines.splice(lastNonEmpty, 1);
    }
  }
  const alignedRows: Array<AlignedStdoutRow> = [];
  const restLines: Array<string> = [];

  for (const line of lines) {
    const rowMatch = ALIGNED_BYTES_ROW_RE.exec(line);
    if (rowMatch) {
      const rawBytes = Number(rowMatch[2]);
      if (Number.isSafeInteger(rawBytes)) {
        alignedRows.push({
          path: rowMatch[1]!,
          rawBytes,
          humanSize: formatHumanBytes(rawBytes),
        });
        continue;
      }
    }
    restLines.push(line);
  }

  let firstIdx = 0;
  while (firstIdx < restLines.length && restLines[firstIdx]!.trim() === "") {
    firstIdx += 1;
  }
  let lastIdx = restLines.length - 1;
  while (lastIdx >= firstIdx && restLines[lastIdx]!.trim() === "") {
    lastIdx -= 1;
  }
  const restText = firstIdx <= lastIdx ? restLines.slice(firstIdx, lastIdx + 1).join("\n") : "";

  return footerTimestamp !== undefined
    ? { alignedRows, restText, footerTimestamp }
    : { alignedRows, restText };
}
