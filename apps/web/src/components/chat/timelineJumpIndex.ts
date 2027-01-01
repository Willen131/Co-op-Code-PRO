import type { TimelineEntry } from "../../session-logic";
import type { TelemetryJumpTarget } from "./composerTelemetryDialog.logic";
import { timelineEntryRunId, type MessagesTimelineRow } from "./MessagesTimeline.logic";

// Render-phase disclosure updates can restart a render before the compiler
// commits a memoized result. Reuse the same lookup across those render passes.
function perSnapshot<S extends object, T>(create: (snapshot: S) => T) {
  const cache = new WeakMap<S, T>();
  return (snapshot: S) => {
    const existing = cache.get(snapshot);
    if (existing !== undefined) return existing;
    const value = create(snapshot);
    cache.set(snapshot, value);
    return value;
  };
}

function recordFirst<T>(map: Map<string, T>, id: string | null | undefined, value: T) {
  if (id != null && !map.has(id)) map.set(id, value);
}

// Keep find's exact IDs separate from telemetry aliases, which can collide with
// another entry's ID. The first match in timeline order wins within each tier.
function indexTelemetryEntries(entries: ReadonlyArray<TimelineEntry>) {
  const items = new Map<string, number>();
  const providers = new Map<string, number>();
  const runs = new Map<string, number>();
  const groups = new Map<number, string>();
  let groupId = "";
  for (const [index, entry] of entries.entries()) {
    recordFirst(items, entry.id, index);
    recordFirst(runs, timelineEntryRunId(entry), index);
    if (entry.kind === "mcp-app") recordFirst(items, entry.itemId, index);
    if (entry.kind !== "message" && entry.kind !== "work") continue;
    const projected = entry.kind === "message" ? entry.projectedItem : entry.entry.projectedItem;
    recordFirst(items, projected?.sourceItemId, index);
    recordFirst(items, projected?.item.id, index);
    recordFirst(providers, projected?.item.providerTurnId, index);
    if (entry.kind !== "work") continue;
    recordFirst(items, entry.entry.id, index);
    const previous = entries[index - 1];
    if (
      previous?.kind !== "work" ||
      (previous.entry.runId ?? null) !== (entry.entry.runId ?? null) ||
      previous.attempt?.id !== entry.attempt?.id
    ) {
      groupId = `work-group:${entry.id}`;
    }
    groups.set(index, groupId);
  }
  return { items, providers, runs, groups };
}

type TelemetryEntry = { readonly entry: TimelineEntry; readonly workGroupId: string | null };

// Each lookup belongs to one immutable snapshot. Normal scrolling/streaming
// allocates no maps, and using find doesn't build the telemetry indexes.
export const createTimelineEntryLookup = perSnapshot((entries: ReadonlyArray<TimelineEntry>) => {
  let exact: Map<string, TimelineEntry> | undefined;
  let telemetryIndex: ReturnType<typeof indexTelemetryEntries> | undefined;
  return {
    byId(id: string) {
      if (!exact) {
        exact = new Map();
        for (const entry of entries) recordFirst(exact, entry.id, entry);
      }
      return exact.get(id);
    },
    telemetry(target: TelemetryJumpTarget): TelemetryEntry | null {
      const { items, providers, runs, groups } = (telemetryIndex ??=
        indexTelemetryEntries(entries));
      const index =
        (target.turnItemId === null ? undefined : items.get(target.turnItemId)) ??
        (target.providerTurnId === null ? undefined : providers.get(target.providerTurnId)) ??
        (target.runId === null ? undefined : runs.get(target.runId));
      return index === undefined
        ? null
        : { entry: entries[index]!, workGroupId: groups.get(index) ?? null };
    },
  };
});

function indexTelemetryRows(rows: ReadonlyArray<MessagesTimelineRow>) {
  const workIds = new Map<string, number>();
  const workItems = new Map<string, number>();
  const toggles = new Map<string, number>();
  const runs = new Map<string, number>();
  for (const [index, row] of rows.entries()) {
    if (row.kind === "work" || row.kind === "work-live") {
      for (const item of row.groupedEntries) {
        recordFirst(workIds, item.id, index);
        recordFirst(workItems, item.id, index);
        recordFirst(workItems, item.projectedItem?.sourceItemId, index);
        recordFirst(workItems, item.projectedItem?.item.id, index);
      }
    } else if (row.kind === "work-toggle") {
      recordFirst(toggles, row.groupId, index);
    } else if (row.kind === "message" || row.kind === "turn-fold") {
      recordFirst(runs, row.kind === "message" ? row.message.runId : row.runId, index);
    }
  }
  return { workIds, workItems, toggles, runs };
}

export const createTimelineRowLookup = perSnapshot((rows: ReadonlyArray<MessagesTimelineRow>) => {
  let exact: Map<string, number> | undefined;
  let telemetryIndex: ReturnType<typeof indexTelemetryRows> | undefined;
  function byId(id: string) {
    if (!exact) {
      exact = new Map();
      for (const [index, row] of rows.entries()) recordFirst(exact, row.id, index);
    }
    return exact.get(id) ?? -1;
  }
  return {
    byId,
    telemetry(match: TelemetryEntry | null, target: TelemetryJumpTarget) {
      const { workIds, workItems, toggles, runs } = (telemetryIndex ??= indexTelemetryRows(rows));
      const direct = match ? byId(match.entry.id) : -1;
      // A grouped work item may precede a direct row. Preserve row order,
      // falling back to the disclosure, then the run, only when both miss.
      const work = Math.min(
        (match && workIds.get(match.entry.id)) ?? Infinity,
        (target.turnItemId === null ? undefined : workItems.get(target.turnItemId)) ?? Infinity,
      );
      if (direct >= 0 && direct <= work) return { rowIndex: direct, unexpandedWorkGroupId: null };
      const group = match?.workGroupId;
      const index = work < Infinity ? work : group == null ? undefined : toggles.get(group);
      if (index !== undefined) {
        const row = rows[index]!;
        return {
          rowIndex: index,
          unexpandedWorkGroupId:
            (row.kind === "work-live" || row.kind === "work-toggle") && !row.expanded
              ? row.groupId
              : null,
        };
      }
      const run = target.runId === null ? undefined : runs.get(target.runId);
      return run === undefined ? null : { rowIndex: run, unexpandedWorkGroupId: null };
    },
  };
});
