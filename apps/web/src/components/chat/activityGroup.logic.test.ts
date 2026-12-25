import { describe, expect, it } from "vite-plus/test";

import {
  collapsePollingWorkEntries,
  dedupeBilingualLabel,
  isInternalCoopIntegration,
  localizeBuiltinToolLabel,
  type PollableActivityEntry,
} from "./activityGroup.logic";

describe("isInternalCoopIntegration", () => {
  it.each([
    [{ key: "coop-code", name: "Coop Code" }, true],
    [{ key: "mcp:coop-code-direct", name: "coop code direct" }, true],
    [{ key: "mcp:coop_code_direct", name: "coop_code_direct" }, true],
    [{ key: "coopcode", name: "coopcode" }, true],
    [{ key: "mcp:linear", name: "Linear" }, false],
    [{ key: "mcp:github", name: "GitHub" }, false],
    [null, false],
    [undefined, false],
  ])("classifies source %o as %s", (source, expected) => {
    expect(isInternalCoopIntegration(source)).toBe(expected);
  });
});

describe("dedupeBilingualLabel", () => {
  it("keeps the CJK half by default and English half when preferCjk is false", () => {
    expect(dedupeBilingualLabel("专家上下文预览 · Expert context preview")).toBe("专家上下文预览");
    expect(dedupeBilingualLabel("Expert context preview / 专家上下文预览")).toBe("专家上下文预览");
    expect(dedupeBilingualLabel("专家上下文预览 · Expert context preview", false)).toBe(
      "Expert context preview",
    );
  });

  it("collapses case-insensitive duplicate halves without breaking non-bilingual pairs", () => {
    expect(dedupeBilingualLabel("Read file · read file")).toBe("Read file");
    expect(dedupeBilingualLabel("Analyze files / analyze_files")).toBe("Analyze files");
    expect(dedupeBilingualLabel("coop-code-direct · api_delegate")).toBe(
      "coop-code-direct · api_delegate",
    );
  });
});

describe("localizeBuiltinToolLabel", () => {
  it("maps residual English builtin tool labels to Chinese and formats workspace paths", () => {
    expect(localizeBuiltinToolLabel("Analyze files")).toBe("分析文件");
    expect(
      localizeBuiltinToolLabel(
        "analyze_files F:\\coop-code-release\\apps\\web\\src\\App.tsx",
        "F:\\coop-code-release",
      ),
    ).toBe("分析文件 coop-code-release/apps/web/src/App.tsx");
    expect(localizeBuiltinToolLabel("Search files")).toBe("搜索文件");
    expect(localizeBuiltinToolLabel("Find files")).toBe("搜索文件");
    expect(localizeBuiltinToolLabel("Read file src/main.tsx")).toBe("读取文件 src/main.tsx");
    expect(localizeBuiltinToolLabel("list_dir")).toBe("列出目录文件");
    expect(localizeBuiltinToolLabel("Expert context preview")).toBe("专家上下文预览");
    expect(localizeBuiltinToolLabel("expert_context_preview")).toBe("专家上下文预览");
    expect(localizeBuiltinToolLabel("Api delegate")).toBe("委派专家任务");
    expect(localizeBuiltinToolLabel("coop-code-direct · api_delegate")).toBe("委派专家任务");
    expect(localizeBuiltinToolLabel("mcp__coop_code_direct__api_delegate")).toBe("委派专家任务");
  });

  it("preserves English labels when preferCjk is false", () => {
    expect(localizeBuiltinToolLabel("Analyze files", undefined, false)).toBe("Analyze files");
    expect(
      localizeBuiltinToolLabel("专家上下文预览 · Expert context preview", undefined, false),
    ).toBe("Expert context preview");
  });
});

describe("collapsePollingWorkEntries", () => {
  const initialInput = {
    background: true,
    task: { purpose: "analysis", objective: "Audit timeline polling rows" },
    context_refs: ["apps/web/src/components/chat/MessagesTimeline.tsx"],
    governance: { max_context_chars: 4000 },
    routing: { profile: "default" },
  };

  it("merges consecutive api_delegate polls for the same delegate_run_id while preserving initial input", () => {
    const entries: ReadonlyArray<PollableActivityEntry> = [
      {
        id: "call-init",
        label: "coop-code-direct.api_delegate",
        tone: "tool",
        toolLifecycleStatus: "completed",
        detail: '{"delegate_run_id":"run-42","stage":"queued"}',
        structuredPayload: {
          id: "item-1",
          type: "dynamic_tool",
          toolName: "api_delegate",
          input: initialInput,
          output: { delegate_run_id: "run-42", stage: "queued" },
        },
        projectedItem: {
          sourceItemId: "item-1",
          item: { type: "dynamic_tool", toolName: "api_delegate", input: initialInput },
        },
      },
      {
        id: "progress-1",
        label: "expert_api_activity",
        structuredPayload: { type: "dynamic_tool", toolName: "expert_api_activity" },
      },
      {
        id: "call-poll-1",
        label: "mcp__coop_code_direct__api_delegate",
        tone: "tool",
        toolLifecycleStatus: "completed",
        toolData: {
          input: { status_query: { delegate_run_id: "run-42", wait_ms: 60000 } },
          output: {
            content: [
              { type: "text", text: '{"delegate_run_id":"run-42","stage":"awaiting_model"}' },
            ],
          },
        },
      },
      {
        id: "call-poll-2",
        label: "api_delegate",
        tone: "error",
        toolLifecycleStatus: "failed",
        detail: "Final synthesis failed",
        output: { delegate_run_id: "run-42", status: "failed" },
        structuredPayload: {
          id: "item-3",
          type: "dynamic_tool",
          toolName: "api_delegate",
          input: { status_query: { delegate_run_id: "run-42", after_revision: 1 } },
          output: { delegate_run_id: "run-42", status: "failed" },
        },
        projectedItem: {
          sourceItemId: "item-3",
          item: {
            type: "dynamic_tool",
            toolName: "api_delegate",
            status: "failed",
            input: { status_query: { delegate_run_id: "run-42", after_revision: 1 } },
            output: { delegate_run_id: "run-42", status: "failed" },
          },
        },
      },
    ];

    const collapsed = collapsePollingWorkEntries(entries);
    expect(collapsed).toHaveLength(2);
    expect(collapsed[0]).toMatchObject({
      id: "call-init",
      pollCount: 2,
      tone: "error",
      toolLifecycleStatus: "failed",
      detail: "Final synthesis failed",
      output: { delegate_run_id: "run-42", status: "failed" },
      structuredPayload: {
        id: "item-1",
        input: initialInput,
        output: { delegate_run_id: "run-42", status: "failed" },
      },
      projectedItem: {
        sourceItemId: "item-3",
        item: {
          status: "failed",
          input: initialInput,
          output: { delegate_run_id: "run-42", status: "failed" },
        },
      },
    });
    expect(collapsed[1]?.id).toBe("progress-1");
    expect(collapsed[1]?.pollCount).toBe(0);
  });

  it("does not merge different delegate_run_id values or calls separated by unrelated tools", () => {
    const collapsed = collapsePollingWorkEntries([
      { id: "a1", label: "api_delegate", output: { delegate_run_id: "run-a" } },
      { id: "r1", label: "read_file" },
      { id: "a2", label: "api_delegate", input: { status_query: { delegate_run_id: "run-a" } } },
      { id: "b1", label: "api_delegate", output: { delegate_run_id: "run-b" } },
    ]);
    expect(collapsed.map((item) => [item.id, item.pollCount])).toEqual([
      ["a1", 0],
      ["r1", 0],
      ["a2", 0],
      ["b1", 0],
    ]);
  });
});
