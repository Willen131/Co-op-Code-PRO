import type { ComponentType } from "react";
import { useGT } from "gt-react";

import { cn } from "~/lib/utils";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../../ui/tooltip";
import type {
  ComposerTelemetryDialogModel,
  TelemetrySubagentRow,
  TelemetrySubagentStatusBucket,
} from "../composerTelemetryDialog.logic";
import { formatCompactDuration, UNAVAILABLE_DASH } from "./telemetryFormat";
import {
  TELEMETRY_BG_CLASS,
  TELEMETRY_TEXT_CLASS,
  type TelemetryStatusTone,
} from "./telemetryTokens";

interface TelemetrySubagentGanttProps {
  readonly timeline: ComposerTelemetryDialogModel["subagentsSummary"]["timeline"];
  readonly rows: readonly TelemetrySubagentRow[];
  readonly statuses: Record<
    TelemetrySubagentStatusBucket,
    {
      readonly label: string;
      readonly tone: TelemetryStatusTone;
      readonly Icon: ComponentType<{ className?: string; "aria-hidden"?: boolean }>;
    }
  >;
  readonly onSelectGanttRow: (id: TelemetrySubagentRow["subagent"]["id"]) => void;
}

export function TelemetrySubagentGantt({
  timeline,
  rows,
  statuses,
  onSelectGanttRow,
}: TelemetrySubagentGanttProps) {
  const gt = useGT();
  if (!timeline || !rows.some((row) => row.timelineRange)) return null;

  return (
    <div data-slot="telemetry-subagent-gantt" className="space-y-1 text-2xs tabular-nums">
      <div className="flex justify-between ps-30 pe-2 text-text-muted">
        <span>{gt("0s")}</span>
        <span>{timeline.spanMs === 0 ? gt("0s") : formatCompactDuration(timeline.spanMs)}</span>
      </div>
      <div className="max-h-36 overflow-y-auto">
        {rows.map((row) => {
          const range = row.timelineRange;
          const name = row.displayTitle || row.fullTitle || UNAVAILABLE_DASH;
          const status = statuses[row.statusBucket];
          const StatusIcon = status.Icon;
          return (
            <div key={row.subagent.id} className="flex items-center gap-2 pe-2">
              <span className="flex w-28 shrink-0 items-center gap-1.5 text-text-secondary">
                <StatusIcon
                  aria-hidden
                  className={cn("size-3 shrink-0", TELEMETRY_TEXT_CLASS[status.tone])}
                />
                <span className="min-w-0 truncate">{name}</span>
              </span>
              {range ? (
                <Tooltip>
                  <TooltipTrigger
                    render={
                      <button
                        type="button"
                        onClick={() => onSelectGanttRow(row.subagent.id)}
                        className="flex h-6 min-w-0 flex-1 cursor-pointer items-center rounded-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                      />
                    }
                  >
                    <span className="sr-only">{name}</span>
                    <span className="relative h-2 w-full rounded-full bg-telemetry-track">
                      <span
                        className={cn(
                          "absolute inset-y-0 rounded-full",
                          TELEMETRY_BG_CLASS[status.tone],
                        )}
                        style={{
                          left: `${Math.min(range.leftPercent, 98)}%`,
                          width: `${Math.max(range.widthPercent, 2)}%`,
                        }}
                      />
                    </span>
                  </TooltipTrigger>
                  <TooltipPopup>
                    {row.fullTitle || name} · {formatCompactDuration(row.durationMs)} ·{" "}
                    {status.label}
                  </TooltipPopup>
                </Tooltip>
              ) : (
                <span className="my-2 h-2 flex-1 rounded-full bg-telemetry-track opacity-30" />
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}
