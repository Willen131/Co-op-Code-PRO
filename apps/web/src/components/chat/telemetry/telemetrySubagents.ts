import type { OrchestrationV2Subagent } from "@coop-code/contracts";

import type { TelemetrySubagentRow, TelemetrySubagentStatusBucket } from "./telemetryDialogTypes";
import { toPercent } from "./telemetryTime";

export function subagentBucket(
  status: OrchestrationV2Subagent["status"],
): TelemetrySubagentStatusBucket {
  switch (status) {
    case "running":
    case "pending":
    case "waiting":
      return "running";
    case "failed":
      return "failed";
    case "completed":
    case "idle":
      return "completed";
    case "interrupted":
    case "cancelled":
      return "interrupted";
    default:
      return status satisfies never;
  }
}

function sortSubagents(rows: TelemetrySubagentRow[]): TelemetrySubagentRow[] {
  const order = { active: 0, failed: 1, completed: 2 };
  rows.sort((a, b) => order[a.statusGroup] - order[b.statusGroup]);
  if (rows.length < 2) return rows;
  const first = rows[0]!.fullTitle;
  let length = first.length;
  for (const row of rows) {
    let i = 0;
    while (i < length && first[i] === row.fullTitle[i]) i += 1;
    length = i;
  }
  while (length >= 4 && !/[\s:：\]】/|·–—-]/u.test(first[length - 1]!)) length -= 1;
  if (length < 4 || rows.some((row) => !row.fullTitle.slice(length).trim())) return rows;
  return rows.map((row) => ({ ...row, displayTitle: row.fullTitle.slice(length).trim() }));
}

export function summarizeSubagents(rows: TelemetrySubagentRow[], descendantThreadCount: number) {
  const counts = { running: 0, failed: 0, completed: 0, interrupted: 0 };
  let minStartMs = Infinity;
  let maxEndMs = -Infinity;
  let missing = 0;
  let maxRowTokens = 0;
  for (const { statusBucket, timelineRange, totalTokens } of rows) {
    counts[statusBucket] += 1;
    if (totalTokens === null) missing += 1;
    else maxRowTokens = Math.max(maxRowTokens, totalTokens);
    if (timelineRange) {
      minStartMs = Math.min(minStartMs, timelineRange.startMs);
      maxEndMs = Math.max(maxEndMs, timelineRange.endMs);
    }
  }
  const spanMs = maxEndMs - minStartMs;
  return {
    subagentRows: sortSubagents(rows).map((row) => {
      const range = row.timelineRange;
      if (!range) return row;
      return {
        ...row,
        timelineRange: {
          ...range,
          leftPercent: toPercent(range.startMs - minStartMs, spanMs),
          widthPercent: toPercent(range.endMs - range.startMs, spanMs),
        },
      };
    }),
    subagentsSummary: {
      totalCount: rows.length,
      loadedCount: rows.length,
      descendantThreadCount,
      runningCount: counts.running,
      completedCount: counts.completed,
      failedCount: counts.failed,
      interruptedCount: counts.interrupted,
      hideTokenColumn: missing > rows.length / 2,
      maxRowTokens,
      timeline: spanMs >= 0 ? { minStartMs, maxEndMs, spanMs } : null,
    },
  };
}
