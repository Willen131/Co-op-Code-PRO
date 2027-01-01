import { describe, expect, it } from "vite-plus/test";

import {
  COOP_MCP_TOOL_NAMES,
  resolveCoopMcpSummaryAction,
  resolveCoopMcpToolDefinition,
  resolveCoopMcpToolPresentation,
} from "./coopMcpToolPresentation.ts";

describe("resolveCoopMcpToolPresentation", () => {
  it("recognizes every Co-op Code tool across provider prefixes and completion suffixes", () => {
    for (const tool of COOP_MCP_TOOL_NAMES) {
      const presentation = resolveCoopMcpToolPresentation(tool);
      for (const prefix of [
        "mcp__coop-code__",
        "mcp__coop_code__",
        "mcp__coopcode__",
        "Coop-code.",
        "coopcode.",
        "coop-code-direct.",
        "mcp__coop_code_direct__",
        "coop_code/",
        "coopcode:",
        "mcp_coop-code_",
        "Co-op Code ",
        "coop-code · ",
      ]) {
        expect(resolveCoopMcpToolPresentation(`${prefix}${tool} completed`), tool).toEqual(
          presentation,
        );
      }
      expect(resolveCoopMcpToolPresentation(`mcp__another-server__${tool}`), tool).toBeNull();
    }
  });

  it("matches OpenCode 2's per-thread server names, whose thread ids hold underscores", () => {
    expect(
      resolveCoopMcpToolPresentation("coop-code-thread_opencode2-adapter_delegate_task")
        ?.displayName,
    ).toBe("Delegate a child task");
    expect(
      resolveCoopMcpToolPresentation("coop-code-thread_opencode2-adapter_not_a_tool"),
    ).toBeNull();
  });
});

describe("resolveCoopMcpToolDefinition", () => {
  it("labels an action tool call as the action it ran", () => {
    expect(
      resolveCoopMcpToolDefinition("mcp__coop-code__preview_act", { action: "type" })?.labels,
    ).toEqual(resolveCoopMcpToolDefinition("preview_type")?.labels);
    expect(
      resolveCoopMcpToolDefinition("coop_thread_transfer", { action: "fork" })?.displayName,
    ).toBe(resolveCoopMcpToolDefinition("coop_thread_fork")?.displayName);
    expect(resolveCoopMcpToolDefinition("preview_act", { action: "unknown" })?.labels[2]).toBe(
      "Used",
    );
  });
});

describe("resolveCoopMcpSummaryAction", () => {
  it("summarizes an action tool by the action each call ran", () => {
    expect(resolveCoopMcpSummaryAction("mcp__coop-code__coop_queue", { action: "list" })).toBe(
      "queue-list",
    );
    expect(resolveCoopMcpSummaryAction("coop_queue", { action: "edit" })).toBe("queue-edit");
    expect(resolveCoopMcpSummaryAction("coop_thread_transfer", { action: "status" })).toBe(
      "thread-transfers",
    );
    expect(resolveCoopMcpSummaryAction("coop_thread_configure", {})).toBe("thread-configuration");
    expect(resolveCoopMcpSummaryAction("schedule_task", { scheduledTaskId: "task-1" })).toBe(
      "schedule-update",
    );
    expect(resolveCoopMcpSummaryAction("delegate_task", { task: "x" })).toBe("delegate");
  });
});
