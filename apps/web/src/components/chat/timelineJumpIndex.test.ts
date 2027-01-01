import { NodeId, ProviderTurnId, RunAttemptId, RunId, TurnItemId } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";
import type { TimelineEntry } from "../../session-logic";
import { makeStreamingTimelineFixture } from "../../test-fixtures";
import type { TelemetryJumpTarget } from "./composerTelemetryDialog.logic";
import type { MessagesTimelineRow } from "./MessagesTimeline.logic";
import { createTimelineEntryLookup, createTimelineRowLookup } from "./timelineJumpIndex";

const createdAt = "2026-01-01T00:00:00.000Z";
const runId = RunId.make("run");
const target: TelemetryJumpTarget = {
  turnItemId: "source",
  providerTurnId: "provider",
  runId,
  turnOrdinal: null,
  unloaded: false,
};

function work(id: string, attempt = "a") {
  return {
    kind: "work",
    id,
    createdAt,
    entry: { id: `work-${id}`, createdAt, runId, label: "Read", tone: "tool" },
    attempt: {
      id: RunAttemptId.make(attempt),
      runId,
      attemptOrdinal: 1,
      rootNodeId: NodeId.make("node"),
      status: "superseded",
      completedAt: null,
    },
  } satisfies TimelineEntry;
}

describe("timeline jumps", () => {
  it("prefers item aliases, then provider, then run, preserving the first match per tier", () => {
    const projected = makeStreamingTimelineFixture().visibleTurnItems[1]!;
    const items = ["one", "two"].map((id) => ({
      ...work(id),
      entry: {
        ...work(id).entry,
        projectedItem: {
          ...projected,
          sourceItemId: TurnItemId.make(id === "two" ? "source" : id),
          item: {
            ...projected.item,
            id: TurnItemId.make(id + "-item"),
            providerTurnId: ProviderTurnId.make("provider"),
          },
        },
      },
    }));
    const entries = createTimelineEntryLookup([work("first"), ...items, work("source")]);
    expect(entries.byId("source")?.id).toBe("source");
    for (const turnItemId of ["source", "two-item", "work-two", "two"]) {
      expect(entries.telemetry({ ...target, turnItemId })?.entry.id).toBe("two");
    }
    expect(entries.telemetry({ ...target, turnItemId: "missing" })?.entry.id).toBe("one");
    expect(entries.telemetry({ ...target, turnItemId: null, providerTurnId: null })?.entry.id).toBe(
      "first",
    );
    expect(
      entries.telemetry({ ...target, turnItemId: null, providerTurnId: null, runId: null }),
    ).toBeNull();
  });

  it("resolves a folded group within one attempt and reindexes after expansion or prepend", () => {
    const last = work("last", "b");
    const entries = createTimelineEntryLookup([work("old"), work("new", "b"), last]);
    const request = { ...target, turnItemId: last.entry.id };
    const match = entries.telemetry(request);
    const groupId = "work-group:new";
    expect(match?.workGroupId).toBe(groupId);
    const fold = {
      kind: "turn-fold",
      runId,
      id: "fold",
      createdAt,
      label: "Worked",
      expanded: true,
    } satisfies MessagesTimelineRow;
    const toggle = {
      kind: "work-toggle",
      id: "toggle",
      groupId,
      createdAt,
      expanded: false,
      hiddenCount: 2,
      summary: "Tools",
      summaryKind: "mixed",
      hasFailure: false,
    } satisfies MessagesTimelineRow;
    const grouped = {
      kind: "work",
      id: "details",
      createdAt,
      groupedEntries: [last.entry],
      isExpandedToolGroup: true,
    } satisfies MessagesTimelineRow;
    const collapsed = createTimelineRowLookup([fold, toggle]);
    expect(collapsed.telemetry(match, request)).toEqual({
      rowIndex: 1,
      unexpandedWorkGroupId: groupId,
    });
    expect(collapsed.byId(grouped.id)).toBe(-1);
    const expanded = createTimelineRowLookup([fold, { ...toggle, expanded: true }, grouped]);
    expect(expanded.telemetry(match, request)).toEqual({
      rowIndex: 2,
      unexpandedWorkGroupId: null,
    });
    expect(expanded.byId(grouped.id)).toBe(2);
    expect(createTimelineRowLookup([fold]).telemetry(match, request)?.rowIndex).toBe(0);
  });

  it("identifies live work by item ID even before its entry is available", () => {
    const entry = work("live").entry;
    const live = {
      kind: "work-live",
      id: "row",
      createdAt,
      entry,
      groupedEntries: [entry],
      active: true,
      expanded: false,
      groupId: "live",
    } satisfies MessagesTimelineRow;
    const lookup = createTimelineRowLookup([live]);
    expect(lookup.telemetry(null, { ...target, turnItemId: entry.id })).toEqual({
      rowIndex: 0,
      unexpandedWorkGroupId: "live",
    });
    expect(lookup.byId(entry.id)).toBe(-1);
    expect(lookup.telemetry(null, target)).toBeNull();
  });
});
