import { describe, expect, it } from "vite-plus/test";

import {
  deriveFileReadFailureDetails,
  deriveThinkingSummary,
  parseFileReadContent,
} from "./fileReadDisplay.logic";

describe("parseFileReadContent", () => {
  it("strips slash-prefixed Windows path header, Showing lines banner, and bare empty 2: prefixes", () => {
    const raw = [
      "/F:/sample-workspace/notes/intro-notes.txt",
      "Showing lines 1-4 of 19",
      "1: 大家好，欢迎来到 Co-op Code",
      "2:",
      "3:   这是一行带缩进的正文",
      "4: 收尾段落",
    ].join("\n");

    const parsed = parseFileReadContent({
      rawText: raw,
      workspaceRoot: "F:\\sample-workspace",
    });

    expect(parsed.cleanPath).toBe("notes/intro-notes.txt");
    expect(parsed.shortPath).toBe("notes/intro-notes.txt");
    expect(parsed.collapsedTitle).toBe("读取 notes/intro-notes.txt (第 1–4 行)");
    expect(parsed.rangeBadge).toBe("1–4 / 共 19 行");
    expect(parsed.startLine).toBe(1);
    expect(parsed.endLine).toBe(4);
    expect(parsed.totalLines).toBe(19);
    expect(parsed.lines).toEqual([
      { lineNumber: 1, text: "大家好，欢迎来到 Co-op Code" },
      { lineNumber: 2, text: "" },
      { lineNumber: 3, text: "  这是一行带缩进的正文" },
      { lineNumber: 4, text: "收尾段落" },
    ]);
    expect(parsed.copyText).toBe("大家好，欢迎来到 Co-op Code\n\n  这是一行带缩进的正文\n收尾段落");
  });

  it("strips <file> wrapper tags, EOF footer, and 00001| pipe prefixes", () => {
    const raw = [
      '<file path="/Users/alice/repo/src/utils/math.ts">',
      "00001| export function add(a: number, b: number) {",
      "00002|",
      "00003|   return a + b;",
      "00004| }",
      "",
      "(End of file - total 4 lines)",
      "</file>",
    ].join("\n");

    const parsed = parseFileReadContent({
      rawText: raw,
      workspaceRoot: "/Users/alice/repo",
    });

    expect(parsed.cleanPath).toBe("src/utils/math.ts");
    expect(parsed.shortPath).toBe("utils/math.ts");
    expect(parsed.collapsedTitle).toBe("读取 utils/math.ts");
    expect(parsed.rangeBadge).toBe("共 4 行");
    expect(parsed.lines).toEqual([
      { lineNumber: 1, text: "export function add(a: number, b: number) {" },
      { lineNumber: 2, text: "" },
      { lineNumber: 3, text: "  return a + b;" },
      { lineNumber: 4, text: "}" },
    ]);
    expect(parsed.copyText).toBe(
      "export function add(a: number, b: number) {\n\n  return a + b;\n}",
    );
  });

  it.each([
    {
      name: "arrow prefix format (Claude Read style) with parenthesized range header",
      raw: "(Showing lines 10 to 12 of 50)\n    10→const x = 1;\n    11→\n    12→export { x };",
      expectedLines: [
        { lineNumber: 10, text: "const x = 1;" },
        { lineNumber: 11, text: "" },
        { lineNumber: 12, text: "export { x };" },
      ],
      expectedBadge: "10–12 / 共 50 行",
    },
    {
      name: "tab prefix format with Lines X-Y of Z header",
      raw: "Lines 5-6 of 20\n   5\talpha\n   6\t",
      expectedLines: [
        { lineNumber: 5, text: "alpha" },
        { lineNumber: 6, text: "" },
      ],
      expectedBadge: "5–6 / 共 20 行",
    },
  ])("parses $name", ({ raw, expectedLines, expectedBadge }) => {
    const parsed = parseFileReadContent({ rawText: raw, filePath: "src/index.ts" });
    expect(parsed.lines).toEqual(expectedLines);
    expect(parsed.rangeBadge).toBe(expectedBadge);
  });

  it("auto-numbers plain text from startLine and formats title/badge variants", () => {
    const plain = parseFileReadContent({
      rawText: "first line\nsecond line\n",
      filePath:
        "F:/sample-workspace/packages/very-long-package-directory-name/ClaudeFileReadCardView.tsx",
      workspaceRoot: "F:/sample-workspace",
      startLine: 20,
      endLine: 21,
    });
    expect(plain.cleanPath).toBe(
      "packages/very-long-package-directory-name/ClaudeFileReadCardView.tsx",
    );
    expect(plain.shortPath).toBe("ClaudeFileReadCardView.tsx");
    expect(plain.collapsedTitle).toBe("读取 ClaudeFileReadCardView.tsx (第 20–21 行)");
    expect(plain.rangeBadge).toBe("第 20–21 行");
    expect(plain.lines).toEqual([
      { lineNumber: 20, text: "first line" },
      { lineNumber: 21, text: "second line" },
    ]);

    const multi = parseFileReadContent({
      rawText: null,
      filePath: "apps/web/App.tsx",
      workspaceRoot: "F:/sample-workspace",
      extraFileCount: 2,
    });
    expect(multi.collapsedTitle).toBe("读取 web/App.tsx 等 3 个文件");
    expect(multi.rangeBadge).toBeNull();

    const empty = parseFileReadContent({ rawText: "" });
    expect(empty.collapsedTitle).toBe("读取文件");
    expect(empty.rangeBadge).toBeNull();
  });

  it("cleans file URIs with percent-encoding and #L ranges against workspaceRoot", () => {
    const parsed = parseFileReadContent({
      rawText: "10: const ok = true;\n11: export { ok };",
      filePath: "file:///F:/sample-workspace/src/My%20File.ts#L10-L11",
      workspaceRoot: "F:\\sample-workspace",
    });

    expect(parsed.cleanPath).toBe("src/My File.ts");
    expect(parsed.shortPath).toBe("src/My File.ts");
    expect(parsed.startLine).toBe(10);
    expect(parsed.endLine).toBe(11);
    expect(parsed.collapsedTitle).toBe("读取 src/My File.ts (第 10–11 行)");
    expect(parsed.rangeBadge).toBe("第 10–11 行");
  });
});

describe("deriveFileReadFailureDetails", () => {
  it("deduplicates request paths with workspaceRoot and extracts non-path parameters", () => {
    const details = deriveFileReadFailureDetails({
      filePath: "F:\\sample-workspace\\src\\missing.ts",
      filePaths: ["file:///f:/sample-workspace/src/Missing.ts#L10-L20", "src/missing.ts"],
      workspaceRoot: "F:\\sample-workspace",
      startLine: 10,
      endLine: 20,
      rawInput: {
        Path: "F:\\sample-workspace\\src\\missing.ts",
        StartLine: 10,
        EndLine: 20,
        encoding: "utf-8",
      },
    });

    expect(details.hasContext).toBe(true);
    expect(details.paths).toEqual(["src/missing.ts"]);
    expect(details.range).toBe("10–20");
    expect(details.params).toEqual([
      { key: "StartLine", value: "10" },
      { key: "EndLine", value: "20" },
      { key: "encoding", value: "utf-8" },
    ]);
  });

  it("reports no context when path, range, and input are all absent", () => {
    expect(deriveFileReadFailureDetails({})).toEqual({
      paths: [],
      range: null,
      params: [],
      rawInputText: null,
      hasContext: false,
    });
  });
});

describe("deriveThinkingSummary", () => {
  it("extracts active summary with <=36 char limit and falls back when empty", () => {
    expect(deriveThinkingSummary("   ", { active: true })).toEqual({
      title: "思考中…",
      cleanMarkdown: "",
    });

    const active = deriveThinkingSummary(
      "  ### **检查 `ActivityPrimitives.tsx` 布局**。\n后续说明  ",
      {
        active: true,
      },
    );
    expect(active.title).toBe("检查 ActivityPrimitives.tsx 布局");
    expect(active.cleanMarkdown).toBe("### **检查 `ActivityPrimitives.tsx` 布局**。\n后续说明");

    const longActive = deriveThinkingSummary(
      "正在逐行核对文件读取卡片的双栏行号对齐策略以及暗色模式变量色值表现细节无标点超长句",
      { active: true },
    );
    expect(Array.from(longActive.title).length).toBeLessThanOrEqual(36);
    expect(longActive.title.endsWith("…")).toBe(true);
  });

  it("formats completed duration, brief summary, and bare fallback", () => {
    expect(deriveThinkingSummary("思考过程正文", { durationSeconds: 6.4 })).toEqual({
      title: "已思考 6 秒",
      cleanMarkdown: "思考过程正文",
    });

    const withHeading = deriveThinkingSummary("**确认双栏行号样式**\n正文第二行");
    expect(withHeading.title).toBe("已思考 · 确认双栏行号样式");
    expect(Array.from(withHeading.title).length).toBeLessThanOrEqual(36);

    const longCompleted = deriveThinkingSummary(
      "分析非常冗长的推理首句内容以确保组合已思考前缀之后整体长度依然严格控制在三十六个字符以内",
    );
    expect(longCompleted.title.startsWith("已思考 · ")).toBe(true);
    expect(Array.from(longCompleted.title).length).toBeLessThanOrEqual(36);

    expect(deriveThinkingSummary("   ")).toEqual({
      title: "已思考",
      cleanMarkdown: "",
    });
  });
});
