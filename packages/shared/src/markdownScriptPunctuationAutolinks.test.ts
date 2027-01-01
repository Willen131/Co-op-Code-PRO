import type { Link, Root, RootContent } from "mdast";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified } from "unified";
import { describe, expect, it } from "vite-plus/test";

import { remarkEndAutolinksAtScriptPunctuation } from "./markdownScriptPunctuationAutolinks.ts";

function parseLinks(markdown: string) {
  const processor = unified()
    .use(remarkParse)
    .use(remarkGfm)
    .use(remarkEndAutolinksAtScriptPunctuation);
  const tree = processor.runSync(processor.parse(markdown), markdown) as Root;
  const links: Link[] = [];
  const collect = (node: RootContent) => {
    if (node.type === "link") links.push(node);
    else if ("children" in node) (node.children as RootContent[]).forEach(collect);
  };
  tree.children.forEach(collect);
  return { tree, links };
}

describe("remarkEndAutolinksAtScriptPunctuation", () => {
  it("stops bare URLs before Chinese, Japanese, and Arabic punctuation", () => {
    const zh = parseLinks("访问 https://example.com/docs，查看说明。");
    expect(zh.links.map((link) => link.url)).toEqual(["https://example.com/docs"]);

    const ar = parseLinks("زر https://example.com/ar، ثم تابع؟");
    expect(ar.links.map((link) => link.url)).toEqual(["https://example.com/ar"]);
  });

  it("splits consecutive bare URLs separated only by CJK punctuation", () => {
    const { links } = parseLinks("https://a.example，https://b.example，https://c.example。");
    expect(links.map((link) => link.url)).toEqual([
      "https://a.example",
      "https://b.example",
      "https://c.example",
    ]);
  });

  it("closes emphasis around a bare URL followed by fullwidth punctuation", () => {
    const { tree, links } = parseLinks("**https://example.com**，后续");
    expect(links.map((link) => link.url)).toEqual(["https://example.com"]);
    const paragraph = tree.children[0];
    expect(paragraph?.type).toBe("paragraph");
    if (paragraph?.type === "paragraph") {
      expect(paragraph.children[0]?.type).toBe("strong");
    }
  });

  it("preserves explicit markdown links and URLs containing earlier Unicode characters", () => {
    const explicit = parseLinks("[文档](https://example.com/a，b)");
    expect(explicit.links.map((link) => link.url)).toEqual(["https://example.com/a，b"]);

    const unicodeUrl = parseLinks("https://example.com/文档，说明");
    expect(unicodeUrl.links.map((link) => link.url)).toEqual(["https://example.com/文档，说明"]);
  });
});
