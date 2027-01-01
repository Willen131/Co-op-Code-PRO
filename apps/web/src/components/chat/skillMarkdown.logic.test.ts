import { describe, expect, it } from "vite-plus/test";

import { parseInlineTokens, parseSkillMarkdownBlocks } from "./skillMarkdown.logic";

describe("parseSkillMarkdownBlocks", () => {
  it("parses headings, code blocks, lists, blockquotes, hr, and paragraphs", () => {
    const md = [
      "# Title",
      "## Section",
      "#### Sub",
      "",
      "Intro line one",
      "line two.",
      "",
      "```ts",
      "const x = 1;",
      "```",
      "",
      "- Alpha",
      "- Beta",
      "",
      "1. First",
      "2. Second",
      "",
      "> Quoted line",
      "",
      "---",
    ].join("\n");

    expect(parseSkillMarkdownBlocks(md)).toEqual([
      { type: "heading", level: 1, text: "Title" },
      { type: "heading", level: 2, text: "Section" },
      { type: "heading", level: 3, text: "Sub" },
      { type: "paragraph", text: "Intro line one line two." },
      { type: "code", language: "ts", content: "const x = 1;" },
      { type: "list", ordered: false, items: ["Alpha", "Beta"] },
      { type: "list", ordered: true, items: ["First", "Second"] },
      { type: "blockquote", lines: ["Quoted line"] },
      { type: "hr" },
    ]);
  });

  it("preserves raw HTML tags like <script> as plain text without executing or stripping", () => {
    const xss = '<script>alert("xss")</script> and <img src=x onerror=alert(1)>';
    expect(parseSkillMarkdownBlocks(xss)).toEqual([{ type: "paragraph", text: xss }]);
    expect(parseInlineTokens(xss)).toEqual([{ type: "text", text: xss }]);
  });
});

describe("parseInlineTokens", () => {
  it("parses inline code, bold, italic, and safe http/https links", () => {
    const input =
      "Use `pnpm test` for **fast** *checks* via [Docs](https://example.com/docs) or [HTTP](http://example.com).";
    expect(parseInlineTokens(input)).toEqual([
      { type: "text", text: "Use " },
      { type: "code", text: "pnpm test" },
      { type: "text", text: " for " },
      { type: "bold", text: "fast" },
      { type: "text", text: " " },
      { type: "italic", text: "checks" },
      { type: "text", text: " via " },
      { type: "link", label: "Docs", href: "https://example.com/docs" },
      { type: "text", text: " or " },
      { type: "link", label: "HTTP", href: "http://example.com" },
      { type: "text", text: "." },
    ]);
  });

  it("blocks javascript:, data:, and relative/invalid link protocols", () => {
    const input =
      "Try [click](javascript:alert(1)) and [img](data:text/html,<script>) and [file](file:///etc/passwd)";
    expect(parseInlineTokens(input)).toEqual([
      { type: "text", text: "Try " },
      { type: "text", text: "click" },
      { type: "text", text: " and " },
      { type: "text", text: "img" },
      { type: "text", text: " and " },
      { type: "text", text: "file" },
    ]);
  });
});
