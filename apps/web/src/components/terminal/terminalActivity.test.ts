import { describe, expect, it } from "vite-plus/test";
import type { TerminalActivity } from "@coop-code/contracts";

import {
  resolveSidebarTerminalIndicatorState,
  terminalActivityPresentation,
  terminalActivitySummaryLabel,
} from "./terminalActivity";
import type { ThreadTerminalActivitySummary } from "../../state/terminalSessions";

const EMPTY_SUMMARY: ThreadTerminalActivitySummary = {
  loaded: true,
  primaryActivity: null,
  primaryTerminalId: null,
  activeCount: 0,
  runningCount: 0,
  entries: [],
  activityByTerminalId: new Map(),
};

describe("terminalActivity presentation", () => {
  it("maps every TerminalActivity value and only pulses while running", () => {
    const activities: ReadonlyArray<TerminalActivity> = [
      "running",
      "approval",
      "authentication",
      "input",
      "completed",
      "failed",
    ];
    for (const activity of activities) {
      const presentation = terminalActivityPresentation(activity);
      expect(presentation.activity).toBe(activity);
      expect(presentation.label.length).toBeGreaterThan(0);
      expect(presentation.colorClass.length).toBeGreaterThan(0);
      expect(presentation.dotClass.length).toBeGreaterThan(0);
      expect(presentation.pulse).toBe(activity === "running");
    }
  });

  it("formats singular/plural running labels and action-aware status labels", () => {
    expect(terminalActivitySummaryLabel("running", 1)).toBe("1 terminal process running");
    expect(terminalActivitySummaryLabel("running", 3)).toBe("3 terminal processes running");
    expect(terminalActivitySummaryLabel("running", 2, undefined, true)).toBe(
      "2 terminal processes running. Open terminal",
    );
    expect(terminalActivitySummaryLabel("approval", 1, undefined, true)).toBe(
      "Terminal waiting for approval. Open terminal",
    );
    expect(terminalActivitySummaryLabel("authentication", 1)).toBe(
      "Terminal waiting for authentication",
    );
    expect(terminalActivitySummaryLabel("input", 1)).toBe("Terminal waiting for input");
    expect(terminalActivitySummaryLabel("completed", 1)).toBe("Terminal command completed");
    expect(terminalActivitySummaryLabel("failed", 1)).toBe("Terminal command failed");
  });

  it("uses authoritative summary when loaded and falls back only while unloaded", () => {
    expect(resolveSidebarTerminalIndicatorState(EMPTY_SUMMARY, ["term-1"])).toBeNull();
    expect(
      resolveSidebarTerminalIndicatorState({ ...EMPTY_SUMMARY, loaded: false }, [
        "term-1",
        "term-2",
      ]),
    ).toEqual({
      activity: "running",
      targetTerminalId: "term-1",
      count: 2,
    });
    expect(
      resolveSidebarTerminalIndicatorState(
        {
          loaded: true,
          primaryActivity: "approval",
          primaryTerminalId: "term-2",
          activeCount: 2,
          runningCount: 1,
          entries: [
            {
              terminalId: "term-2",
              activity: "approval",
              updatedAt: "2026-09-04T00:00:02.000Z",
              label: "Terminal 2",
            },
            {
              terminalId: "term-1",
              activity: "running",
              updatedAt: "2026-09-04T00:00:01.000Z",
              label: "Terminal 1",
            },
          ],
          activityByTerminalId: new Map([
            ["term-2", "approval"],
            ["term-1", "running"],
          ]),
        },
        ["term-1"],
      ),
    ).toEqual({
      activity: "approval",
      targetTerminalId: "term-2",
      count: 1,
    });
  });
});
