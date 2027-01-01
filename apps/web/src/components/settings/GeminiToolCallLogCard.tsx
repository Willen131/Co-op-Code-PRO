import type { GeminiMcpToolCallLogEntry } from "@coop-code/contracts";
import { T, useGT } from "gt-react";
import { Trash2Icon } from "lucide-react";

import { cn } from "../../lib/utils";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { RefreshIcon } from "../ui/refresh-icon";
import { formatBytes, formatDuration } from "./geminiDesktopSettings.logic";
import { SettingsSection } from "./settingsLayout";

type LogOutcome = GeminiMcpToolCallLogEntry["outcome"];

const OUTCOME_STYLES: Readonly<
  Record<LogOutcome, { readonly variant: "success" | "warning" | "error"; readonly dot: string }>
> = {
  ok: { variant: "success", dot: "bg-emerald-accent" },
  denied: { variant: "warning", dot: "bg-warning" },
  invalid: { variant: "warning", dot: "bg-warning" },
  error: { variant: "error", dot: "bg-destructive" },
};

const logTimeFormatter = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
});

function formatLogTime(timestampMs: number): string {
  if (!Number.isFinite(timestampMs) || timestampMs <= 0) return "--:--:--";
  return logTimeFormatter.format(new Date(timestampMs));
}

function formatSafeSummary(summary: string): string {
  return summary.replace(/[\r\n\t\u0000-\u001f\u007f]+/gu, " ").trim();
}

interface GeminiToolCallLogCardProps {
  readonly logs: readonly GeminiMcpToolCallLogEntry[];
  readonly busy: boolean;
  readonly onRefresh: () => void;
  readonly onClear: () => void;
}

export function GeminiToolCallLogCard({
  logs,
  busy,
  onRefresh,
  onClear,
}: GeminiToolCallLogCardProps) {
  const gt = useGT();
  const outcomeLabels: Readonly<Record<LogOutcome, string>> = {
    ok: gt("OK", { $context: "tool call log outcome" }),
    denied: gt("Denied", { $context: "tool call log outcome" }),
    invalid: gt("Invalid", { $context: "tool call log outcome" }),
    error: gt("Error", { $context: "tool call log outcome" }),
  };

  const modes: Readonly<Record<string, string>> = {
    list: gt("List files"),
    search: gt("Search files"),
    read: gt("Read file"),
  };

  return (
    <SettingsSection
      id="gemini-logs"
      title={gt("Gemini tool call logs")}
      titleAction={
        <Badge variant="secondary" size="sm">
          <span className="tabular-nums">{logs.length}</span>
        </Badge>
      }
      headerAction={
        <div className="flex flex-wrap items-center gap-2">
          <Button size="sm-pill" variant="outline" disabled={busy} onClick={onRefresh}>
            <RefreshIcon refreshing={busy} />
            <T>Refresh</T>
          </Button>
          <Button
            size="sm-pill"
            variant="outline"
            disabled={busy || logs.length === 0}
            onClick={onClear}
          >
            <Trash2Icon aria-hidden />
            <T>Clear logs</T>
          </Button>
        </div>
      }
    >
      {logs.length === 0 ? (
        <p className="px-4 py-3 text-sm text-muted-foreground sm:px-5">
          <T>No Gemini tool calls recorded yet.</T>
        </p>
      ) : (
        <ul role="list" className="divide-y divide-hairline">
          {logs.map((entry) => {
            const outcomeStyle = OUTCOME_STYLES[entry.outcome];
            const summary = formatSafeSummary(entry.summary);
            const safeSummary = /^thread_[a-f0-9]{24}$/iu.test(summary)
              ? summary
              : Object.hasOwn(modes, summary)
                ? modes[summary]
                : undefined;
            const isoTime =
              Number.isFinite(entry.timestampMs) && entry.timestampMs > 0
                ? new Date(entry.timestampMs).toISOString()
                : undefined;

            return (
              <li key={entry.id} className="min-w-0 space-y-1 px-4 py-2.5 sm:px-5">
                <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
                  <div className="flex min-w-0 flex-1 basis-40 items-center gap-2">
                    <time
                      {...(isoTime ? { dateTime: isoTime } : {})}
                      className="shrink-0 text-xs tabular-nums text-text-muted"
                    >
                      {formatLogTime(entry.timestampMs)}
                    </time>
                    <code className="min-w-0 truncate font-mono text-xs font-medium text-text-primary">
                      {entry.toolName}
                    </code>
                  </div>
                  <div className="ms-auto flex shrink-0 flex-wrap items-center gap-1.5">
                    <Badge variant={outcomeStyle.variant} size="sm">
                      <span
                        className={cn("size-1.5 shrink-0 rounded-full", outcomeStyle.dot)}
                        aria-hidden
                      />
                      <span>{outcomeLabels[entry.outcome]}</span>
                    </Badge>
                    <span className="text-xs tabular-nums text-text-muted">
                      {formatDuration(entry.durationMs)}
                    </span>
                    <span className="text-xs text-text-faint" aria-hidden>
                      ·
                    </span>
                    <span className="text-xs tabular-nums text-text-muted">
                      {formatBytes(entry.responseBytes)}
                    </span>
                    {entry.truncated ? (
                      <Badge variant="secondary" size="sm">
                        <T>Truncated</T>
                      </Badge>
                    ) : null}
                  </div>
                </div>
                {safeSummary ? (
                  <p className="min-w-0 truncate text-xs text-text-muted">{safeSummary}</p>
                ) : null}
              </li>
            );
          })}
        </ul>
      )}
    </SettingsSection>
  );
}
