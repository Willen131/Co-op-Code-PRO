import type { EnvironmentId, ProviderInstanceId } from "@coop-code/contracts";
import { useGT, useMessages } from "gt-react";
import {
  BotIcon,
  CircleAlertIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  FilePenLineIcon,
  FileSearchIcon,
  RepeatIcon,
  TerminalIcon,
} from "lucide-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../../ui/tooltip";
import { formatCompactTokenCount } from "../composerTelemetry.logic";
import type {
  ComposerTelemetryDialogModel,
  TelemetryChangedFileRow,
  TelemetryJumpTarget,
  ToolDistributionBucket,
} from "../composerTelemetryDialog.logic";
import { TelemetrySkillsCompactionSection } from "./TelemetrySkillsCompactionSection";
import { formatCompactDuration, isJumpTargetActionable, UNAVAILABLE_DASH } from "./telemetryFormat";
import type { TelemetrySelectedStep } from "./telemetryStepDetail.logic";
import {
  TELEMETRY_SURFACE_CLASS,
  TELEMETRY_TEXT_CLASS,
  TELEMETRY_TOOL_BUCKET_CATEGORY,
} from "./telemetryTokens";

interface TelemetryToolsTabProps {
  readonly viewModel: ComposerTelemetryDialogModel;
  readonly now: number;
  readonly environmentId?: EnvironmentId | null | undefined;
  readonly providerInstanceId?: ProviderInstanceId | null | undefined;
  readonly cwd?: string | null | undefined;
  readonly onInspectStep?: ((step: TelemetrySelectedStep) => void) | undefined;
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
  readonly onOpenChangedFile?: ((file: TelemetryChangedFileRow) => void) | undefined;
  readonly onOpenSkillManager?: ((skillKey?: string) => void) | undefined;
}

function bucketMeta(id: ToolDistributionBucket["id"], gt: ReturnType<typeof useGT>) {
  switch (id) {
    case "file_read_search":
      return { label: gt("File read & search"), Icon: FileSearchIcon };
    case "terminal_commands":
      return { label: gt("Terminal commands"), Icon: TerminalIcon };
    case "code_edits_writes":
      return { label: gt("Code edits & writes"), Icon: FilePenLineIcon };
    case "subagents_mcp":
      return { label: gt("Subagents & MCP"), Icon: BotIcon };
  }
}

function CompactNumber({ value, prefix = "" }: { value: number; prefix?: string }) {
  const short = prefix + formatCompactTokenCount(value);
  if (value < 1000) return short;
  return (
    <Tooltip>
      <TooltipTrigger render={<span />}>{short}</TooltipTrigger>
      <TooltipPopup>{prefix + value.toLocaleString()}</TooltipPopup>
    </Tooltip>
  );
}

function LineStats({
  additions,
  deletions,
}: Pick<TelemetryChangedFileRow, "additions" | "deletions">) {
  if (additions === null || deletions === null) return null;
  return (
    <span className="inline-flex shrink-0 gap-2">
      <span className="text-telemetry-status-healthy">
        <CompactNumber value={additions} prefix="+" />
      </span>
      <span className="text-telemetry-status-error">
        <CompactNumber value={deletions} prefix="-" />
      </span>
    </span>
  );
}

function BucketCallsList({
  bucket,
  onInspectStep,
  onJumpToTarget,
}: {
  readonly bucket: ToolDistributionBucket;
  readonly onInspectStep?: ((step: TelemetrySelectedStep) => void) | undefined;
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();

  return (
    <div className="space-y-1.5 border-t border-hairline bg-subcard/40 px-3 py-2">
      {bucket.omittedCount > 0 ? (
        <p className="text-2xs text-text-muted">
          {gt(
            "{count, plural, one {{count} call had omitted output; token estimates reflect loaded text only.} other {{count} calls had omitted output; token estimates reflect loaded text only.}}",
            { count: bucket.omittedCount },
          )}
        </p>
      ) : null}
      {bucket.calls.length > 0 ? (
        <ul className="divide-y divide-hairline">
          {bucket.calls.map((call) => {
            const canInspect = onInspectStep !== undefined;
            const canJump = onJumpToTarget !== undefined && isJumpTargetActionable(call.jumpTarget);
            const canClick = canInspect || canJump;
            const handleCallClick = () => {
              if (onInspectStep) {
                onInspectStep({
                  itemId: call.itemId,
                  stepOrdinal: call.stepOrdinal,
                  turnOrdinal: call.turnOrdinal,
                  bucketId: bucket.id,
                  toolName: call.toolName,
                  label: call.label || call.toolName,
                  durationMs: call.durationMs,
                  estimatedTokens: call.estimatedTokens,
                  failed: call.failed,
                  exitCode: call.exitCode,
                  omitted: call.omitted,
                  jumpTarget: call.jumpTarget,
                });
                return;
              }
              if (canJump) onJumpToTarget(call.jumpTarget);
            };
            const rowBody = (
              <span className="flex w-full items-center gap-2 text-2xs tabular-nums">
                <span className="w-8 shrink-0 text-text-faint">{`#${call.stepOrdinal}`}</span>
                <span
                  className={cn(
                    "shrink-0 font-medium",
                    call.failed ? "text-telemetry-status-error" : "text-text-primary",
                  )}
                >
                  {call.toolName}
                </span>
                <span className="min-w-0 flex-1 truncate text-text-muted">
                  {call.label || UNAVAILABLE_DASH}
                </span>
                {call.loopStreak !== null && call.loopStreak > 1 ? (
                  <span className="shrink-0 rounded-full bg-telemetry-status-warning-surface px-1.5 py-0.5 font-medium text-telemetry-status-warning">
                    {gt("Suspected loop")}
                  </span>
                ) : null}
                {call.exitCode !== null && call.exitCode !== 0 ? (
                  <span className="shrink-0 text-telemetry-status-error">
                    {gt("exit {code}", { code: call.exitCode })}
                  </span>
                ) : null}
                <span className="shrink-0 text-text-secondary">
                  {formatCompactDuration(call.durationMs, messages)}
                </span>
                <span className="w-14 shrink-0 text-right text-text-muted">
                  {call.estimatedTokens > 0 ? (
                    <CompactNumber
                      value={call.estimatedTokens}
                      prefix={call.omitted ? "\u2265~" : "~"}
                    />
                  ) : (
                    UNAVAILABLE_DASH
                  )}
                </span>
              </span>
            );
            return (
              <li key={call.itemId} className="py-1">
                {canClick ? (
                  <button
                    type="button"
                    onClick={handleCallClick}
                    className="flex w-full cursor-pointer items-center rounded-sm px-1 py-0.5 text-left transition-colors hover:bg-track/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                  >
                    {rowBody}
                  </button>
                ) : (
                  <div className="px-1 py-0.5">{rowBody}</div>
                )}
              </li>
            );
          })}
        </ul>
      ) : bucket.topObjects.length > 0 ? (
        <ul className="divide-y divide-hairline">
          {bucket.topObjects.map((obj) => (
            <li
              key={`${obj.label}-${obj.count}-${obj.estimatedTokens}-${obj.exitCode ?? ""}`}
              className="flex items-center gap-2 py-1 text-2xs tabular-nums"
            >
              <span
                className={cn(
                  "min-w-0 flex-1 truncate",
                  obj.failedCount > 0 ? "text-telemetry-status-error" : "text-text-secondary",
                )}
              >
                {obj.label}
              </span>
              <span className="shrink-0 text-text-muted">
                <CompactNumber value={obj.count} prefix="×" />
              </span>
              <span className="shrink-0 text-text-secondary">
                {formatCompactDuration(obj.durationMs, messages)}
              </span>
              <span className="w-14 shrink-0 text-right text-text-muted">
                {obj.estimatedTokens > 0 ? (
                  <CompactNumber value={obj.estimatedTokens} prefix="~" />
                ) : (
                  UNAVAILABLE_DASH
                )}
              </span>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

export function TelemetryToolsTab({
  viewModel,
  now,
  environmentId,
  providerInstanceId,
  cwd,
  onInspectStep,
  onJumpToTarget,
  onOpenChangedFile,
  onOpenSkillManager,
}: TelemetryToolsTabProps) {
  const gt = useGT();
  const [expandedBucketId, setExpandedBucketId] = useState<ToolDistributionBucket["id"] | null>(
    null,
  );
  const [filesExpanded, setFilesExpanded] = useState(false);

  const activeBuckets = viewModel.toolDistribution.filter((bucket) => bucket.count > 0);
  const { changedFiles, changedFilesSummary } = viewModel;
  const totalFiles = changedFilesSummary?.totalFiles ?? changedFiles.totalFiles;

  return (
    <div data-slot="telemetry-tools-tab" className="divide-y divide-hairline">
      <section data-slot="telemetry-tool-categories" className="space-y-1.5 py-4 first:pt-1">
        <h3 className="text-xs font-medium text-text-primary">{gt("Tool categories")}</h3>
        {activeBuckets.length === 0 ? (
          <p className="text-xs text-text-muted">{gt("No tool calls recorded")}</p>
        ) : (
          <div className="divide-y divide-hairline border-y border-hairline">
            {activeBuckets.map((bucket) => {
              const { label, Icon } = bucketMeta(bucket.id, gt);
              const cat = TELEMETRY_TOOL_BUCKET_CATEGORY[bucket.id];
              const isOpen = expandedBucketId === bucket.id;
              const hasDetails =
                bucket.calls.length > 0 || bucket.topObjects.length > 0 || bucket.omittedCount > 0;
              return (
                <div key={bucket.id}>
                  <button
                    type="button"
                    aria-expanded={isOpen}
                    disabled={!hasDetails}
                    onClick={() =>
                      setExpandedBucketId((prev) => (prev === bucket.id ? null : bucket.id))
                    }
                    className={cn(
                      "relative isolate flex h-9 w-full items-center gap-2 px-2 text-left text-xs tabular-nums transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60",
                      hasDetails ? "cursor-pointer hover:bg-track/40" : "cursor-default",
                    )}
                  >
                    <span
                      aria-hidden="true"
                      className={cn(
                        "pointer-events-none absolute inset-y-0 left-0 -z-10 rounded-md",
                        TELEMETRY_SURFACE_CLASS[cat],
                      )}
                      style={{ width: `${bucket.maxRatioPercent}%` }}
                    />
                    <Icon
                      className={cn("size-3.5 shrink-0", TELEMETRY_TEXT_CLASS[cat])}
                      aria-hidden="true"
                    />
                    <span className="min-w-0 flex-1 truncate font-medium text-text-primary">
                      {label}
                    </span>
                    {bucket.suspectedLoopCount > 0 ? (
                      <Tooltip>
                        <TooltipTrigger
                          render={
                            <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-telemetry-status-warning-surface px-1.5 py-0.5 text-2xs font-medium text-telemetry-status-warning" />
                          }
                        >
                          <RepeatIcon className="size-3" aria-hidden="true" />
                          {gt("Loop ×{count}", {
                            count: formatCompactTokenCount(bucket.suspectedLoopCount),
                          })}
                        </TooltipTrigger>
                        <TooltipPopup>
                          {gt("Suspected loop")} ×{bucket.suspectedLoopCount.toLocaleString()}
                        </TooltipPopup>
                      </Tooltip>
                    ) : null}
                    {bucket.failedCount > 0 ? (
                      <Tooltip>
                        <TooltipTrigger
                          render={
                            <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-telemetry-status-error-surface px-1.5 py-0.5 text-2xs font-medium text-telemetry-status-error" />
                          }
                        >
                          <CircleAlertIcon className="size-3" aria-hidden="true" />
                          <span className="sr-only">{gt("Failed")}</span>
                          {formatCompactTokenCount(bucket.failedCount)}
                        </TooltipTrigger>
                        <TooltipPopup>
                          {gt("{count} failed", { count: bucket.failedCount.toLocaleString() })}
                        </TooltipPopup>
                      </Tooltip>
                    ) : null}
                    <span className="w-12 shrink-0 text-right text-text-secondary">
                      <CompactNumber value={bucket.count} />
                    </span>
                    <span className="w-16 shrink-0 text-right text-text-muted">
                      {bucket.estimatedTokens > 0 ? (
                        <CompactNumber value={bucket.estimatedTokens} prefix="~" />
                      ) : (
                        UNAVAILABLE_DASH
                      )}
                    </span>
                    {isOpen ? (
                      <ChevronDownIcon
                        className="size-3.5 shrink-0 text-text-muted"
                        aria-hidden="true"
                      />
                    ) : (
                      <ChevronRightIcon
                        className="size-3.5 shrink-0 text-text-muted"
                        aria-hidden="true"
                      />
                    )}
                  </button>
                  {isOpen ? (
                    <BucketCallsList
                      bucket={bucket}
                      onInspectStep={onInspectStep}
                      onJumpToTarget={onJumpToTarget}
                    />
                  ) : null}
                </div>
              );
            })}
          </div>
        )}
      </section>

      {totalFiles > 0 ? (
        <section data-slot="telemetry-changed-files" className="py-4">
          <button
            type="button"
            aria-expanded={filesExpanded}
            onClick={() => setFilesExpanded((prev) => !prev)}
            className="flex w-full cursor-pointer items-center justify-between gap-2 py-0.5 text-left text-xs tabular-nums transition-colors hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
          >
            <Tooltip>
              <TooltipTrigger render={<span className="font-medium text-text-primary" />}>
                {gt("{count, plural, one {{short} changed file} other {{short} changed files}}", {
                  count: totalFiles,
                  short: formatCompactTokenCount(totalFiles),
                })}
              </TooltipTrigger>
              <TooltipPopup>{totalFiles.toLocaleString()}</TooltipPopup>
            </Tooltip>
            <span className="flex items-center gap-2">
              {changedFilesSummary?.hasLineStats ? (
                <span className="inline-flex items-center gap-1">
                  {changedFilesSummary.isPartial ? (
                    <Tooltip>
                      <TooltipTrigger
                        render={<span className="text-2xs text-text-muted">~</span>}
                      />
                      <TooltipPopup>{gt("Partial line stats")}</TooltipPopup>
                    </Tooltip>
                  ) : null}
                  <LineStats
                    additions={changedFilesSummary.additions}
                    deletions={changedFilesSummary.deletions}
                  />
                </span>
              ) : null}
              {filesExpanded ? (
                <ChevronDownIcon className="size-3.5 text-text-muted" aria-hidden="true" />
              ) : (
                <ChevronRightIcon className="size-3.5 text-text-muted" aria-hidden="true" />
              )}
            </span>
          </button>
          {filesExpanded ? (
            <ul className="mt-2 divide-y divide-hairline border-t border-hairline">
              {changedFiles.files.map((file) => (
                <li key={file.path} className="py-1.5">
                  <button
                    type="button"
                    disabled={onOpenChangedFile === undefined}
                    onClick={() => onOpenChangedFile?.(file)}
                    className={cn(
                      "flex w-full items-center justify-between gap-3 rounded-sm px-1 py-0.5 text-left text-xs tabular-nums transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60",
                      onOpenChangedFile !== undefined
                        ? "cursor-pointer hover:bg-track/50"
                        : "cursor-default",
                    )}
                  >
                    <span className="min-w-0 flex-1 truncate font-mono text-2xs text-text-primary">
                      {file.path}
                    </span>
                    <span className="shrink-0 text-2xs text-text-muted">
                      <CompactNumber value={file.editCount} prefix="×" />
                    </span>
                    <LineStats additions={file.additions} deletions={file.deletions} />
                  </button>
                </li>
              ))}
            </ul>
          ) : null}
        </section>
      ) : null}

      <TelemetrySkillsCompactionSection
        viewModel={viewModel}
        now={now}
        environmentId={environmentId}
        providerInstanceId={providerInstanceId}
        cwd={cwd}
        onJumpToTarget={onJumpToTarget}
        onOpenSkillManager={onOpenSkillManager}
      />
    </div>
  );
}
