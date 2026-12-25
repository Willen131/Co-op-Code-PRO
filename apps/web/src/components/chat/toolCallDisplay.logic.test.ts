import { describe, expect, it } from "vite-plus/test";
import {
  extractScalarBadges,
  isApiDelegateTool,
  parseApiDelegateData,
  parseReadableToolError,
  tokenizeSoftJson,
} from "./toolCallDisplay.logic";

describe("isApiDelegateTool", () => {
  it.each([
    ["api_delegate", true],
    ["coop-code-direct.api_delegate", true],
    ["mcp__coop_code_direct__api_delegate", true],
    ["coop-code.api_delegate", true],
    ["mcp__coop_code__api_delegate", true],
    ["delegate_task", false],
    ["read_file", false],
    ["api_delegate_v2", false],
    ["", false],
    [null, false],
    [undefined, false],
  ])("recognizes %j -> %s", (name, expected) => {
    expect(isApiDelegateTool(name)).toBe(expected);
  });
});

describe("parseApiDelegateData", () => {
  it("prioritizes display_title > cleaned 30-char objective > status_query > fallback", () => {
    const withTitle = parseApiDelegateData(
      {
        task: {
          purpose: "analysis",
          display_title: "审计 WebSocket 重连竞态",
          objective: "检查客户端重连与订阅恢复逻辑",
        },
      },
      undefined,
    );
    expect(withTitle.collapsedTitle).toBe("委派专家：审计 WebSocket 重连竞态");

    const longObj =
      "排查第一行\n  第二行很长很长的目标描述文本用于验证三十个字符截断逻辑是否准确生效不溢出";
    const withObjective = parseApiDelegateData({ task: { objective: longObj } }, undefined);
    expect(withObjective.collapsedTitle).toBe(
      "委派专家：排查第一行 第二行很长很长的目标描述文本用于验证三十个字符截…",
    );

    const statusOnly = parseApiDelegateData(
      JSON.stringify({ status_query: { delegate_run_id: "run_1", wait_ms: 5000 } }),
      { stage: "unchanged", delegate_run_id: "run_1", revision: 2, last_activity_at_ms: 999999 },
      { pollCount: 3 },
    );
    expect(statusOnly.collapsedTitle).toBe("查询专家任务进度");
    expect(statusOnly.statusLabel).toBe("进行中");
    expect(statusOnly.pollCountLabel).toBe("已轮询 3 次");

    const fallback = parseApiDelegateData({}, undefined);
    expect(fallback.collapsedTitle).toBe("委派专家任务");
  });

  it.each([
    [{ task: { purpose: "research", objective: "x" } }, "API 委派 · 只读调研"],
    [
      { task: { purpose: "research", objective: "x" }, governance: { access: "read_only" } },
      "API 委派 · 只读调研",
    ],
    [
      { task: { purpose: "analysis", objective: "x" }, governance: { access: "workspace_write" } },
      "API 委派 · 读写分析",
    ],
    [{ task: { objective: "x" } }, "API 委派 · 只读分析"],
  ])("maps purpose and access %o -> %s", (input, expectedCategory) => {
    expect(parseApiDelegateData(input, undefined).headerCategory).toBe(expectedCategory);
  });
});

describe("parseApiDelegateData context_refs and noise filtering", () => {
  it("formats all context_refs kinds and strips null/timestamp diagnostic noise", () => {
    const rawInput = {
      task: { purpose: "analysis", objective: "检查卡片组件" },
      governance: { max_tool_rounds: 6 },
      context_refs: [
        {
          kind: "file",
          path: "F:\\coop-code-release\\apps\\web\\src\\App.tsx",
          lines: { start: 12, end: 48 },
        },
        { kind: "git_diff", paths: ["apps/web/src/index.tsx"] },
        { kind: "image", path: "./docs/mock.png" },
        { kind: "parent_history", parent_history_mode: "recent" },
      ],
    };
    const mcpWrappedOutput = {
      content: [
        {
          type: "text",
          text: JSON.stringify({
            revision: 4,
            delegate_run_id: "run_42",
            stage: "finished",
            tool: null,
            last_activity_at_ms: 1765001234567,
            context_limit_chars: null,
            remaining_tool_chars: null,
            tool_rounds: 2,
            result: {
              status: "completed",
              summary: "未发现阻塞问题。",
              sources: [{ title: "React Docs", url: "https://react.dev" }],
            },
          }),
        },
      ],
    };
    const parsed = parseApiDelegateData(rawInput, mcpWrappedOutput, {
      workspaceRoot: "F:\\coop-code-release",
      pollCount: 2,
    });
    expect(parsed.contextRefs).toEqual([
      "apps/web/src/App.tsx:12-48",
      "git diff apps/web/src/index.tsx",
      "docs/mock.png",
      "会话历史 (recent)",
    ]);
    expect(parsed.maxToolRoundsLabel).toBe("最多 6 轮");
    expect(parsed.pollCountLabel).toBe("已轮询 2 次");
    expect(parsed.statusLabel).toBe("已完成");
    expect(parsed.resultSummary).toBe("未发现阻塞问题。");
    expect(parsed.sources).toEqual([{ title: "React Docs", url: "https://react.dev" }]);
    const dumped = JSON.stringify(parsed);
    expect(dumped).not.toContain("context_limit_chars");
    expect(dumped).not.toContain("remaining_tool_chars");
    expect(dumped).not.toContain("1765001234567");
  });
});

describe("parseReadableToolError", () => {
  it("unescapes double-escaped newlines/quotes and strips Mcp error -32602 boilerplate", () => {
    const raw =
      'tool call error: tool call failed for `mcp__coop_code_direct__api_delegate`\\r\\nCaused by:\\n  Mcp error: -32602: Invalid parameters:\\\\n\\\\tExpected <= 8 at \\\\\\"governance.max_tool_rounds\\\\\\"\\\\nReceived: 12';
    const parsed = parseReadableToolError(raw);
    expect(parsed).not.toBeNull();
    expect(parsed?.headline).toBe(
      'Invalid parameters: Expected <= 8 at "governance.max_tool_rounds"',
    );
    expect(parsed?.detailLines).toEqual(["Received: 12"]);
  });

  it("handles blocked_secret / MCP isError envelopes and preserves Windows paths", () => {
    const secretErr = parseReadableToolError({
      status: "blocked_secret",
      error: 'Blocked secret in C:\\\\new\\\\test.env\\nKey: \\"API_KEY\\"',
    });
    expect(secretErr?.headline).toBe("Blocked secret in C:\\new\\test.env");
    expect(secretErr?.detailLines).toEqual(['Key: "API_KEY"']);

    const mcpErr = parseReadableToolError({
      isError: true,
      content: [
        { type: "text", text: 'Mcp error: -32603: {"message":"Upstream timeout\\nRetry later"}' },
      ],
    });
    expect(mcpErr?.headline).toBe("Upstream timeout");
    expect(mcpErr?.detailLines).toEqual(["Retry later"]);
    expect(parseReadableToolError({ status: "ok", answerMarkdown: "normal text" })).toBeNull();
  });
});

describe("extractScalarBadges", () => {
  it("extracts 1..4 short scalar fields and rejects >80 chars, multiline, >4 keys, or nested values", () => {
    expect(
      extractScalarBadges({
        query: "ActivityPrimitives",
        limit: 20,
        exact: true,
        cursor: null,
      }),
    ).toEqual([
      { key: "query", value: "ActivityPrimitives" },
      { key: "limit", value: "20" },
      { key: "exact", value: "true" },
      { key: "cursor", value: "null" },
    ]);

    const long1200 = `${"a".repeat(1190)}_TAIL_MARK`;
    expect(extractScalarBadges({ payload: long1200 })).toBeNull();
    expect(extractScalarBadges({ text: "line1\nline2" })).toBeNull();
    expect(extractScalarBadges({ a: 1, b: 2, c: 3, d: 4, e: 5 })).toBeNull();
    expect(extractScalarBadges({ nested: { x: 1 } })).toBeNull();
    expect(extractScalarBadges({})).toBeNull();
  });
});

describe("tokenizeSoftJson", () => {
  it("maps JSON tokens to soft palette classes without painting everything green and preserves long/XSS strings", () => {
    const long1200 = `${"x".repeat(1190)}_END_TOKEN`;
    const xss = '<script>alert("xss")</script><img src=x onerror=alert(1)>';
    const tokens = tokenizeSoftJson({
      name: xss,
      body: long1200,
      count: 42,
      active: false,
      empty: null,
    });

    const byKind = new Map(tokens.map((t) => [t.kind, t.type]));
    expect(byKind.get("key")).toBe("flag");
    expect(byKind.get("string")).toBe("str");
    expect(byKind.get("number")).toBe("cmd");
    expect(byKind.get("boolean")).toBe("cmd");
    expect(byKind.get("null")).toBe("comment");
    expect(byKind.get("punct")).toBe("op");

    const distinctTypes = new Set(tokens.map((t) => t.type));
    expect(distinctTypes.size).toBeGreaterThan(3);

    const reconstructed = tokens.map((t) => t.value).join("");
    expect(reconstructed).toContain("_END_TOKEN");
    expect(reconstructed).toContain('<script>alert(\\"xss\\")</script>');
  });
});
