import { NodeId, RunId, ThreadId, TurnItemId } from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { describe, expect, it } from "vite-plus/test";

import { buildTelemetryStepDetail, type TelemetrySelectedStep } from "./telemetryStepDetail.logic";
import type { TelemetryDialogTurnItem } from "../composerTelemetryDialog.logic";

const DT = DateTime.makeUnsafe("2026-06-01T12:00:00.000Z");

function makeMeta(overrides?: Partial<TelemetrySelectedStep>): TelemetrySelectedStep {
  return {
    itemId: "item-1",
    stepOrdinal: 2,
    turnOrdinal: 1,
    bucketId: "terminal_commands",
    toolName: "command_execution",
    label: "git status",
    durationMs: 24_000,
    estimatedTokens: 82,
    failed: false,
    exitCode: null,
    jumpTarget: {
      turnItemId: "item-1",
      providerTurnId: "turn-1",
      runId: "run-1",
      turnOrdinal: 1,
      unloaded: false,
    },
    ...overrides,
  };
}

function baseFields(id: string) {
  return {
    id: TurnItemId.make(id),
    threadId: ThreadId.make("thread-1"),
    runId: RunId.make("run-1"),
    nodeId: NodeId.make("node-1"),
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: 1,
    title: null,
    startedAt: null,
    completedAt: null,
    updatedAt: DT,
  };
}

describe("buildTelemetryStepDetail", () => {
  it("extracts command, output, exit code, and omitted flag for command_execution", () => {
    const omittedItem: TelemetryDialogTurnItem = {
      ...baseFields("cmd-omitted"),
      type: "command_execution",
      status: "completed",
      input: "git status --short",
      outputOmitted: true,
      exitCode: 0,
    };
    expect(buildTelemetryStepDetail(omittedItem, makeMeta())).toMatchObject({
      status: "completed",
      command: "git status --short",
      outputText: null,
      exitCode: 0,
      needsDetailFetch: true,
    });

    const loadedItem: TelemetryDialogTurnItem = {
      ...baseFields("cmd-loaded"),
      type: "command_execution",
      status: "failed",
      input: "vp test",
      output: "FAIL 1 test\nAssertionError",
      exitCode: 1,
    };
    expect(buildTelemetryStepDetail(loadedItem, makeMeta({ failed: true }))).toMatchObject({
      status: "failed",
      command: "vp test",
      outputText: "FAIL 1 test\nAssertionError",
      exitCode: 1,
      needsDetailFetch: false,
    });
  });

  it("formats structured args and output for dynamic_tool items", () => {
    const toolItem: TelemetryDialogTurnItem = {
      ...baseFields("dyn-1"),
      type: "dynamic_tool",
      status: "completed",
      toolName: "read_file",
      input: { path: "apps/web/src/index.css", startLine: 1 },
      output: { content: [{ type: "text", text: "line 1\nline 2" }] },
    };
    expect(
      buildTelemetryStepDetail(
        toolItem,
        makeMeta({ bucketId: "file_read_search", toolName: "read_file" }),
      ),
    ).toMatchObject({
      args: [
        ["path", "apps/web/src/index.css"],
        ["startLine", "1"],
      ],
      outputText: "line 1\nline 2",
      needsDetailFetch: false,
    });
  });

  it("extracts changed files and diff text for file_change and falls back when item is null", () => {
    const editItem: TelemetryDialogTurnItem = {
      ...baseFields("edit-1"),
      type: "file_change",
      status: "completed",
      fileName: "src/app.ts",
      diffStr: "+const x = 1;",
      changes: [{ path: "src/app.ts", operation: "update" }],
    };
    expect(
      buildTelemetryStepDetail(editItem, makeMeta({ bucketId: "code_edits_writes" })),
    ).toMatchObject({
      changedFiles: [{ path: "src/app.ts", operation: "update" }],
      diffText: "+const x = 1;",
    });

    expect(
      buildTelemetryStepDetail(null, makeMeta({ label: "fallback cmd", failed: true })),
    ).toMatchObject({
      status: "failed",
      failed: true,
      estimatedTokens: 82,
      command: "fallback cmd",
      outputText: null,
      needsDetailFetch: false,
    });
  });

  it("recalculates estimatedTokens, durationMs, and failed status when resolved detail arrives", () => {
    const start = DateTime.makeUnsafe("2026-06-01T12:00:00.000Z");
    const end = DateTime.makeUnsafe("2026-06-01T12:00:03.500Z");
    const fullOutput = "a".repeat(4_000);
    const resolvedItem: TelemetryDialogTurnItem = {
      ...baseFields("cmd-resolved"),
      type: "command_execution",
      status: "completed",
      input: "ls",
      output: fullOutput,
      exitCode: 2,
      startedAt: start,
      completedAt: end,
    };
    const detail = buildTelemetryStepDetail(
      resolvedItem,
      makeMeta({ estimatedTokens: 1, durationMs: 500, failed: false }),
    );
    expect(detail.estimatedTokens).toBe(1_001);
    expect(detail.durationMs).toBe(3_500);
    expect(detail.failed).toBe(true);
    expect(detail.exitCode).toBe(2);
    expect(detail.omitted).toBe(false);
  });

  it("estimates ASCII at /4 and non-ASCII at /1.5 and preserves omitted state", () => {
    const cjkItem: TelemetryDialogTurnItem = {
      ...baseFields("cmd-cjk"),
      type: "command_execution",
      status: "completed",
      input: "a".repeat(400),
      output: "中".repeat(150),
      outputOmitted: true,
      exitCode: 0,
    };
    const detail = buildTelemetryStepDetail(cjkItem, makeMeta({ omitted: true }));
    expect(detail.estimatedTokens).toBe(200);
    expect(detail.omitted).toBe(true);

    const fallbackOmitted = buildTelemetryStepDetail(null, makeMeta({ omitted: true }));
    expect(fallbackOmitted.omitted).toBe(true);
  });
});
