export const MAX_SHELL_COMMAND_BYTES = 32 * 1024;
const MAX_SHELL_UNWRAP_DEPTH = 3;

function pythonReadMode(args: string): boolean {
  const mode = args.split(")", 1)[0]?.trim() ?? "";
  if (mode === "") return true;
  const explicit = /(?:^|,)\s*mode\s*=\s*/.exec(mode);
  if (explicit)
    return /^["']r[bt]?["'](?:\s*,|$)/.test(mode.slice(explicit.index + explicit[0].length));
  return /^(?:["']r[bt]?["'](?:\s*,|$)|encoding\s*=)/.test(mode);
}

const READ_PROGRAMS = new Set([
  "cat",
  "type",
  "more",
  "head",
  "tail",
  "sed",
  "get-content",
  "gc",
  "bat",
  "batcat",
  "less",
  "awk",
  "gawk",
  "mawk",
  "nawk",
  "nl",
]);

const SEARCH_READ_PROGRAMS = new Set(["rg", "grep", "egrep", "fgrep"]);
const SHELL_WRAPPERS = new Set(["pwsh", "powershell", "cmd", "bash", "sh", "zsh"]);

function isValidSkillPathCandidate(raw: string): boolean {
  const cleaned = raw.trim().replace(/^["']|["']$/g, "");
  if (!cleaned || cleaned.length > MAX_SHELL_COMMAND_BYTES || /[\x00-\x1f\x7f]/.test(cleaned)) {
    return false;
  }
  return /(?:^|[/\\])skill\.md(?:\.coop-disabled)?(?:$|[#:])/i.test(cleaned);
}

function collectSkillPath(raw: string, out: string[]): void {
  const cleaned = raw.trim().replace(/^["']|["']$/g, "");
  if (isValidSkillPathCandidate(cleaned)) out.push(cleaned);
}

function extractInlineScriptArg(args: readonly string[], flags: readonly string[]): string | null {
  for (let i = 0; i < args.length; i += 1) {
    const arg = args[i]!;
    const lower = arg.toLowerCase();
    if (flags.includes(lower) && i + 1 < args.length) return args[i + 1]!;
  }
  return null;
}

function scanScriptReads(code: string, python: boolean, out: string[]): void {
  let cursor = 0;
  while (cursor < code.length) {
    let start = -1;
    for (let i = cursor; i < code.length; i += 1) {
      const ch = code[i]!;
      if (ch === "'" || ch === '"' || ch === "`" || ch === "#" || ch === "/") {
        start = i;
        break;
      }
    }
    if (start < 0) break;
    const ch = code[start]!;
    if (ch === "#" || ch === "/") {
      if ((python && ch === "#") || (!python && code.startsWith("//", start))) {
        const nl = code.indexOf("\n", start);
        if (nl < 0) break;
        cursor = nl + 1;
      } else if (!python && code.startsWith("/*", start)) {
        const endComment = code.indexOf("*/", start + 2);
        if (endComment < 0) break;
        cursor = endComment + 2;
      } else {
        cursor = start + 1;
      }
      continue;
    }
    const quote = ch;
    let literal = "";
    let i = start + 1;
    let closed = false;
    while (i < code.length) {
      const c = code[i]!;
      if (c === quote) {
        closed = true;
        i += 1;
        break;
      }
      if (c === "\\" && i + 1 < code.length) {
        const next = code[i + 1]!;
        if (next === "\\" || next === '"' || next === "'") {
          literal += next;
          i += 2;
          continue;
        }
      }
      literal += c;
      i += 1;
    }
    if (!closed) break;
    const before = code.slice(cursor, start).trimEnd();
    const after = code.slice(i).trimStart();
    cursor = i;
    const prefix = python ? before.replace(/[rRuUbBfF]+$/, "") : before;
    const trimmedPrefix = prefix.trimEnd();
    if (!trimmedPrefix.endsWith("(")) continue;
    const callPart = trimmedPrefix.slice(0, -1).trimEnd();
    const apiMatch = /([A-Za-z0-9_]+)$/.exec(callPart);
    const api = apiMatch?.[1] ?? "";
    let isRead = false;
    if (python && api === "open") {
      if (after.startsWith(")")) {
        isRead = true;
      } else if (after.startsWith(",")) {
        isRead = pythonReadMode(after.slice(1));
      }
    } else if (python && api === "Path") {
      if (after.startsWith(")")) {
        const tail = after.slice(1).trimStart();
        isRead =
          tail.startsWith(".read_text(") ||
          tail.startsWith(".read_bytes(") ||
          (tail.startsWith(".open(") && pythonReadMode(tail.slice(6)));
      }
    } else if (
      !python &&
      (api === "readFile" || api === "readFileSync" || api === "createReadStream")
    ) {
      isRead = after.startsWith(",") || after.startsWith(")");
    }
    if (isRead) collectSkillPath(literal, out);
  }
}

function isPythonProgram(program: string): boolean {
  if (!program.startsWith("python")) return false;
  const suffix = program.slice("python".length);
  return /^[0-9.]*$/.test(suffix);
}

function isShellWrapperFlag(program: string, arg: string): boolean {
  const lower = arg.toLowerCase();
  if (program === "cmd") return lower === "/c";
  if (program === "pwsh" || program === "powershell") {
    return lower === "-c" || lower === "-command";
  }
  return /^-[a-z]*c[a-z]*$/i.test(arg) || lower === "--command";
}

function inspectWords(words: readonly string[], depth: number, out: string[]): void {
  if (words.length === 0) return;
  const exe = words[0]!;
  const args = words.slice(1);
  const base = (exe.split(/[/\\]/).at(-1) ?? "").toLowerCase();
  const program = base.endsWith(".exe") ? base.slice(0, -4) : base;

  if (SHELL_WRAPPERS.has(program)) {
    if (depth >= MAX_SHELL_UNWRAP_DEPTH) return;
    const flagIndex = args.findIndex((arg) => isShellWrapperFlag(program, arg));
    if (flagIndex < 0) return;
    const rest = args.slice(flagIndex + 1);
    const script = rest[0];
    if (!script) return;
    const isPosixShell = program === "bash" || program === "sh" || program === "zsh";
    if (rest.length === 1 || isPosixShell || script.includes(" ")) {
      scanShell(script, depth + 1, out);
    } else {
      inspectWords(rest, depth + 1, out);
    }
    return;
  }

  if (program === "node" || program === "nodejs") {
    const code = extractInlineScriptArg(args, ["-e", "--eval", "-p", "--print"]);
    if (code) scanScriptReads(code, false, out);
    return;
  }

  if (isPythonProgram(program)) {
    const code = extractInlineScriptArg(args, ["-c"]);
    if (code) scanScriptReads(code, true, out);
    return;
  }

  if (READ_PROGRAMS.has(program)) {
    const isPowerShellGetContent = program === "get-content" || program === "gc";
    let skipExpression =
      program === "sed" ||
      program === "awk" ||
      program === "gawk" ||
      program === "mawk" ||
      program === "nawk";
    for (let i = 0; i < args.length; i += 1) {
      const arg = args[i]!;
      const lower = arg.toLowerCase();
      if (arg.startsWith("-")) {
        if (
          lower === "-i" ||
          lower.startsWith("--in-place") ||
          (program === "sed" && lower.startsWith("-i"))
        ) {
          return;
        }
        if (
          isPowerShellGetContent &&
          (lower.startsWith("-path=") || lower.startsWith("-literalpath="))
        ) {
          collectSkillPath(arg.slice(arg.indexOf("=") + 1), out);
        } else if (program === "sed" && (lower === "-e" || lower === "-f")) {
          skipExpression = false;
          i += 1;
        } else if (
          (program === "awk" || program === "gawk" || program === "mawk" || program === "nawk") &&
          (lower === "-f" || lower === "-v")
        ) {
          if (lower === "-f") skipExpression = false;
          i += 1;
        }
        continue;
      }
      if (skipExpression) {
        skipExpression = false;
        continue;
      }
      collectSkillPath(arg, out);
    }
    return;
  }

  if (SEARCH_READ_PROGRAMS.has(program)) {
    let skipPattern = true;
    for (let i = 0; i < args.length; i += 1) {
      const arg = args[i]!;
      const lower = arg.toLowerCase();
      if (arg.startsWith("-")) {
        if (lower === "-e" || lower === "--regexp" || lower === "-f" || lower === "--file") {
          skipPattern = false;
          i += 1;
        }
        continue;
      }
      if (skipPattern) {
        skipPattern = false;
        continue;
      }
      collectSkillPath(arg, out);
    }
  }
}

function scanShell(text: string, depth: number, out: string[]): void {
  const words: string[] = [];
  let word = "";
  let quote: '"' | "'" | null = null;
  let redirect = false;

  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i]!;
    if ((ch === "\\" || ch === "`") && i + 1 < text.length) {
      const next = text[i + 1]!;
      const escapeInDoubleQuote = quote === '"' && next === '"';
      const escapeUnquoted =
        quote === null &&
        (next === '"' ||
          next === "'" ||
          next === " " ||
          next === ";" ||
          next === "|" ||
          next === "&" ||
          next === ">");
      if (escapeInDoubleQuote || escapeUnquoted) {
        word += next;
        i += 1;
        continue;
      }
    }
    if (quote === ch) {
      if (i + 1 < text.length && text[i + 1] === ch) {
        word += ch;
        i += 1;
      } else {
        quote = null;
      }
      continue;
    }
    if (quote === null && (ch === '"' || ch === "'")) {
      quote = ch;
      continue;
    }
    const separator =
      ch === ";" ||
      ch === "|" ||
      ch === "&" ||
      ch === "\n" ||
      ch === "\r" ||
      ch === "{" ||
      ch === "}";
    const whitespace = ch === " " || ch === "\t";
    if (quote !== null || !(whitespace || separator || ch === "<" || ch === ">")) {
      if (ch === "#" && quote === null && word.length === 0) {
        while (i + 1 < text.length && text[i + 1] !== "\n") i += 1;
      } else {
        word += ch;
      }
      continue;
    }
    if (word.length > 0) {
      if (!redirect) words.push(word);
      word = "";
      redirect = false;
    }
    if (separator) {
      inspectWords(words, depth, out);
      words.length = 0;
      redirect = false;
    } else if (ch === ">") {
      redirect = true;
    }
  }
  if (quote === null) {
    if (word.length > 0 && !redirect) words.push(word);
    inspectWords(words, depth, out);
  }
}

const utf8Encoder = new TextEncoder();

export function extractShellSkillReadPaths(command: string): string[] {
  if (!command || !/skill\.md/i.test(command)) return [];
  if (command.length > MAX_SHELL_COMMAND_BYTES) return [];
  if (utf8Encoder.encode(command).length > MAX_SHELL_COMMAND_BYTES) return [];
  const out: string[] = [];
  scanShell(command, 0, out);
  return out;
}
