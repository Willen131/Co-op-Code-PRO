import { describe, expect, it } from "vite-plus/test";

import {
  extractPlanPayload,
  formatPlanToolSummary,
  isBuiltinTodoToolName,
  isCoopTaskPlanToolName,
  isPlanManagementToolName,
  mergePlanInputPayloads,
  normalizeAcpPlanEntries,
  normalizePlanStepStatus,
  normalizePlanToolName,
  toOrchestrationPlanStepStatus,
} from "./planToolNormalizer.ts";

describe("planToolNormalizer", () => {
  it("normalizes prefixed and namespaced task_plan and todo tool names", () => {
    for (const name of [
      "task_plan",
      "mcp__coop-code__task_plan",
      "mcp_coop-code_task_plan",
      "Run mcp_coop-code_task_plan",
      "Call coop-code:task_plan",
      "Execute coop-code/task_plan",
      "Invoke coop-code.task_plan",
      "Running coop-code_task_plan",
      "coop-code-direct.task_plan",
      "Run coop-code-direct/task_plan",
      "Call coop-code-direct:task_plan",
      "coop-code-direct_task_plan",
      "coop-code-direct-task_plan",
      "coop_code_direct_task_plan",
      "mcp__coop-code-direct__task_plan",
      "mcp_coop_code_direct_task_plan",
    ]) {
      expect(normalizePlanToolName(name)).toBe("task_plan");
      expect(isCoopTaskPlanToolName(name)).toBe(true);
      expect(isPlanManagementToolName(name)).toBe(true);
    }

    for (const name of [
      "todowrite",
      "todo_write",
      "write_todos",
      "Run todowrite",
      "functions.write_todos",
    ]) {
      expect(normalizePlanToolName(name)).toBe("todowrite");
      expect(isBuiltinTodoToolName(name)).toBe(true);
      expect(isPlanManagementToolName(name)).toBe(true);
    }

    expect(normalizePlanToolName("read_file")).toBeNull();
    for (const name of [
      "update_steps",
      "Run update_steps",
      "Running UPDATE_STEPS",
      "Call functions.update_steps",
      "mcp__functions__update_steps",
    ]) {
      expect(normalizePlanToolName(name)).toBe("update_steps");
      expect(isPlanManagementToolName(name)).toBe(true);
    }
    expect(normalizePlanToolName("my_task_plan")).toBeNull();
    expect(normalizePlanToolName("coop-code-indirect_task_plan")).toBeNull();
    expect(normalizePlanToolName("coop-code-direct_task_plan_extra")).toBeNull();
    expect(normalizePlanToolName("custom_todowrite")).toBeNull();
    expect(isPlanManagementToolName("Run bash")).toBe(false);
  });

  it("extracts task_plan payloads across object, JSON string, and ACP content blocks", () => {
    const fromAcpUpdate = extractPlanPayload({
      toolName: "Run mcp_coop-code_task_plan",
      rawInput: { mode: "merge" },
      input: JSON.stringify({
        steps: [
          { id: "1", title: "Inspect server", status: "completed" },
          { id: "2", title: "Fix waiting lock", status: "in_progress" },
        ],
      }),
    });
    expect(fromAcpUpdate).toEqual({
      tool: "task_plan",
      mode: "merge",
      explicitInProgress: 1,
      steps: [
        { id: "1", title: "Inspect server", status: "completed" },
        { id: "2", title: "Fix waiting lock", status: "in_progress" },
      ],
      toolSummary: "Fix waiting lock (1/2)",
    });

    const fromContentBlocks = extractPlanPayload({
      title: "Run mcp_coop-code_task_plan",
      content: [
        {
          type: "content",
          content: {
            type: "text",
            text: JSON.stringify({
              toolSummary: "Updating build pipeline",
              steps: [{ id: "a", title: "Build", status: "running" }],
            }),
          },
        },
      ],
    });
    expect(fromContentBlocks?.toolSummary).toBe("Updating build pipeline");
    expect(fromContentBlocks?.steps).toEqual([{ id: "a", title: "Build", status: "in_progress" }]);
  });

  it("enforces allowlist and structural validation for built-in todo tools", () => {
    expect(
      extractPlanPayload({
        toolName: "write_todos",
        input: {
          todos: [
            { content: "Read code", status: "done" },
            { content: "Write tests", status: "in-progress" },
          ],
        },
      }),
    ).toEqual({
      tool: "todowrite",
      mode: "replace",
      explicitInProgress: 1,
      steps: [
        { id: "1", title: "Read code", status: "completed" },
        { id: "2", title: "Write tests", status: "in_progress" },
      ],
      toolSummary: "Write tests (1/2)",
    });

    // Rejects malformed / empty todo payload
    expect(extractPlanPayload({ toolName: "todowrite", input: { todos: [] } })).toBeNull();
    expect(extractPlanPayload({ toolName: "todowrite", input: { foo: "bar" } })).toBeNull();
    expect(
      extractPlanPayload({ toolName: "custom_tool", input: { todos: [{ content: "x" }] } }),
    ).toBeNull();
  });

  it.each(["cancelled", "canceled", "interrupted", "stopped"])(
    "keeps %s separate from errors in provider plans",
    (status) => {
      expect(normalizePlanStepStatus(` ${status.toUpperCase()} `)).toBe("stopped");
      expect(normalizeAcpPlanEntries([{ content: "Build", status }])).toEqual([
        { id: "1", title: "Build", status: "stopped" },
      ]);
    },
  );

  it("merges staged payloads and normalizes ACP plan entries", () => {
    expect(toOrchestrationPlanStepStatus("failed")).toBe("failed");
    expect(toOrchestrationPlanStepStatus("stopped")).toBe("stopped");
    const merged = mergePlanInputPayloads({ mode: "replace" }, '{"steps":[{"title":"A"}]}');
    expect(merged).toEqual({ mode: "replace", steps: [{ title: "A" }] });

    const acpSteps = normalizeAcpPlanEntries([
      { content: "Analyze logs", status: "completed", priority: "high" },
      { content: "Patch worker", status: "in_progress" },
    ]);
    expect(acpSteps).toEqual([
      { id: "1", title: "Analyze logs", status: "completed" },
      { id: "2", title: "Patch worker", status: "in_progress" },
    ]);
    expect(formatPlanToolSummary(acpSteps)).toBe("Patch worker (1/2)");
  });

  it.each(["steps", "plan", "todos"])("replaces update_steps from %s", (key) => {
    const payload = extractPlanPayload({
      toolName: "Run update_steps",
      input: {
        mode: "merge",
        [key]: [
          { title: "Skip", status: "skipped" },
          { text: "Compile", status: "error" },
          { content: "Test", status: "interrupted" },
          { step: "Publish", status: "failed" },
          { title: "Cancel", status: "cancelled" },
          { title: "Cancel too", status: "canceled" },
        ],
      },
    });
    expect(payload).toMatchObject({
      tool: "update_steps",
      mode: "replace",
      steps: [
        { id: "2", title: "Compile", status: "failed" },
        { id: "3", title: "Test", status: "stopped" },
        { id: "4", title: "Publish", status: "failed" },
        { id: "5", title: "Cancel", status: "stopped" },
        { id: "6", title: "Cancel too", status: "stopped" },
      ],
    });
  });

  it.each(["update_steps", "task_plan", "update_plan", "todowrite"])(
    "distinguishes discarded steps from malformed input for %s",
    (toolName) => {
      const extract = (steps: unknown[]) => extractPlanPayload({ toolName, input: { steps } });
      expect(extract([{ title: "Ship", status: "skipped" }])).toMatchObject({
        steps: [],
        hadSkipped: true,
      });
      for (const status of ["cancelled", "canceled", "interrupted", "stopped"]) {
        expect(extract([{ title: "Ship", status }])?.steps).toEqual([
          { id: "1", title: "Ship", status: "stopped" },
        ]);
      }
      expect(extract([{}])).toBeNull();
    },
  );
});
