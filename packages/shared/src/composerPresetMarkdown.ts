import type { Root } from "mdast";
import { parseMarkdownWithMath } from "./markdownMath.ts";

/** Offsets where Markdown already gives a preset-looking token another meaning. */
export function presetMarkdownRanges(text: string) {
  const ranges: Array<{ start: number; end: number }> = [];
  if (text.indexOf("*") === text.lastIndexOf("*") && !/[`~]|^(?: {4}|\t)/m.test(text))
    return ranges;

  function visit(node: Root | Root["children"][number]) {
    const start = node.position?.start.offset;
    const end = node.position?.end.offset;
    if (start === undefined || end === undefined) return;
    if (node.type === "code" || node.type === "inlineCode" || node.type === "thematicBreak") {
      ranges.push({ start, end });
    } else if ("children" in node) {
      if (node.type === "emphasis" && text[start] === "*") ranges.push({ start, end: start + 1 });
      node.children.forEach(visit);
    }
  }
  visit(parseMarkdownWithMath(text));
  return ranges;
}
