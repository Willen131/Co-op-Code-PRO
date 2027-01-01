import {
  renderTokenLines,
  type DiffsHighlighter,
  type DiffsThemeNames,
  type ThemedToken,
  type TokensResult,
} from "@pierre/diffs";

export const HIGHLIGHTED_CODE_CHUNK_SIZE = 50;
export type HighlightedLineNode = ReturnType<typeof renderTokenLines>[number];
export type HighlightedLineChunk = readonly HighlightedLineNode[];
export type HighlightedCodeDocument = {
  type: "root";
  children: ReturnType<typeof renderTokenLines>;
  lineChunks: readonly HighlightedLineChunk[];
};

const NEWLINE_TEXT_NODE = { type: "text" as const, value: "\n" };

function chunkLineNodes(lines: readonly HighlightedLineNode[]): HighlightedLineChunk[] {
  if (lines.length <= HIGHLIGHTED_CODE_CHUNK_SIZE) {
    return lines.length === 0 ? [] : [lines];
  }
  const chunks: HighlightedLineChunk[] = [];
  for (let i = 0; i < lines.length; i += HIGHLIGHTED_CODE_CHUNK_SIZE) {
    chunks.push(lines.slice(i, i + HIGHLIGHTED_CODE_CHUNK_SIZE));
  }
  return chunks;
}

function flattenLineChunks(
  chunks: readonly HighlightedLineChunk[],
): ReturnType<typeof renderTokenLines> {
  let totalLines = 0;
  for (let i = 0; i < chunks.length; i += 1) {
    totalLines += chunks[i]!.length;
  }
  if (totalLines === 0) return [];
  const children = new Array<HighlightedLineNode>(totalLines * 2 - 1);
  let cursor = 0;
  for (let c = 0; c < chunks.length; c += 1) {
    const chunk = chunks[c]!;
    for (let i = 0; i < chunk.length; i += 1) {
      if (cursor > 0) {
        children[cursor] = NEWLINE_TEXT_NODE as unknown as HighlightedLineNode;
        cursor += 1;
      }
      children[cursor] = chunk[i]!;
      cursor += 1;
    }
  }
  return children;
}

function highlightedDocument(
  result: TokensResult,
  lineChunks: readonly HighlightedLineChunk[],
): HighlightedCodeDocument {
  let cachedChildren: ReturnType<typeof renderTokenLines> | undefined;
  const codeNode = {
    type: "element" as const,
    tagName: "code",
    properties: {},
    get children() {
      cachedChildren ??= flattenLineChunks(lineChunks);
      return cachedChildren;
    },
  };
  return {
    type: "root" as const,
    lineChunks,
    children: [
      {
        type: "element" as const,
        tagName: "pre",
        properties: {
          class: "diffs",
          style:
            result.rootStyle === false
              ? undefined
              : (result.rootStyle ??
                [
                  result.fg != null ? `color:${result.fg}` : "",
                  result.bg != null ? `background-color:${result.bg}` : "",
                ]
                  .filter(Boolean)
                  .join(";")),
          tabIndex: 0,
        },
        children: [codeNode],
      },
    ],
  };
}

export function highlightCodeToHast(
  highlighter: DiffsHighlighter,
  code: string,
  language: string,
  theme: DiffsThemeNames,
): HighlightedCodeDocument {
  const result = highlighter.codeToTokens(code, { lang: language, theme });
  return highlightedDocument(result, chunkLineNodes(renderTokenLines(result.tokens, {})));
}

export function createIncrementalHighlightedDocument(
  highlighter: DiffsHighlighter,
  language: string,
  theme: DiffsThemeNames,
) {
  const options = { lang: language, theme };
  let shell: TokensResult | undefined;
  let tokenizer: ReturnType<DiffsHighlighter["createStreamTokenizer"]> | undefined;
  let previous = "";
  const completedChunks: HighlightedLineChunk[] = [];
  let activeLines: HighlightedLineNode[] = [];

  function dispose() {
    tokenizer?.dispose();
    tokenizer = undefined;
    previous = "";
    completedChunks.length = 0;
    activeLines = [];
  }

  return Object.assign(
    (code: string) => {
      // ANSI and partial CRLF sequences need the full-source normalization path.
      if (language === "ansi" || code.includes("\r")) {
        dispose();
        return highlightCodeToHast(highlighter, code, language, theme);
      }
      if (!code.startsWith(previous)) dispose();
      // Created on first use so an unknown language throws inside the caller's fallback.
      shell ??= highlighter.codeToTokens("", options);
      tokenizer ??= highlighter.createStreamTokenizer(options);
      const update = tokenizer.enqueue(code.slice(previous.length));
      if (update instanceof Promise) {
        dispose();
        void update.catch(() => {});
        return highlightCodeToHast(highlighter, code, language, theme);
      }
      previous = code;
      let line: ThemedToken[] = [];
      for (const token of update.stable) {
        if (token.content === "\n") {
          for (const rendered of renderTokenLines([line], {})) {
            activeLines.push(rendered);
            if (activeLines.length >= HIGHLIGHTED_CODE_CHUNK_SIZE) {
              completedChunks.push(activeLines);
              activeLines = [];
            }
          }
          line = [];
        } else line.push(token);
      }
      const tailLines = [...activeLines, ...renderTokenLines([update.unstable], {})];
      const tailChunks = chunkLineNodes(tailLines);
      // Completed 50-line chunks keep stable identity while only the final chunk updates.
      return highlightedDocument(shell, [...completedChunks, ...tailChunks]);
    },
    { dispose },
  );
}
