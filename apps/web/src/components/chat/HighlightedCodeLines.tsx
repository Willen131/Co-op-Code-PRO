import { toHtml } from "hast-util-to-html";
import { toJsxRuntime } from "hast-util-to-jsx-runtime";
import { cloneElement, isValidElement, memo, type DOMAttributes } from "react";
import { Fragment, jsx, jsxs } from "react/jsx-runtime";

import {
  HIGHLIGHTED_CODE_CHUNK_SIZE,
  type HighlightedLineChunk,
  type highlightCodeToHast,
} from "../../lib/incrementalHighlighting";

type HighlightedRoot = ReturnType<typeof highlightCodeToHast>;
type HighlightedNode = HighlightedRoot["children"][number];
const runtime = { Fragment, jsx, jsxs };

function elementShell(node: Extract<HighlightedNode, { type: "element" }>) {
  const element = toJsxRuntime(
    { type: "element", tagName: node.tagName, properties: node.properties, children: [] },
    runtime,
  );
  if (!isValidElement<DOMAttributes<HTMLElement>>(element)) {
    throw new Error("Expected a highlighted code element");
  }
  return element;
}

const HighlightedLine = memo(function HighlightedLine({ node }: { node: HighlightedNode }) {
  if (node.type !== "element") return toJsxRuntime(node, runtime);
  return cloneElement(elementShell(node), {
    dangerouslySetInnerHTML: { __html: toHtml({ type: "root", children: node.children }) },
  });
});

const HighlightedLineChunkView = memo(function HighlightedLineChunkView({
  lines,
  isFirstChunk,
}: {
  lines: HighlightedLineChunk;
  isFirstChunk: boolean;
}) {
  return (
    <>
      {lines.map((line, index) => (
        // Appending tokens and lines preserves line positions within each 50-line chunk.
        // oxlint-disable-next-line react/no-array-index-key
        <Fragment key={index}>
          {!isFirstChunk || index > 0 ? "\n" : null}
          <HighlightedLine node={line} />
        </Fragment>
      ))}
    </>
  );
});

function fallbackChunksFromChildren(children: readonly HighlightedNode[]): HighlightedLineChunk[] {
  const lines: HighlightedNode[] = [];
  for (let i = 0; i < children.length; i += 1) {
    const child = children[i]!;
    if (child.type === "text" && child.value === "\n") continue;
    lines.push(child);
  }
  const chunks: HighlightedLineChunk[] = [];
  for (let i = 0; i < lines.length; i += HIGHLIGHTED_CODE_CHUNK_SIZE) {
    chunks.push(lines.slice(i, i + HIGHLIGHTED_CODE_CHUNK_SIZE));
  }
  return chunks;
}

/** Preserve completed 50-line chunks' DOM to avoid reparsing unchanged tokens. */
export function HighlightedCodeLines({ root }: { root: HighlightedRoot }) {
  const pre = root.children[0];
  if (pre?.type !== "element" || pre.tagName !== "pre") return toJsxRuntime(root, runtime);
  const code = pre.children[0];
  if (code?.type !== "element" || code.tagName !== "code") return toJsxRuntime(root, runtime);
  const chunks = root.lineChunks ?? fallbackChunksFromChildren(code.children);
  return cloneElement(
    elementShell(pre),
    undefined,
    cloneElement(
      elementShell(code),
      undefined,
      chunks.map((chunk, chunkIndex) => (
        // Completed chunks keep stable indices and references while streaming.
        // oxlint-disable-next-line react/no-array-index-key
        <HighlightedLineChunkView key={chunkIndex} lines={chunk} isFirstChunk={chunkIndex === 0} />
      )),
    ),
  );
}
