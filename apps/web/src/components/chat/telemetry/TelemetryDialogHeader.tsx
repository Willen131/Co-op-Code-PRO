import { useGT } from "gt-react";
import { InfoIcon } from "lucide-react";

import { cn } from "~/lib/utils";
import { DialogHeader, DialogTitle } from "../../ui/dialog";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../../ui/tooltip";
import type {
  TelemetryActiveActionKind,
  TelemetryHeaderModel,
  TelemetryHeaderStatusKind,
} from "../composerTelemetryDialog.logic";
import { formatCompactDuration, formatScopeDescription, UNAVAILABLE_DASH } from "./telemetryFormat";
import {
  TELEMETRY_BG_CLASS,
  TELEMETRY_BORDER_CLASS,
  TELEMETRY_SURFACE_CLASS,
  TELEMETRY_TEXT_CLASS,
  type TelemetryStatusTone,
} from "./telemetryTokens";

interface TelemetryDialogHeaderProps {
  readonly header: TelemetryHeaderModel;
  readonly activeModelLabel?: string | null | undefined;
}

function statusPillMeta(
  status: TelemetryHeaderStatusKind,
  gt: ReturnType<typeof useGT>,
): { readonly label: string; readonly tone: TelemetryStatusTone } {
  switch (status) {
    case "running":
      return { label: gt("Running"), tone: "healthy" };
    case "awaiting_approval":
      return { label: gt("Awaiting approval"), tone: "warning" };
    case "error":
      return { label: gt("Error"), tone: "error" };
    case "idle":
      return { label: gt("Idle"), tone: "muted" };
  }
}

function activeActionLabel(
  kind: TelemetryActiveActionKind,
  detail: string | null,
  gt: ReturnType<typeof useGT>,
): string | null {
  if (kind === null) return null;
  if (detail && detail.trim().length > 0) return detail.trim();
  switch (kind) {
    case "tool":
      return gt("Calling tool");
    case "subagent":
      return gt("Running subagent");
    case "approval":
      return gt("Waiting for approval");
    case "compacting":
      return gt("Compacting context");
    case "thinking":
      return gt("Thinking");
  }
}

export function TelemetryDialogHeader({ header, activeModelLabel }: TelemetryDialogHeaderProps) {
  const gt = useGT();
  const pill = statusPillMeta(header.status, gt);
  const showActiveDetail = header.status === "running" || header.status === "awaiting_approval";
  const actionText = showActiveDetail
    ? activeActionLabel(header.activeActionKind, header.activeActionDetail, gt)
    : null;
  const rawElapsed =
    showActiveDetail && header.activeActionKind !== null && header.activeStepElapsedMs !== null
      ? formatCompactDuration(header.activeStepElapsedMs)
      : null;
  const elapsedText = rawElapsed !== null && rawElapsed !== UNAVAILABLE_DASH ? rawElapsed : null;
  const scopeText = formatScopeDescription(header, gt);

  return (
    <DialogHeader>
      <div className="flex flex-wrap items-center gap-2 pe-8">
        <DialogTitle>{gt("Session telemetry")}</DialogTitle>
        <span
          data-slot="telemetry-status-pill"
          className={cn(
            "inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-xs font-medium tabular-nums",
            TELEMETRY_SURFACE_CLASS[pill.tone],
            TELEMETRY_BORDER_CLASS[pill.tone],
            TELEMETRY_TEXT_CLASS[pill.tone],
          )}
        >
          <span
            aria-hidden="true"
            className={cn("size-1.5 shrink-0 rounded-full", TELEMETRY_BG_CLASS[pill.tone])}
          />
          <span>{pill.label}</span>
          {actionText !== null || elapsedText !== null ? (
            <span className="font-normal text-text-muted">
              {actionText !== null && elapsedText !== null
                ? `${actionText} · ${elapsedText}`
                : (actionText ?? elapsedText)}
            </span>
          ) : null}
        </span>
        <Tooltip>
          <TooltipTrigger
            render={
              <button
                type="button"
                aria-label={gt("Telemetry scope")}
                className="inline-flex size-6 items-center justify-center rounded-md text-text-muted transition-colors hover:bg-track hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
              />
            }
          >
            <InfoIcon className="size-3.5" aria-hidden="true" />
          </TooltipTrigger>
          <TooltipPopup side="bottom">
            <div className="flex flex-col gap-0.5 text-2xs">
              <span>{scopeText}</span>
              {activeModelLabel ? (
                <span className="text-text-muted">{activeModelLabel}</span>
              ) : null}
            </div>
          </TooltipPopup>
        </Tooltip>
      </div>
    </DialogHeader>
  );
}
