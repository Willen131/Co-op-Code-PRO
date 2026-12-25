import { useGT, useMessages } from "gt-react";
import {
  AlertTriangleIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  RefreshCwIcon,
  XCircleIcon,
  ZapIcon,
} from "lucide-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../../ui/tooltip";
import type {
  ComposerTelemetryDialogViewModel,
  TelemetryJumpTarget,
} from "../composerTelemetryDialog.logic";
import {
  formatAnomalyKindLabel,
  formatEpochRelative,
  isJumpTargetActionable,
} from "./telemetryFormat";
import {
  TELEMETRY_BORDER_CLASS,
  TELEMETRY_SURFACE_CLASS,
  TELEMETRY_TEXT_CLASS,
  type TelemetryStatusTone,
} from "./telemetryTokens";

interface TelemetryAnomalyBannerProps {
  readonly anomalies: ComposerTelemetryDialogViewModel["anomalies"];
  readonly now: number;
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
}

interface AnomalyCapsule {
  readonly id: string;
  readonly label: string;
  readonly count: number;
  readonly tone: TelemetryStatusTone;
  readonly Icon: typeof AlertTriangleIcon;
}

export function TelemetryAnomalyBanner({
  anomalies,
  now,
  onJumpToTarget,
}: TelemetryAnomalyBannerProps) {
  const gt = useGT();
  const messages = useMessages();
  const [expanded, setExpanded] = useState(false);

  const hasSignal = Boolean(anomalies.hasAnySignal) || anomalies.items.length > 0;
  if (!hasSignal) return null;

  const counts = anomalies.capsules ?? {
    toolFailures: anomalies.counts.tool_failure,
    suspectedLoops: anomalies.counts.suspected_loop ?? 0,
    cacheDrops: anomalies.counts.cache_drop ?? 0,
    otherErrors:
      anomalies.counts.error +
      anomalies.counts.failed +
      anomalies.counts.retry +
      anomalies.counts.interrupted,
  };

  const capsules: AnomalyCapsule[] = [];
  if (counts.toolFailures > 0) {
    capsules.push({
      id: "tool_failures",
      label: gt("Tool failures"),
      count: counts.toolFailures,
      tone: "error",
      Icon: XCircleIcon,
    });
  }
  if (counts.suspectedLoops > 0) {
    capsules.push({
      id: "suspected_loops",
      label: gt("Suspected loops"),
      count: counts.suspectedLoops,
      tone: "warning",
      Icon: RefreshCwIcon,
    });
  }
  if (counts.cacheDrops > 0) {
    capsules.push({
      id: "cache_drops",
      label: gt("Cache drops"),
      count: counts.cacheDrops,
      tone: "warning",
      Icon: ZapIcon,
    });
  }
  if (counts.otherErrors > 0) {
    capsules.push({
      id: "other_errors",
      label: gt("Errors"),
      count: counts.otherErrors,
      tone: "error",
      Icon: AlertTriangleIcon,
    });
  }
  if (capsules.length === 0) {
    capsules.push({
      id: "fallback_errors",
      label: gt("Errors"),
      count: anomalies.totalCount > 0 ? anomalies.totalCount : anomalies.items.length,
      tone: "error",
      Icon: AlertTriangleIcon,
    });
  }

  const latestTurnText =
    anomalies.latestTurnOrdinal !== null
      ? gt("Latest at turn {turn}", { turn: anomalies.latestTurnOrdinal })
      : null;

  const summaryContent = (
    <>
      <span className="flex min-w-0 flex-wrap items-center gap-1.5 tabular-nums">
        {capsules.map(({ id, label, count, tone, Icon }) => (
          <span
            key={id}
            className={cn(
              "inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-2xs font-medium",
              TELEMETRY_SURFACE_CLASS[tone],
              TELEMETRY_BORDER_CLASS[tone],
              TELEMETRY_TEXT_CLASS[tone],
            )}
          >
            <Icon aria-hidden="true" className="size-3 shrink-0" />
            <span>{label}</span>
            <span>{count}</span>
          </span>
        ))}
      </span>
      {expanded ? (
        <ChevronDownIcon className="size-3.5 shrink-0 text-text-muted" aria-hidden="true" />
      ) : (
        <ChevronRightIcon className="size-3.5 shrink-0 text-text-muted" aria-hidden="true" />
      )}
    </>
  );

  const summaryButtonClass =
    "flex w-full cursor-pointer items-center justify-between gap-2 px-6 py-2 text-left text-xs transition-colors hover:bg-track/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60";

  return (
    <section data-slot="telemetry-anomaly-banner" className="border-y border-hairline">
      {latestTurnText !== null ? (
        <Tooltip>
          <TooltipTrigger
            render={
              <button
                type="button"
                aria-expanded={expanded}
                onClick={() => setExpanded((prev) => !prev)}
                className={summaryButtonClass}
              />
            }
          >
            {summaryContent}
          </TooltipTrigger>
          <TooltipPopup side="bottom">
            <span className="text-2xs tabular-nums">{latestTurnText}</span>
          </TooltipPopup>
        </Tooltip>
      ) : (
        <button
          type="button"
          aria-expanded={expanded}
          onClick={() => setExpanded((prev) => !prev)}
          className={summaryButtonClass}
        >
          {summaryContent}
        </button>
      )}
      {expanded && anomalies.items.length > 0 ? (
        <ul className="max-h-44 divide-y divide-hairline overflow-y-auto border-t border-hairline px-6 py-1">
          {anomalies.items.map((item) => {
            const canJump = onJumpToTarget !== undefined && isJumpTargetActionable(item.jumpTarget);
            const unloaded = item.jumpTarget?.unloaded === true;
            const rel = formatEpochRelative(item.atMs, now, messages);
            const isWarningKind =
              item.kind === "retry" ||
              item.kind === "interrupted" ||
              item.kind === "suspected_loop" ||
              item.kind === "cache_drop";
            const locParts: string[] = [];
            if (item.turnOrdinal !== null) {
              locParts.push(gt("Turn {turn}", { turn: item.turnOrdinal }));
            }
            if (item.stepOrdinal !== null) {
              locParts.push(`#${item.stepOrdinal}`);
            }
            return (
              <li key={item.id} className="flex items-start justify-between gap-3 py-2 text-xs">
                <div className="min-w-0 flex-1 space-y-0.5">
                  <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 tabular-nums">
                    <span
                      className={cn(
                        "font-medium",
                        isWarningKind ? TELEMETRY_TEXT_CLASS.warning : TELEMETRY_TEXT_CLASS.error,
                      )}
                    >
                      {formatAnomalyKindLabel(item.kind, gt)}
                    </span>
                    {locParts.length > 0 ? (
                      <span className="text-text-muted">{locParts.join(" · ")}</span>
                    ) : null}
                    {item.title ? (
                      <span className="truncate font-medium text-text-primary">{item.title}</span>
                    ) : null}
                    {rel ? <span className="text-text-faint">{rel}</span> : null}
                  </div>
                  {item.message ? (
                    <p className="line-clamp-2 text-2xs text-text-muted">{item.message}</p>
                  ) : null}
                </div>
                {canJump && item.jumpTarget !== null ? (
                  <button
                    type="button"
                    onClick={() => onJumpToTarget(item.jumpTarget!)}
                    className="shrink-0 cursor-pointer rounded-md px-2 py-1 text-2xs font-medium text-text-secondary transition-colors hover:bg-track hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                  >
                    {gt("Jump")}
                  </button>
                ) : (
                  <Tooltip>
                    <TooltipTrigger render={<span className="inline-flex shrink-0" />}>
                      <button
                        type="button"
                        disabled
                        className="cursor-not-allowed rounded-md px-2 py-1 text-2xs font-medium text-text-faint"
                      >
                        {gt("Jump")}
                      </button>
                    </TooltipTrigger>
                    <TooltipPopup side="left">
                      <span className="text-2xs">
                        {unloaded
                          ? gt("Located in earlier unloaded history")
                          : gt("Timeline target unavailable")}
                      </span>
                    </TooltipPopup>
                  </Tooltip>
                )}
              </li>
            );
          })}
        </ul>
      ) : null}
    </section>
  );
}
