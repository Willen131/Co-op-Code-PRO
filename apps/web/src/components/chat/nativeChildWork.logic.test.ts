import type {
  OrchestrationV2NativeChildStep,
  OrchestrationV2NativeChildWork,
} from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import { m } from "../../i18n/messages";
import {
  buildNativeChildTimeline,
  buildSubagentReceiptBadges,
  computeLongOutputSlice,
} from "./nativeChildWork.logic";
import { formatNativeChildToolGroupSummary } from "./nativeChildWorkMessages";
import {
  classifyNativeChildToolFamily,
  normalizeToolPathForCount,
} from "./nativeChildWorkPaths.logic";

const makeStep = (
  overrides: Partial<OrchestrationV2NativeChildStep> & {
    readonly index: number;
    readonly type: string;
  },
): OrchestrationV2NativeChildStep => ({
  status: "DONE",
  text: null,
  toolCalls: [],
  ...overrides,
});

const makeChild = (
  steps: ReadonlyArray<OrchestrationV2NativeChildStep>,
  overrides: Partial<OrchestrationV2NativeChildWork> = {},
): OrchestrationV2NativeChildWork => ({
  conversationId: "child-1",
  role: "Researcher",
  prompt: "Inspect files",
  steps,
  truncated: false,
  status: "completed",
  ...overrides,
});

describe("nativeChildWork.logic", () => {
  it("builds compact receipt status badges for clean, violating, and absent receipts", () => {
    expect(buildSubagentReceiptBadges(undefined)).toEqual([]);
    expect(
      buildSubagentReceiptBadges({
        changedFileCount: 2,
        insertions: 14,
        deletions: 3,
        scopeStatus: "clean",
        outOfScopeFiles: [],
        verifyStatus: "passed",
        verifyExitCode: 0,
        foldedSavedChars: 2_400,
        foldedEstimatedTokensSaved: 600,
        receiptText: "[Verified Receipt] files=2 (+14/-3) | scope=clean | verify=pass(0)",
      }),
    ).toEqual([
      { key: "files", tone: "neutral", count: 2, insertions: 14, deletions: 3 },
      { key: "scope", tone: "success", status: "clean", violationCount: 0 },
      { key: "verify", tone: "success", status: "passed", exitCode: 0 },
      { key: "diet", tone: "neutral", tokensSaved: 600 },
    ]);
    expect(
      buildSubagentReceiptBadges({
        changedFileCount: 3,
        insertions: 5,
        deletions: 1,
        scopeStatus: "violation",
        outOfScopeFiles: ["a.ts", "b.ts"],
        verifyStatus: "failed",
        verifyExitCode: 2,
        foldedSavedChars: 0,
        foldedEstimatedTokensSaved: 0,
        receiptText: "[Verified Receipt] [SCOPE_VIOLATION]",
      }),
    ).toEqual([
      { key: "files", tone: "neutral", count: 3, insertions: 5, deletions: 1 },
      { key: "scope", tone: "danger", status: "violation", violationCount: 2 },
      { key: "verify", tone: "danger", status: "failed", exitCode: 2 },
    ]);
  });

  it("pairs consecutive GENERIC results strictly in FIFO order within a turn", () => {
    const timeline = buildNativeChildTimeline(
      makeChild([
        makeStep({
          index: 1,
          type: "PLANNER_RESPONSE",
          toolCalls: [
            { name: "read_file", input: '{"Path":"a.ts"}' },
            { name: "read_file", input: '{"Path":"b.ts"}' },
          ],
        }),
        makeStep({ index: 2, type: "GENERIC", text: "content A" }),
        makeStep({ index: 3, type: "GENERIC", text: "content B" }),
      ]),
    );
    expect(timeline).toHaveLength(1);
    const group = timeline[0];
    expect(group?.kind).toBe("tool-group");
    if (group?.kind !== "tool-group") return;
    expect(group.family).toBe("read");
    expect(group.uniqueFiles).toBe(2);
    expect(group.calls.map((call) => call.resultText)).toEqual(["content A", "content B"]);
    expect(group.calls.every((call) => call.pendingState === "paired")).toBe(true);
  });

  it("pairs explicit toolCallId out of order before FIFO", () => {
    const timeline = buildNativeChildTimeline(
      makeChild([
        makeStep({
          index: 1,
          type: "PLANNER_RESPONSE",
          toolCalls: [
            { id: "c1", name: "read_file", input: '{"Path":"a.ts"}' },
            { id: "c2", name: "read_file", input: '{"Path":"b.ts"}' },
          ],
        }),
        makeStep({ index: 2, type: "GENERIC", toolCallId: "c2", text: "second" }),
        makeStep({ index: 3, type: "GENERIC", toolCallId: "c1", text: "first" }),
      ]),
    );
    const group = timeline[0];
    expect(group?.kind).toBe("tool-group");
    if (group?.kind !== "tool-group") return;
    expect(group.calls.map((call) => [call.id, call.resultText])).toEqual([
      ["c1", "first"],
      ["c2", "second"],
    ]);
  });

  it("pairs interleaved explicit toolCallId, ERROR_MESSAGE, and FIFO results without double-matching", () => {
    const timeline = buildNativeChildTimeline(
      makeChild([
        makeStep({
          index: 1,
          type: "PLANNER_RESPONSE",
          toolCalls: [
            { id: "c1", name: "read_file", input: '{"Path":"a.ts"}' },
            { id: "c2", name: "read_file", input: '{"Path":"b.ts"}' },
            { id: "c3", name: "read_file", input: '{"Path":"c.ts"}' },
          ],
        }),
        makeStep({ index: 2, type: "ERROR_MESSAGE", toolCallId: "c2", error: "permission denied" }),
        makeStep({ index: 3, type: "GENERIC", text: "content A" }),
        makeStep({ index: 4, type: "GENERIC", toolCallId: "c1", text: "late duplicate" }),
        makeStep({ index: 5, type: "GENERIC", text: "content C" }),
      ]),
    );
    expect(timeline.map((item) => item.kind)).toEqual(["tool-group", "unattributed"]);
    const group = timeline[0];
    expect(group?.kind).toBe("tool-group");
    if (group?.kind !== "tool-group") return;
    expect(group.calls.map((call) => [call.id, call.resultText, call.resultError])).toEqual([
      ["c1", "content A", null],
      ["c2", null, "permission denied"],
      ["c3", "content C", null],
    ]);
  });

  it("emits excess, conflicting, or cross-turn results as unattributed without mispairing", () => {
    const timeline = buildNativeChildTimeline(
      makeChild([
        makeStep({
          index: 1,
          type: "PLANNER_RESPONSE",
          toolCalls: [{ id: "c1", name: "read_file", input: '{"Path":"a.ts"}' }],
        }),
        makeStep({ index: 2, type: "GENERIC", toolCallId: "unknown-id", text: "wrong id" }),
        makeStep({ index: 3, type: "RUN_COMMAND", text: "wrong family" }),
        makeStep({ index: 4, type: "GENERIC", text: "matched a" }),
        makeStep({ index: 5, type: "GENERIC", text: "extra output" }),
        makeStep({
          index: 6,
          type: "PLANNER_RESPONSE",
          toolCalls: [{ name: "read_file", input: '{"Path":"b.ts"}' }],
        }),
        makeStep({ index: 7, type: "PLANNER_RESPONSE", text: "Moving on" }),
        makeStep({ index: 8, type: "GENERIC", text: "after turn boundary" }),
      ]),
    );
    expect(timeline.map((item) => item.kind)).toEqual([
      "tool-group",
      "unattributed",
      "unattributed",
      "unattributed",
      "tool-group",
      "message",
      "unattributed",
    ]);
    const firstGroup = timeline[0];
    const secondGroup = timeline[4];
    expect(firstGroup?.kind === "tool-group" && firstGroup.calls[0]?.resultText).toBe("matched a");
    expect(secondGroup?.kind === "tool-group" && secondGroup.calls[0]?.pendingState).toBe(
      "interrupted",
    );
  });

  it("classifies tool families and normalizes Windows paths for unique file counts", () => {
    expect(classifyNativeChildToolFamily("read_file")).toBe("read");
    expect(classifyNativeChildToolFamily("mcp_agy-fast_fast_read_slices")).toBe("read");
    expect(classifyNativeChildToolFamily("batch_search")).toBe("search");
    expect(classifyNativeChildToolFamily("run_checks")).toBe("command");
    expect(classifyNativeChildToolFamily("apply_edits")).toBe("edit");
    expect(classifyNativeChildToolFamily("send_message")).toBe("other");

    expect(normalizeToolPathForCount("F:\\coop-code\\README.md")).toBe("f:/coop-code/readme.md");
    expect(normalizeToolPathForCount("file:///F:/coop-code/README.md")).toBe(
      "f:/coop-code/readme.md",
    );
    expect(normalizeToolPathForCount("f:/coop-code/readme.md")).toBe("f:/coop-code/readme.md");

    const sameFileTwice = buildNativeChildTimeline(
      makeChild([
        makeStep({
          index: 1,
          type: "PLANNER_RESPONSE",
          toolCalls: [
            { name: "read_file", input: '{"Path":"F:\\\\Repo\\\\App.tsx"}' },
            { name: "view_file", input: '{"AbsolutePath":"file:///f:/repo/app.tsx"}' },
          ],
        }),
      ]),
    );
    const sameGroup = sameFileTwice[0];
    expect(sameGroup?.kind).toBe("tool-group");
    if (sameGroup?.kind === "tool-group") {
      expect(sameGroup.uniqueFiles).toBe(1);
      expect(
        formatNativeChildToolGroupSummary(m, {
          family: sameGroup.family,
          uniqueFiles: sameGroup.uniqueFiles,
          calls: sameGroup.calls.length,
        }),
      ).toBe("Read 1 file (2 calls)");
    }

    const fourFiles = buildNativeChildTimeline(
      makeChild([
        makeStep({
          index: 1,
          type: "PLANNER_RESPONSE",
          toolCalls: [
            { name: "read_file", input: '{"Path":"a.ts"}' },
            { name: "read_file", input: '{"Path":"b.ts"}' },
            { name: "read_file", input: '{"Path":"c.ts"}' },
            { name: "read_file", input: '{"Path":"d.ts"}' },
          ],
        }),
      ]),
    );
    const fourGroup = fourFiles[0];
    expect(fourGroup?.kind).toBe("tool-group");
    if (fourGroup?.kind === "tool-group") {
      expect(fourGroup.uniqueFiles).toBe(4);
      expect(
        formatNativeChildToolGroupSummary(m, {
          family: fourGroup.family,
          uniqueFiles: fourGroup.uniqueFiles,
          calls: fourGroup.calls.length,
        }),
      ).toBe("Read 4 files");
    }
  });

  it("keeps stable expansion keys across streaming append and head truncation", () => {
    const stepA = makeStep({
      index: 10,
      type: "PLANNER_RESPONSE",
      thinking: "Plan A",
      toolCalls: [{ id: "tc-a", name: "read_file", input: '{"Path":"a.ts"}' }],
    });
    const stepB = makeStep({
      index: 12,
      type: "PLANNER_RESPONSE",
      toolCalls: [{ name: "grep_search", input: '{"Query":"foo"}' }],
    });
    const initial = buildNativeChildTimeline(
      makeChild([makeStep({ index: 1, type: "PLANNER_RESPONSE", text: "Early" }), stepA, stepB]),
    );
    const refreshed = buildNativeChildTimeline(
      makeChild([stepA, stepB, makeStep({ index: 14, type: "PLANNER_RESPONSE", text: "Done" })], {
        truncated: true,
      }),
    );
    const keyMap = (items: ReturnType<typeof buildNativeChildTimeline>) =>
      items.map((item) =>
        item.kind === "tool-group" ? [item.key, ...item.calls.map((c) => c.callKey)] : [item.key],
      );
    expect(keyMap(refreshed).slice(0, 3)).toEqual(keyMap(initial).slice(1, 4));
    expect(refreshed[0]?.key).toBe("thought:child-1:10");
    expect(refreshed[1]?.key).toBe("group:child-1:tc-a");
    expect(refreshed[2]?.key).toBe("group:child-1:12:0");
  });

  it("distinguishes trailing unpaired calls between running and completed/interrupted", () => {
    const callStep = makeStep({
      index: 1,
      type: "PLANNER_RESPONSE",
      status: "DONE",
      toolCalls: [{ name: "run_command", input: '{"CommandLine":"vp test"}' }],
    });
    const running = buildNativeChildTimeline(makeChild([callStep], { status: "running" }));
    const completed = buildNativeChildTimeline(makeChild([callStep], { status: "completed" }));
    const interrupted = buildNativeChildTimeline(makeChild([callStep], { status: "interrupted" }));
    const inProgressStep = buildNativeChildTimeline(
      makeChild([{ ...callStep, status: "RUNNING" }], { status: "unknown" }),
    );
    const completedDespiteStep = buildNativeChildTimeline(
      makeChild([{ ...callStep, status: "RUNNING" }], { status: "completed" }),
    );

    const stateOf = (items: ReturnType<typeof buildNativeChildTimeline>) =>
      items[0]?.kind === "tool-group" ? items[0].calls[0]?.pendingState : undefined;
    expect(stateOf(running)).toBe("waiting");
    expect(stateOf(completed)).toBe("interrupted");
    expect(stateOf(interrupted)).toBe("interrupted");
    expect(stateOf(inProgressStep)).toBe("waiting");
    expect(stateOf(completedDespiteStep)).toBe("interrupted");
  });

  it("slices long output past 1000 lines or 64 KB", () => {
    const manyLines = Array.from({ length: 1_005 }, (_, i) => `line-${i + 1}`).join("\n");
    const sliced = computeLongOutputSlice(manyLines);
    expect(sliced.isLong).toBe(true);
    expect(sliced.totalLines).toBe(1_005);
    expect(sliced.previewText.split("\n")).toHaveLength(200);

    const wideSingleLine = "a".repeat(70 * 1024);
    const wideSliced = computeLongOutputSlice(wideSingleLine);
    expect(wideSliced.isLong).toBe(true);
    expect(wideSliced.previewText.length).toBe(16 * 1024);

    const shortText = "hello\nworld";
    expect(computeLongOutputSlice(shortText)).toEqual({
      isLong: false,
      totalLines: 2,
      previewText: shortText,
    });
  });
});
