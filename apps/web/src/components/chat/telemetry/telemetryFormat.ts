import type { ThreadTokenUsageSnapshot } from "@coop-code/contracts";
import { formatUsd } from "@coop-code/shared/usageFormat";
import type { useGT, useMessages } from "gt-react";

import { formatRelativeTimeLabel } from "../../../timestampFormat";
import type {
  TelemetryAnomalyKind,
  TelemetryHeaderModel,
  TelemetryJumpTarget,
} from "../composerTelemetryDialog.logic";

export const UNAVAILABLE_DASH = "\u2013";

export function formatReportedCost(
  cost: NonNullable<ThreadTokenUsageSnapshot["cost"]>,
  locale: string | undefined,
): string {
  const currency = cost.currency.trim();
  if (currency.toUpperCase() === "USD") {
    return formatUsd(cost.amount, locale);
  }
  const intlLocale = locale === undefined || locale === "en" ? "en-US" : locale;
  try {
    return new Intl.NumberFormat(intlLocale, {
      style: "currency",
      currency,
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    }).format(cost.amount);
  } catch {
    return `${cost.amount.toFixed(2)} ${currency}`;
  }
}

export function formatEpochRelative(
  atMs: number | null,
  now: number,
  messages: ReturnType<typeof useMessages>,
): string | null {
  if (atMs === null || !Number.isFinite(atMs)) return null;
  const label = formatRelativeTimeLabel(new Date(atMs).toISOString(), now, messages);
  return label.length > 0 ? label : null;
}

export function formatCompactDuration(
  ms: number | null,
  _messages?: ReturnType<typeof useMessages>,
): string {
  if (ms === null || !Number.isFinite(ms) || ms <= 0) return UNAVAILABLE_DASH;
  if (ms < 1000) return "<1s";
  const seconds = Math.round(ms / 1000);
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  const suffix = (value: number, unit: string) =>
    value ? String(value).padStart(2, "0") + unit : "";
  return minutes < 60
    ? `${minutes}m${suffix(seconds % 60, "s")}`
    : `${Math.floor(minutes / 60)}h${suffix(minutes % 60, "m")}`;
}

export function formatAnomalyKindLabel(
  kind: TelemetryAnomalyKind,
  gt: ReturnType<typeof useGT>,
): string {
  switch (kind) {
    case "suspected_loop":
      return gt("Suspected loop");
    case "cache_drop":
      return gt("Cache drop");
    case "tool_failure":
      return gt("Tool failure");
    case "retry":
      return gt("Retry");
    case "interrupted":
      return gt("Interrupted");
    case "failed":
      return gt("Failed");
    case "error":
      return gt("Error");
  }
}

export function formatSpeedDescription(gt: ReturnType<typeof useGT>): string {
  return gt(
    "Speed uses only model generation time on the main thread. It excludes local tool runs, approval waits, context compaction and retries.",
  );
}

export function formatTtftDescription(gt: ReturnType<typeof useGT>): string {
  return gt(
    "TTFT measures time from dispatch to the first substantive response. It can overlap model generation.",
  );
}

export function formatOtherTimeDescription(gt: ReturnType<typeof useGT>): string {
  return gt("Other time can include context compaction, retries and gaps in timing data.");
}

export function formatScopeDescription(
  header: TelemetryHeaderModel,
  gt: ReturnType<typeof useGT>,
): string {
  switch (header.scopeKind) {
    case "loaded_window":
      return gt("Loaded history ({loaded} of {total} turns)", {
        loaded: header.loadedTurnCount,
        total: header.totalTurnCount,
      });
    case "fork_branch":
      return gt("Current fork branch only");
    case "fork_loaded_window":
      return gt("Current fork branch ({loaded} of {total} turns loaded)", {
        loaded: header.loadedTurnCount,
        total: header.totalTurnCount,
      });
    case "full_thread":
      return gt("Full session history");
  }
}

export function isJumpTargetActionable(target: TelemetryJumpTarget | null): boolean {
  return target !== null && !target.unloaded;
}
