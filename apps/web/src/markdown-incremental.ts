import type { Root, RootContent } from "mdast";
import type { Parser as UnifiedParser, Plugin } from "unified";

type Parser = UnifiedParser<Root>;

interface CachedPrefixNode {
  readonly pristine: RootContent;
  clean: boolean | undefined;
}

interface ParsedPrefix {
  source: string;
  offset: number;
  line: number;
  entries: CachedPrefixNode[];
}

interface PendingPrefixVerification {
  readonly root: Root;
  readonly entries: readonly CachedPrefixNode[];
  readonly fromIndex: number;
  readonly toIndex: number;
}

function hasDefinitions(node: Root | RootContent): boolean {
  return (
    node.type === "definition" ||
    node.type === "footnoteDefinition" ||
    ("children" in node && node.children.some((child) => hasDefinitions(child)))
  );
}

function shiftPositions(node: Root | RootContent, offset: number, lines: number): void {
  if (node.position) {
    for (const point of [node.position.start, node.position.end]) {
      if (point.offset !== undefined) point.offset += offset;
      point.line += lines;
    }
  }
  if ("children" in node) {
    for (const child of node.children) shiftPositions(child, offset, lines);
  }
}

function cloneMdastValue<T>(value: T): T {
  if (value === null || typeof value !== "object") return value;
  if (Array.isArray(value)) {
    const out = new Array(value.length);
    for (let i = 0; i < value.length; i += 1) {
      out[i] = cloneMdastValue(value[i]);
    }
    return out as unknown as T;
  }
  const source = value as Record<string, unknown>;
  const out: Record<string, unknown> = {};
  for (const key in source) {
    if (Object.hasOwn(source, key)) {
      out[key] = cloneMdastValue(source[key]);
    }
  }
  return out as T;
}

function mdastValuesEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (a === null || b === null || typeof a !== "object" || typeof b !== "object") return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
      if (!mdastValuesEqual(a[i], b[i])) return false;
    }
    return true;
  }
  const objA = a as Record<string, unknown>;
  const objB = b as Record<string, unknown>;
  let countA = 0;
  for (const key in objA) {
    if (!Object.hasOwn(objA, key)) continue;
    countA += 1;
    if (!Object.hasOwn(objB, key) || !mdastValuesEqual(objA[key], objB[key])) return false;
  }
  let countB = 0;
  for (const key in objB) {
    if (Object.hasOwn(objB, key)) countB += 1;
  }
  return countA === countB;
}

function snapshotNewPrefixEntries(
  nodes: ReadonlyArray<RootContent>,
  startIndex: number,
  endExclusive: number,
): CachedPrefixNode[] {
  const out = new Array<CachedPrefixNode>(endExclusive - startIndex);
  for (let i = startIndex; i < endExclusive; i += 1) {
    out[i - startIndex] = { pristine: cloneMdastValue(nodes[i]!), clean: undefined };
  }
  return out;
}

function blankLineSeparatorLength(source: string, index: number): number {
  if (source.charCodeAt(index) !== 10) return 0;
  let cursor = index + 1;
  while (cursor < source.length) {
    const code = source.charCodeAt(cursor);
    if (code === 32 || code === 9) {
      cursor += 1;
      continue;
    }
    return code === 10 ? cursor - index + 1 : 0;
  }
  return 0;
}

// Cache completed fences followed by blank lines; document-wide definitions require a full parse.
function createIncrementalMarkdownParser(
  parse: Parser,
  onPendingVerification: (pending: PendingPrefixVerification | undefined) => void,
): Parser {
  let cached: ParsedPrefix | undefined;

  return (source, file) => {
    onPendingVerification(undefined);
    const prefix = cached && source.startsWith(cached.source) ? cached : undefined;
    // Streaming CR may become CRLF; parsing a suffix separately would strip an internal BOM.
    const checkRegion = prefix ? source.slice(prefix.offset) : source;
    if (checkRegion.includes("\r") || checkRegion.includes("\uFEFF")) {
      if (!prefix) cached = undefined;
      return parse(source, file);
    }

    let root: Root;
    if (prefix) {
      root = parse(checkRegion, file);
      if (hasDefinitions(root)) return parse(source, file);
      shiftPositions(root, prefix.offset, prefix.line - 1);
      if (root.position) root.position.start = { line: 1, column: 1, offset: 0 };
      const combined = new Array<RootContent>(prefix.entries.length + root.children.length);
      for (let i = 0; i < prefix.entries.length; i += 1) {
        const entry = prefix.entries[i]!;
        // Reuse verified read-only prefix nodes directly; clone only nodes remark transforms mutate.
        combined[i] = entry.clean === true ? entry.pristine : cloneMdastValue(entry.pristine);
      }
      for (let i = 0; i < root.children.length; i += 1) {
        combined[prefix.entries.length + i] = root.children[i]!;
      }
      root.children = combined;
    } else {
      cached = undefined;
      root = parse(source, file);
      if (hasDefinitions(root)) return root;
    }

    for (let index = root.children.length - 1; index >= 0; index--) {
      const node = root.children[index];
      if (node?.type !== "code") continue;
      const start = node.position?.start.offset;
      const end = node.position?.end.offset;
      if (start === undefined || end === undefined) continue;
      if (prefix && end < prefix.offset) break;
      const separatorLength = blankLineSeparatorLength(source, end);
      if (separatorLength === 0) continue;
      const value = source.slice(start, end);
      const opening = /^ {0,3}(`{3,}|~{3,})[^\n]*\n/.exec(value)?.[1];
      if (!opening) continue;
      const lastLine = value.slice(value.lastIndexOf("\n") + 1);
      const closing = new RegExp(`^ {0,3}${opening[0]}{${opening.length},}[ \\t]*$`);
      if (!closing.test(lastLine)) continue;
      const offset = end + separatorLength;
      const reuseOldCount =
        prefix && index + 1 >= prefix.entries.length ? prefix.entries.length : 0;
      const newEntries = snapshotNewPrefixEntries(root.children, reuseOldCount, index + 1);
      const entries = reuseOldCount > 0 ? [...prefix!.entries, ...newEntries] : newEntries;
      cached = {
        source: source.slice(0, offset),
        offset,
        line: node.position!.end.line + 2,
        entries,
      };
      onPendingVerification({
        root,
        entries,
        fromIndex: reuseOldCount,
        toIndex: index + 1,
      });
      break;
    }
    return root;
  };
}

/** Use one cache per streaming renderer; extra syntax plugins require the normal parser. */
export function createIncrementalMarkdownPlugin(): Plugin<[], Root> {
  let parser: Parser | undefined;
  let pendingVerification: PendingPrefixVerification | undefined;
  return function () {
    const original = this.parser;
    if (!original) return;
    parser ??= createIncrementalMarkdownParser(
      (source, file) => original(source, file) as Root,
      (pending) => {
        pendingVerification = pending;
      },
    );
    const parseDocument = parser;
    // ReactMarkdown and list recovery parse nested text second; only the outer document parse uses the cache.
    let documentParsed = false;
    this.parser = (source, file) => {
      if (documentParsed || source.startsWith("coop-markdown-inline-prefix:")) {
        return original(source, file);
      }
      documentParsed = true;
      try {
        return parseDocument(source, file);
      } catch (error) {
        documentParsed = false;
        throw error;
      }
    };
    return (tree) => {
      documentParsed = false;
      const pending = pendingVerification;
      pendingVerification = undefined;
      if (pending === undefined || pending.root !== tree) return;
      for (let i = pending.fromIndex; i < pending.toIndex; i += 1) {
        const entry = pending.entries[i];
        if (!entry) continue;
        entry.clean =
          i < tree.children.length && mdastValuesEqual(tree.children[i], entry.pristine);
      }
    };
  };
}
