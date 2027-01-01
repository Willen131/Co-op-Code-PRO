import type { TerminalActivity } from "@coop-code/contracts";
import { msg } from "gt-react";
import { m, type MessageResolver } from "../../i18n/messages";
import type { ThreadTerminalActivitySummary } from "../../state/terminalSessions";

export interface TerminalActivityPresentation {
  readonly activity: TerminalActivity;
  readonly label: string;
  readonly colorClass: string;
  readonly dotClass: string;
  readonly pulse: boolean;
}

export function terminalActivityPresentation(
  activity: TerminalActivity,
  resolve: MessageResolver = m,
): TerminalActivityPresentation {
  switch (activity) {
    case "approval":
      return {
        activity,
        label: resolve(msg("Terminal waiting for approval")),
        colorClass: "text-amber-600 dark:text-amber-300/90",
        dotClass: "bg-amber-500 dark:bg-amber-300/90",
        pulse: false,
      };
    case "authentication":
      return {
        activity,
        label: resolve(msg("Terminal waiting for authentication")),
        colorClass: "text-orange-600 dark:text-orange-300/90",
        dotClass: "bg-orange-500 dark:bg-orange-300/90",
        pulse: false,
      };
    case "input":
      return {
        activity,
        label: resolve(msg("Terminal waiting for input")),
        colorClass: "text-indigo-600 dark:text-indigo-300/90",
        dotClass: "bg-indigo-500 dark:bg-indigo-300/90",
        pulse: false,
      };
    case "failed":
      return {
        activity,
        label: resolve(msg("Terminal command failed")),
        colorClass: "text-red-600 dark:text-red-300/90",
        dotClass: "bg-red-500 dark:bg-red-300/90",
        pulse: false,
      };
    case "completed":
      return {
        activity,
        label: resolve(msg("Terminal command completed")),
        colorClass: "text-emerald-600 dark:text-emerald-300/90",
        dotClass: "bg-emerald-500 dark:bg-emerald-300/90",
        pulse: false,
      };
    case "running":
      return {
        activity,
        label: resolve(msg("Terminal process running")),
        colorClass: "text-teal-600 dark:text-teal-300/90",
        dotClass: "bg-teal-500 dark:bg-teal-300/90",
        pulse: true,
      };
  }
}

export function resolveSidebarTerminalIndicatorState(
  summary: ThreadTerminalActivitySummary,
  fallbackRunningTerminalIds: ReadonlyArray<string>,
): {
  readonly activity: TerminalActivity;
  readonly targetTerminalId: string;
  readonly count: number;
} | null {
  if (summary.primaryActivity !== null && summary.primaryTerminalId !== null) {
    return {
      activity: summary.primaryActivity,
      targetTerminalId: summary.primaryTerminalId,
      count:
        summary.primaryActivity === "running"
          ? Math.max(summary.runningCount, 1)
          : summary.entries.filter((entry) => entry.activity === summary.primaryActivity).length,
    };
  }
  if (!summary.loaded && fallbackRunningTerminalIds.length > 0) {
    return {
      activity: "running",
      targetTerminalId: fallbackRunningTerminalIds[0]!,
      count: fallbackRunningTerminalIds.length,
    };
  }
  return null;
}

export function terminalActivitySummaryLabel(
  activity: TerminalActivity,
  count: number,
  resolve: MessageResolver = m,
  includeOpenAction = false,
): string {
  if (activity === "running") {
    return includeOpenAction
      ? resolve(
          msg(
            "{count, plural, one {{count} terminal process running. Open terminal} other {{count} terminal processes running. Open terminal}}",
            { count },
          ),
        )
      : resolve(
          msg(
            "{count, plural, one {{count} terminal process running} other {{count} terminal processes running}}",
            { count },
          ),
        );
  }
  const base = terminalActivityPresentation(activity, resolve).label;
  return includeOpenAction ? resolve(msg("{status}. Open terminal", { status: base })) : base;
}
