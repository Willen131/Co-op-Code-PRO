import { githubHeadingSlug } from "./markdownFragments";

// Definitions, footnotes, raw HTML, container directives and display math can tie blocks together.
const DOCUMENT_WIDE_SYNTAX = /^ {0,3}(?:\[[^\]\n]+\]:|<[A-Za-z!?/]|:::|\$\$)|\[\^/m;
// A backtick fence's info string cannot contain a backtick, so "```a``` is inline" is a code span.
const FENCE_PATTERN = /^ {0,3}(`{3,}(?![^`\n]*`)|~{3,})/;
// After a blank line these still continue the previous block: a list item or indented content.
const CONTINUATION_PATTERN = /^(?:[ \t]|(?:[-*+]|\d{1,9}[.)])(?:[ \t]|$))/;
// Claude insight fences render as one callout, so they stay in one block until the closing rule.
const INSIGHT_OPEN_PATTERN = /^( {0,3})(`?)★ Insight[ \t]+─{3,}\2[ \t]*$/u;
const INSIGHT_CLOSE_PATTERN = /^( {0,3})(`?)─{3,}\2[ \t]*$/u;
// An ATX heading, also inside a list item or blockquote; group 1 is its text.
const ATX_HEADING_PATTERN =
  /^(?:[ \t]*(?:>|[-*+](?=[ \t])|\d{1,9}[.)](?=[ \t])))*[ \t]*#{1,6}(?:[ \t]+(.*?))?(?:[ \t]+#+)?[ \t]*$/;
// Setext headings may span a paragraph and containers, so leave their parsing to the renderer.
const SETEXT_UNDERLINE_PATTERN =
  /^(?:[ \t]*(?:>|[-*+](?=[ \t])|\d{1,9}[.)](?=[ \t])))*[ \t]*(?:=+|-+)[ \t]*$/;

function scanMarkdownBlocks(
  text: string,
  startOffset: number,
  initialHeadingKeys: ReadonlySet<string>,
): {
  readonly blocks: string[];
  readonly closedBlockCount: number;
  readonly closedEnd: number;
  readonly closedHeadingKeys: Set<string>;
} | null {
  const blocks: string[] = [];
  let blockStart = startOffset;
  let lineStart = startOffset;
  let fence: string | null = null;
  let fenceIndent = 0;
  let afterBlankLine = false;
  let insightIndent: string | null = null;
  const closedHeadingKeys = new Set<string>(initialHeadingKeys);
  const openBlockHeadingKeys: string[] = [];
  const workingHeadingKeys = new Set<string>(initialHeadingKeys);

  const needsWholeHeading = (headingText: string | undefined) => {
    if (headingText === undefined) return false;
    // Inline syntax and path/directive colons need the renderer before their slug is known.
    if (/[`*_~[\]<&\\!$]|:(?!\s|$)/.test(headingText)) return true;
    const key = githubHeadingSlug(headingText);
    if (!key) return false;
    if (workingHeadingKeys.has(key)) return true;
    workingHeadingKeys.add(key);
    openBlockHeadingKeys.push(key);
    return false;
  };
  const headingNeedsWholeDocument = (line: string, mayUnderline = true) =>
    (mayUnderline && SETEXT_UNDERLINE_PATTERN.test(line)) ||
    needsWholeHeading(ATX_HEADING_PATTERN.exec(line)?.[1]);
  // Only a line right after paragraph text can underline it; elsewhere "---" is a thematic break.
  let afterContentLine = false;
  const textLength = text.length;
  while (lineStart <= textLength) {
    const newlineIndex = text.indexOf("\n", lineStart);
    const lineEnd = newlineIndex === -1 ? textLength : newlineIndex;
    const line = text.slice(lineStart, lineEnd);
    const opener = FENCE_PATTERN.exec(line)?.[1];
    const mayUnderline = afterContentLine;
    afterContentLine = false;
    if (fence !== null) {
      // A line left of an indented fence may end the list item holding it, which isn't tracked.
      if (/\S/.test(line.slice(0, fenceIndent))) {
        let restStart = lineStart;
        while (restStart <= textLength) {
          const restNewline = text.indexOf("\n", restStart);
          const restEnd = restNewline === -1 ? textLength : restNewline;
          if (headingNeedsWholeDocument(text.slice(restStart, restEnd))) return null;
          if (restNewline === -1) break;
          restStart = restNewline + 1;
        }
        break;
      }
      if (
        opener &&
        opener[0] === fence[0] &&
        opener.length >= fence.length &&
        line.trim() === opener
      ) {
        fence = null;
      }
    } else if (insightIndent !== null && INSIGHT_CLOSE_PATTERN.exec(line)?.[1] === insightIndent) {
      insightIndent = null;
      afterBlankLine = false;
    } else if (line.trim() === "") {
      afterBlankLine = true;
    } else {
      if (
        afterBlankLine &&
        insightIndent === null &&
        lineStart > blockStart &&
        !CONTINUATION_PATTERN.test(line)
      ) {
        blocks.push(text.slice(blockStart, lineStart));
        blockStart = lineStart;
        for (const key of openBlockHeadingKeys) closedHeadingKeys.add(key);
        openBlockHeadingKeys.length = 0;
      }
      // Register this line only after closing the preceding block: the tail will be rescanned.
      if (headingNeedsWholeDocument(line, mayUnderline)) return null;
      afterContentLine = opener === undefined;
      afterBlankLine = false;
      if (insightIndent === null) insightIndent = INSIGHT_OPEN_PATTERN.exec(line)?.[1] ?? null;
      fence = opener ?? null;
      if (opener) fenceIndent = line.indexOf(opener);
    }
    if (newlineIndex === -1) break;
    lineStart = newlineIndex + 1;
  }
  const closedBlockCount = blocks.length;
  blocks.push(text.slice(blockStart));
  return { blocks, closedBlockCount, closedEnd: blockStart, closedHeadingKeys };
}

/**
 * Cuts Markdown at blank lines that close every open block, so each piece renders exactly as it
 * would inside the whole text. Returns null when the text uses syntax that spans blocks, such as
 * headings with the same slug, whose ids are numbered across the whole text.
 */
export function splitMarkdownBlocks(text: string): string[] | null {
  // remark-parse strips a leading BOM before recognizing the first heading.
  if (text.startsWith("\ufeff") || text.includes("\r") || DOCUMENT_WIDE_SYNTAX.test(text))
    return null;
  return scanMarkdownBlocks(text, 0, EMPTY_HEADING_KEYS)?.blocks ?? null;
}

const EMPTY_HEADING_KEYS: ReadonlySet<string> = new Set();

/**
 * Incremental block splitter for streaming Markdown: caches closed prefix blocks and only
 * rescans the trailing open block on appends.
 */
export function createIncrementalMarkdownBlockSplitter(): (text: string) => string[] | null {
  let lastText: string | undefined;
  let lastResult: string[] | null = null;
  let cachedPrefix = "";
  let cachedClosedBlocks: ReadonlyArray<string> = [];
  let cachedClosedHeadingKeys: ReadonlySet<string> = EMPTY_HEADING_KEYS;
  return (text: string): string[] | null => {
    if (text === lastText) return lastResult;
    lastText = text;
    if (text.startsWith("\ufeff")) {
      cachedPrefix = "";
      cachedClosedBlocks = [];
      cachedClosedHeadingKeys = EMPTY_HEADING_KEYS;
      lastResult = null;
      return null;
    }
    const canReusePrefix =
      cachedPrefix.length > 0 &&
      text.length >= cachedPrefix.length &&
      text.startsWith(cachedPrefix);
    const scanStart = canReusePrefix ? cachedPrefix.length : 0;
    const tail = scanStart === 0 ? text : text.slice(scanStart);
    if (tail.includes("\r") || DOCUMENT_WIDE_SYNTAX.test(tail)) {
      if (!canReusePrefix) {
        cachedPrefix = "";
        cachedClosedBlocks = [];
        cachedClosedHeadingKeys = EMPTY_HEADING_KEYS;
      }
      lastResult = null;
      return null;
    }
    const result = scanMarkdownBlocks(
      text,
      scanStart,
      canReusePrefix ? cachedClosedHeadingKeys : EMPTY_HEADING_KEYS,
    );
    if (result === null) {
      if (!canReusePrefix) {
        cachedPrefix = "";
        cachedClosedBlocks = [];
        cachedClosedHeadingKeys = EMPTY_HEADING_KEYS;
      }
      lastResult = null;
      return null;
    }
    const mergedBlocks =
      canReusePrefix && cachedClosedBlocks.length > 0
        ? [...cachedClosedBlocks, ...result.blocks]
        : result.blocks;
    if (result.closedBlockCount > 0) {
      cachedPrefix = text.slice(0, result.closedEnd);
      cachedClosedBlocks = mergedBlocks.slice(0, mergedBlocks.length - 1);
      cachedClosedHeadingKeys = result.closedHeadingKeys;
    } else if (!canReusePrefix) {
      cachedPrefix = "";
      cachedClosedBlocks = [];
      cachedClosedHeadingKeys = EMPTY_HEADING_KEYS;
    }
    lastResult = mergedBlocks;
    return mergedBlocks;
  };
}
