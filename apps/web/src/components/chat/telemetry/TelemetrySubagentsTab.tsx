import type { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { useGT, useMessages } from "gt-react";
import {
  AlertCircleIcon,
  CheckCircle2Icon,
  CircleDotIcon,
  InfoIcon,
  XCircleIcon,
} from "lucide-react";
import { useRef, useState } from "react";

import { cn } from "~/lib/utils";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../../ui/tooltip";
import { formatCompactTokenCount } from "../composerTelemetry.logic";
import type {
  ComposerTelemetryDialogModel,
  TelemetrySubagentRow,
  TelemetrySubagentStatusBucket,
} from "../composerTelemetryDialog.logic";
import { TelemetrySubagentGantt } from "./TelemetrySubagentGantt";
import { formatCompactDuration, UNAVAILABLE_DASH } from "./telemetryFormat";
import {
  classifyModelFamily,
  TELEMETRY_BG_CLASS,
  TELEMETRY_BORDER_CLASS,
  TELEMETRY_MODEL_PILL_CLASS,
  TELEMETRY_SURFACE_CLASS,
  TELEMETRY_TEXT_CLASS,
} from "./telemetryTokens";

type SubagentId = TelemetrySubagentRow["subagent"]["id"];
const buckets = ["running", "failed", "completed", "interrupted"] as const;

interface TelemetrySubagentsTabProps {
  readonly viewModel: ComposerTelemetryDialogModel;
  readonly onSelectThread?:
    | ((threadId: ThreadId, environmentId?: EnvironmentId) => void)
    | undefined;
}

function resolveSubagentTarget(row: TelemetrySubagentRow): {
  readonly threadId: ThreadId;
  readonly environmentId?: EnvironmentId;
} | null {
  if (row.subagent.remoteChild) {
    return {
      threadId: row.subagent.remoteChild.threadId,
      environmentId: row.subagent.remoteChild.environmentId,
    };
  }
  if (row.subagent.childThreadId) {
    return { threadId: row.subagent.childThreadId };
  }
  return null;
}

export function TelemetrySubagentsTab({ viewModel, onSelectThread }: TelemetrySubagentsTabProps) {
  const gt = useGT();
  const messages = useMessages();
  const { subagentRows, subagentsSummary } = viewModel;
  const [activeFilter, setActiveFilter] = useState<TelemetrySubagentStatusBucket | null>(null);
  const [highlightedId, setHighlightedId] = useState<SubagentId | null>(null);
  const rowRefs = useRef(new Map<SubagentId, HTMLTableRowElement>());

  function onSelectGanttRow(id: SubagentId) {
    setHighlightedId(id);
    rowRefs.current.get(id)?.scrollIntoView({
      behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth",
      block: "nearest",
    });
  }

  if (subagentsSummary.totalCount === 0 && subagentRows.length === 0) {
    return <p className="py-6 text-xs text-text-muted">{gt("No subagents in this session")}</p>;
  }

  const statuses = {
    running: {
      label: gt("Running"),
      tone: "warning",
      Icon: CircleDotIcon,
      count: subagentsSummary.runningCount,
    },
    failed: {
      label: gt("Failed"),
      tone: "error",
      Icon: AlertCircleIcon,
      count: subagentsSummary.failedCount,
    },
    completed: {
      label: gt("Completed"),
      tone: "healthy",
      Icon: CheckCircle2Icon,
      count: subagentsSummary.completedCount,
    },
    interrupted: {
      label: gt("Interrupted"),
      tone: "muted",
      Icon: XCircleIcon,
      count: subagentsSummary.interruptedCount ?? 0,
    },
  } as const;
  const rows = activeFilter
    ? subagentRows.filter((row) => row.statusBucket === activeFilter)
    : subagentRows;
  const { totalCount, descendantThreadCount, maxRowTokens, hideTokenColumn } = subagentsSummary;

  return (
    <div data-slot="telemetry-subagents-tab" className="space-y-3 py-1">
      <TelemetrySubagentGantt
        timeline={subagentsSummary.timeline}
        rows={rows}
        statuses={statuses}
        onSelectGanttRow={onSelectGanttRow}
      />
      <div className="flex flex-wrap items-center gap-1.5 text-xs tabular-nums">
        <Tooltip>
          <TooltipTrigger render={<span className="text-text-secondary" />}>
            {gt("{count, plural, one {{short} subagent} other {{short} subagents}}", {
              count: totalCount,
              short: formatCompactTokenCount(totalCount),
            })}
          </TooltipTrigger>
          <TooltipPopup>{totalCount.toLocaleString()}</TooltipPopup>
        </Tooltip>
        {descendantThreadCount > totalCount ? (
          <Tooltip>
            <TooltipTrigger render={<span tabIndex={0} className="text-text-muted" />}>
              <InfoIcon aria-label={gt("Descendants")} className="size-3.5" />
            </TooltipTrigger>
            <TooltipPopup>
              {gt("Including descendants: {count}", {
                count: descendantThreadCount.toLocaleString(),
              })}
            </TooltipPopup>
          </Tooltip>
        ) : null}
        {buckets.map((bucket) => {
          const { tone, label, count } = statuses[bucket];
          const selected = activeFilter === bucket;
          return (
            <Tooltip key={bucket}>
              <TooltipTrigger
                render={
                  <button
                    type="button"
                    aria-pressed={selected}
                    onClick={() => {
                      setActiveFilter(selected ? null : bucket);
                      setHighlightedId(null);
                    }}
                    className={cn(
                      "inline-flex cursor-pointer items-center gap-1 rounded-full border px-2 py-1 text-2xs font-medium hover:ring-1 hover:ring-inset focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
                      TELEMETRY_SURFACE_CLASS[tone],
                      TELEMETRY_TEXT_CLASS[tone],
                      TELEMETRY_BORDER_CLASS[tone],
                      selected && "ring-1 ring-current ring-inset",
                    )}
                  />
                }
              >
                <span
                  className={cn("size-1.5 rounded-full", TELEMETRY_BG_CLASS[tone])}
                  aria-hidden="true"
                />
                {label} {formatCompactTokenCount(count)}
              </TooltipTrigger>
              <TooltipPopup>
                {label} {count.toLocaleString()}
              </TooltipPopup>
            </Tooltip>
          );
        })}
      </div>

      <div className="overflow-x-auto border-t border-hairline">
        <table className="w-full border-collapse text-left text-xs tabular-nums">
          <thead>
            <tr className="border-b border-hairline text-2xs font-medium text-text-muted">
              <th className="py-2 pe-3 ps-2 font-medium">{gt("Name")}</th>
              <th className="py-2 pe-3 font-medium">{gt("Model")}</th>
              <th className="py-2 pe-3 text-right font-medium">{gt("Duration")}</th>
              {!hideTokenColumn ? (
                <th className="py-2 pe-3 text-right font-medium">{gt("Tokens")}</th>
              ) : null}
              <th className="py-2 text-right font-medium">{gt("Status")}</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-hairline">
            {rows.map((row) => {
              const { id } = row.subagent;
              const { tone, label, Icon } =
                statuses[
                  row.statusBucket ?? (row.statusGroup === "active" ? "running" : row.statusGroup)
                ];
              const target = resolveSubagentTarget(row);
              const clickable = target !== null && onSelectThread !== undefined;
              const openRow = () => {
                if (target && onSelectThread) {
                  onSelectThread(target.threadId, target.environmentId);
                }
              };
              return (
                <tr
                  key={id}
                  ref={(element) => {
                    if (element) rowRefs.current.set(id, element);
                    else rowRefs.current.delete(id);
                  }}
                  onClick={clickable ? openRow : undefined}
                  className={cn(
                    "h-9 transition-colors",
                    clickable && "cursor-pointer hover:bg-track/40",
                    highlightedId === id &&
                      "bg-telemetry-cat-blue-surface outline-1 -outline-offset-1 outline-telemetry-cat-blue",
                  )}
                >
                  <td className="relative max-w-56 py-1.5 pe-3 ps-2">
                    <span
                      aria-hidden="true"
                      className={cn(
                        "absolute inset-y-1 left-0 w-0.75 rounded-full",
                        TELEMETRY_BG_CLASS[tone],
                      )}
                    />
                    <Tooltip>
                      <TooltipTrigger
                        render={
                          clickable ? (
                            <button
                              type="button"
                              onClick={(event) => {
                                event.stopPropagation();
                                openRow();
                              }}
                              className="block max-w-full cursor-pointer truncate text-left font-medium text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                            />
                          ) : (
                            <span className="block max-w-full truncate font-medium text-text-primary" />
                          )
                        }
                      >
                        {row.displayTitle || row.fullTitle || UNAVAILABLE_DASH}
                      </TooltipTrigger>
                      <TooltipPopup side="top">
                        <span className="text-2xs">{row.fullTitle || row.displayTitle}</span>
                      </TooltipPopup>
                    </Tooltip>
                  </td>
                  <td className="max-w-32 py-1.5 pe-3 text-text-muted">
                    {row.modelLabel ? (
                      <Tooltip>
                        <TooltipTrigger
                          render={
                            <span
                              className={cn(
                                "block w-fit max-w-full truncate rounded-full border px-1.5 py-0.5 text-2xs",
                                TELEMETRY_MODEL_PILL_CLASS[classifyModelFamily(row.modelLabel)],
                              )}
                            />
                          }
                        >
                          {row.modelLabel}
                        </TooltipTrigger>
                        <TooltipPopup>{row.modelLabel}</TooltipPopup>
                      </Tooltip>
                    ) : (
                      UNAVAILABLE_DASH
                    )}
                  </td>
                  <td className="whitespace-nowrap py-1.5 pe-3 text-right text-text-secondary">
                    {formatCompactDuration(row.durationMs, messages)}
                  </td>
                  {!hideTokenColumn ? (
                    <td className="whitespace-nowrap py-1.5 pe-3 text-right text-text-secondary">
                      {row.totalTokens !== null ? (
                        <Tooltip>
                          <TooltipTrigger
                            render={<span className="inline-flex items-center gap-1.5" />}
                          >
                            {formatCompactTokenCount(row.totalTokens)}
                            {maxRowTokens > 0 ? (
                              <span
                                className="h-1 w-10 rounded-full bg-telemetry-track"
                                aria-hidden="true"
                              >
                                <span
                                  className="block h-full rounded-full bg-telemetry-cat-output"
                                  style={{ width: `${(row.totalTokens / maxRowTokens) * 100}%` }}
                                />
                              </span>
                            ) : null}
                          </TooltipTrigger>
                          <TooltipPopup>{row.totalTokens.toLocaleString()}</TooltipPopup>
                        </Tooltip>
                      ) : (
                        UNAVAILABLE_DASH
                      )}
                    </td>
                  ) : null}
                  <td className="py-1.5 text-right">
                    <Tooltip>
                      <TooltipTrigger
                        render={<span tabIndex={0} className="inline-flex align-middle" />}
                      >
                        <Icon
                          aria-label={label}
                          className={cn("size-3.5", TELEMETRY_TEXT_CLASS[tone])}
                        />
                      </TooltipTrigger>
                      <TooltipPopup>{label}</TooltipPopup>
                    </Tooltip>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}
