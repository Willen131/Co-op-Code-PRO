import { CHAT_MARKDOWN_REHYPE_PLUGINS } from "@coop-code/shared/markdownPipeline";
import type { Root } from "mdast";
import { renderToStaticMarkup } from "react-dom/server";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified, type Plugin } from "unified";
import { VFile } from "vfile";
import { describe, expect, it } from "vite-plus/test";

import { remarkCodexDirectives } from "@coop-code/shared/codexMarkdownDirectives";
import { remarkGithubAlerts } from "@coop-code/shared/markdownGithubAlerts";
import { createIncrementalMarkdownPlugin } from "./markdown-incremental";
import { remarkNormalizeListItemIndentation } from "@coop-code/shared/markdownListIndentation";

function render(source: string, incremental?: Plugin<[], Root>, parsedSources?: string[]) {
  let tree: Root | undefined;
  const observeParsing: Plugin<[], Root> = function () {
    const original = this.parser;
    if (original) {
      this.parser = (text, file) => {
        parsedSources?.push(text);
        return original(text, file);
      };
    }
  };
  const capture: Plugin<[], Root> = () => (root) => {
    tree = structuredClone(root);
  };
  const html = renderToStaticMarkup(
    <ReactMarkdown
      remarkPlugins={[
        observeParsing,
        capture,
        remarkGfm,
        remarkGithubAlerts,
        remarkNormalizeListItemIndentation,
        remarkCodexDirectives,
        ...(incremental ? [incremental] : []),
      ]}
      rehypePlugins={CHAT_MARKDOWN_REHYPE_PLUGINS}
    >
      {source}
    </ReactMarkdown>,
  );
  return { html, tree };
}

const prefix = "# Before\n\n```ts\nconst values = [1, 2];\n```\n\n";

describe("incremental Markdown parsing", () => {
  it("keeps the document prefix cached when list recovery parses contain fences", () => {
    const source =
      prefix +
      "-       first block\n\n        ```ts\n        const nested = 1;\n        ```\n\n        tail";
    const incremental = createIncrementalMarkdownPlugin();
    const parsedSources: string[] = [];
    expect(render(source, incremental, parsedSources)).toEqual(render(source));
    parsedSources.length = 0;
    const next = source + " more";
    expect(render(next, incremental, parsedSources)).toEqual(render(next));
    expect(parsedSources).not.toContain(next);
    expect(parsedSources.some((text) => text.startsWith("coop-markdown-inline-prefix:"))).toBe(
      true,
    );
  });

  it.each([
    "a\n===\n\nb\n---\n",
    "- first\n\n  continued\n\n- next\n",
    "> quoted\n>\n> ```js\n> abc\n> ```\n\nend",
    "<div>\nhello\n\n</div>\n\nend",
    "<div>\n前文🌍\n\n**正文**\n\n</div>\n\n尾段",
    "[ref]\n\n[ref]: /later",
    "a[^x]\n\n[^x]: note",
    "a | b\n--|--\na | b\n",
    "```\na\n```\n\nnext\n\n~~~\nb\n~~~\n\nmore",
    "\n\n\tcode\n\nmore",
    "text <https://example.com> *bold*",
    "> [!NOTE]\n> alert\n\n- [ ] task",
    "\uFEFFtext after a byte-order mark",
  ])("preserves the parse tree, positions, and HTML while streaming %j", (tail) => {
    const source = prefix + tail;
    const incremental = createIncrementalMarkdownPlugin();
    for (let end = 0; end <= source.length; end++) {
      const text = source.slice(0, end);
      expect(render(text, incremental), `prefix ${end}`).toEqual(render(text));
    }
  });

  it("flushes raw HTML text at Markdown boundaries without bypassing sanitization", () => {
    const incremental = createIncrementalMarkdownPlugin();
    const opening = prefix + '<div onclick="alert(1)">\n';
    for (const text of ["hello", "前文🌍", "a long run of raw text with a Unicode ending 🚀"]) {
      const before = opening + text;
      const middle = before + "\n\n**正文**";
      const end = middle + "\n\n</div>\n\nend";
      for (const [source, expected] of [
        [before, "<div>"],
        [middle, "<strong>正文</strong>"],
        [end, "<p>end</p>"],
      ] as const) {
        const streamed = render(source, incremental);
        expect(streamed).toEqual(render(source));
        expect(streamed.html).toContain(text);
        expect(streamed.html).toContain(expected);
        expect(streamed.html).not.toContain("onclick");
        expect(streamed.html).not.toContain("alert(1)");
      }
    }
  });

  it.each(["\r\n", "\r"])("preserves partial %j line endings", (newline) => {
    const source = (prefix + "next\n\n```\nlast\n```\n\nend").replaceAll("\n", newline);
    const incremental = createIncrementalMarkdownPlugin();
    for (let end = 0; end <= source.length; end++) {
      const text = source.slice(0, end);
      expect(render(text, incremental)).toEqual(render(text));
    }
  });

  it("updates earlier references when definitions arrive after the cached prefix", () => {
    const before = "[later] and footnote[^note]\n\n" + prefix;
    const incremental = createIncrementalMarkdownPlugin();
    for (const tail of ["text", "[later]: /target", "[later]: /target\n\n[^note]: a note"]) {
      expect(render(before + tail, incremental)).toEqual(render(before + tail));
    }
  });

  it("handles edits, replacements, and repeated renders without leaking transformed nodes", () => {
    const incremental = createIncrementalMarkdownPlugin();
    const documents = [
      prefix + "- first\n - second",
      prefix + "> [!NOTE]\n> transformed alert",
      prefix + "plain text",
      "replacement without fences",
      prefix.replace("Before", "Edited") + "edited prefix",
      prefix + "plain text",
      prefix + "plain text",
    ];
    for (const document of documents) {
      expect(render(document, incremental)).toEqual(render(document));
    }
  });

  it("does not freeze unclosed, nested, indented, or mismatched fences", () => {
    const prefixes = [
      "```\nopen\n\n",
      "````\n```\n\n",
      "> ```\n> code\n> ```\n\n",
      "- ```\n  code\n  ```\n\n",
      "    ```\n    code\n    ```\n\n",
      "<script>\n```\ncode\n```\n\n",
    ];
    for (const start of prefixes) {
      const incremental = createIncrementalMarkdownPlugin();
      for (const tail of ["", "text", "\n```\n", "\n```\n\nnext"]) {
        expect(render(start + tail, incremental)).toEqual(render(start + tail));
      }
    }
  });

  it("reuses the incremental prefix cache across frames on a frozen processor", () => {
    const parsedSources: string[] = [];
    const observeParsing: Plugin<[], Root> = function () {
      const original = this.parser;
      if (original) {
        this.parser = (text, file) => {
          parsedSources.push(text);
          return original(text, file);
        };
      }
    };
    const processor = unified()
      .use(remarkParse)
      .use(observeParsing)
      .use(createIncrementalMarkdownPlugin())
      .freeze();

    const frame1 = prefix + "frame 1";
    const frame2 = prefix + "frame 1 and 2";
    const frame3 = prefix + "frame 1 and 2 and 3";
    for (const text of [frame1, frame2, frame3]) {
      const file = new VFile(text);
      processor.runSync(processor.parse(file), file);
    }

    expect(parsedSources).toEqual([frame1, "frame 1 and 2", "frame 1 and 2 and 3"]);
  });

  it("reuses read-only prefix node references without deep cloning on subsequent frames", () => {
    const seenHeadingNodes: unknown[] = [];
    const seenCodeNodes: unknown[] = [];
    const inspect: Plugin<[], Root> = () => (root) => {
      seenHeadingNodes.push(root.children[0]);
      seenCodeNodes.push(root.children[1]);
    };
    const processor = unified()
      .use(remarkParse)
      .use(inspect)
      .use(createIncrementalMarkdownPlugin())
      .freeze();

    for (const tail of ["frame 1", "frame 1 and 2", "frame 1 and 2 and 3"]) {
      const file = new VFile(prefix + tail);
      processor.runSync(processor.parse(file), file);
    }

    expect(seenHeadingNodes).toHaveLength(3);
    expect(seenHeadingNodes[1]).toBe(seenHeadingNodes[2]);
    expect(seenCodeNodes[1]).toBe(seenCodeNodes[2]);
  });

  it("keeps mutated alert blocks inside a cached prefix clean across repeated renders", () => {
    const alertPrefix = "> [!NOTE]\n> pinned alert\n\n```ts\nconst x = 1;\n```\n\n";
    const incremental = createIncrementalMarkdownPlugin();
    for (const tail of ["first", "first second", "first second third"]) {
      expect(render(alertPrefix + tail, incremental)).toEqual(render(alertPrefix + tail));
    }
  });

  it("caches fenced prefixes separated by whitespace-only blank lines and resets on replacement", () => {
    const parsedSources: string[] = [];
    const observeParsing: Plugin<[], Root> = function () {
      const original = this.parser;
      if (original) {
        this.parser = (text, file) => {
          parsedSources.push(text);
          return original(text, file);
        };
      }
    };
    const processor = unified()
      .use(remarkParse)
      .use(observeParsing)
      .use(createIncrementalMarkdownPlugin())
      .freeze();

    const spacedPrefix = "```ts\nconst n = 1;\n```\n  \t \n";
    for (const text of [
      spacedPrefix + "a",
      spacedPrefix + "ab",
      "replaced plain doc",
      spacedPrefix + "ab",
    ]) {
      const file = new VFile(text);
      processor.runSync(processor.parse(file), file);
    }

    expect(parsedSources).toEqual([
      spacedPrefix + "a",
      "ab",
      "replaced plain doc",
      spacedPrefix + "ab",
    ]);
  });
});
