import type { EnvironmentId } from "@coop-code/contracts";
import { useGT } from "gt-react";
import {
  AlertCircleIcon,
  ArrowLeftIcon,
  ArrowUpRightIcon,
  CheckCircle2Icon,
  CheckIcon,
  ClockIcon,
  CopyIcon,
} from "lucide-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { useTurnItemDetail, type TurnItemDetailSource } from "~/state/queries";
import { formatCompactTokenCount } from "../composerTelemetry.logic";
import type {
  TelemetryDialogTurnItem,
  TelemetryJumpTarget,
} from "../composerTelemetryDialog.logic";
import { formatCompactDuration, isJumpTargetActionable, UNAVAILABLE_DASH } from "./telemetryFormat";
import {
  buildTelemetryStepDetail,
  resolveFetchableStepItem,
  stepItemDetailRevision,
  type TelemetrySelectedStep,
  type TelemetryStepDetailView,
} from "./telemetryStepDetail.logic";
import {
  TELEMETRY_BORDER_CLASS,
  TELEMETRY_SURFACE_CLASS,
  TELEMETRY_TEXT_CLASS,
  TELEMETRY_TOOL_BUCKET_CATEGORY,
} from "./telemetryTokens";

interface TelemetryStepDetailDrawerProps {
  readonly step: TelemetrySelectedStep;
  readonly turnItems?: ReadonlyArray<TelemetryDialogTurnItem> | undefined;
  readonly environmentId?: EnvironmentId | null | undefined;
  readonly turnItemDetailSource?: TurnItemDetailSource | undefined;
  readonly onClose: () => void;
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
}

function CopyTextButton({
  text,
  copied,
  onCopy,
}: {
  readonly text: string;
  readonly copied: boolean;
  readonly onCopy: (text: string) => void;
}) {
  const gt = useGT();
  return (
    <button
      type="button"
      onClick={() => onCopy(text)}
      className="inline-flex cursor-pointer items-center gap-1 rounded-md px-1.5 py-0.5 text-2xs text-text-muted transition-colors hover:bg-track hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
    >
      {copied ? (
        <CheckIcon className={cn("size-3", TELEMETRY_TEXT_CLASS.healthy)} aria-hidden="true" />
      ) : (
        <CopyIcon className="size-3" aria-hidden="true" />
      )}
      <span>{copied ? gt("Copied") : gt("Copy")}</span>
    </button>
  );
}

function StepDetailSections({
  detail,
  loadingDetail,
  detailError,
  copiedKey,
  onCopy,
}: {
  readonly detail: TelemetryStepDetailView;
  readonly loadingDetail: boolean;
  readonly detailError: boolean;
  readonly copiedKey: string | null;
  readonly onCopy: (key: string, text: string) => void;
}) {
  const gt = useGT();
  const inputCopyText =
    detail.command ??
    detail.argsText ??
    (detail.args ? detail.args.map(([k, v]) => `${k}: ${v}`).join("\n") : null);

  return (
    <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-6 py-4 max-sm:px-4">
      {detail.command || detail.args || detail.argsText ? (
        <section className="space-y-1.5">
          <div className="flex items-center justify-between gap-2">
            <h4 className="text-xs font-medium text-text-primary">
              {detail.command ? gt("Command") : gt("Input")}
            </h4>
            {inputCopyText ? (
              <CopyTextButton
                text={inputCopyText}
                copied={copiedKey === "input"}
                onCopy={(value) => onCopy("input", value)}
              />
            ) : null}
          </div>
          {detail.command ? (
            <pre className="max-h-40 overflow-y-auto rounded-lg border border-hairline bg-subcard p-3 font-mono text-xs whitespace-pre-wrap break-all wrap-anywhere text-text-primary select-text">
              {detail.command}
            </pre>
          ) : detail.args ? (
            <dl className="max-h-48 divide-y divide-hairline overflow-y-auto rounded-lg border border-hairline bg-subcard text-xs select-text">
              {detail.args.map(([key, value]) => (
                <div
                  key={key}
                  className="grid grid-cols-1 gap-1 px-3 py-2 sm:grid-cols-4 sm:gap-2 sm:py-1.5"
                >
                  <dt className="min-w-0 break-all wrap-anywhere font-mono text-2xs text-text-muted sm:truncate">
                    {key}
                  </dt>
                  <dd className="min-w-0 font-mono text-2xs whitespace-pre-wrap break-all wrap-anywhere text-text-primary sm:col-span-3">
                    {value}
                  </dd>
                </div>
              ))}
            </dl>
          ) : (
            <pre className="max-h-48 overflow-y-auto rounded-lg border border-hairline bg-subcard p-3 font-mono text-xs whitespace-pre-wrap break-words wrap-anywhere text-text-primary select-text">
              {detail.argsText}
            </pre>
          )}
        </section>
      ) : null}

      {detail.changedFiles.length > 0 ? (
        <section className="space-y-1.5">
          <h4 className="text-xs font-medium text-text-primary">{gt("Changed files")}</h4>
          <ul className="divide-y divide-hairline rounded-lg border border-hairline bg-subcard px-3 py-1 font-mono text-2xs text-text-primary select-text">
            {detail.changedFiles.map((file) => (
              <li key={file.path} className="min-w-0 break-all wrap-anywhere py-1 sm:truncate">
                {file.path}
              </li>
            ))}
          </ul>
        </section>
      ) : null}

      {detail.diffText ? (
        <section className="space-y-1.5">
          <div className="flex items-center justify-between gap-2">
            <h4 className="text-xs font-medium text-text-primary">{gt("Diff")}</h4>
            <CopyTextButton
              text={detail.diffText}
              copied={copiedKey === "diff"}
              onCopy={(value) => onCopy("diff", value)}
            />
          </div>
          <pre className="max-h-64 overflow-y-auto rounded-lg border border-hairline bg-subcard p-3 font-mono text-xs whitespace-pre-wrap break-words wrap-anywhere text-text-primary select-text">
            {detail.diffText}
          </pre>
        </section>
      ) : null}

      <section className="space-y-1.5">
        <div className="flex items-center justify-between gap-2">
          <h4 className="text-xs font-medium text-text-primary">{gt("Output")}</h4>
          {detail.outputText ? (
            <CopyTextButton
              text={detail.outputText}
              copied={copiedKey === "output"}
              onCopy={(value) => onCopy("output", value)}
            />
          ) : null}
        </div>
        {loadingDetail ? (
          <div className="rounded-lg border border-hairline bg-subcard px-3 py-4 text-xs text-text-muted">
            {gt("Loading full output...")}
          </div>
        ) : detailError ? (
          <div className="rounded-lg border border-telemetry-status-error-border bg-telemetry-status-error-surface px-3 py-3 text-xs text-telemetry-status-error">
            {gt("Could not load full output")}
          </div>
        ) : detail.outputText ? (
          <pre className="max-h-72 overflow-y-auto rounded-lg border border-hairline bg-subcard p-3 font-mono text-xs whitespace-pre-wrap break-words wrap-anywhere text-text-primary select-text">
            {detail.outputText}
          </pre>
        ) : (
          <p className="rounded-lg border border-hairline bg-subcard px-3 py-3 text-xs text-text-muted">
            {detail.needsDetailFetch ? gt("Output omitted") : gt("No output recorded")}
          </p>
        )}
      </section>
    </div>
  );
}

export function TelemetryStepDetailDrawer({
  step,
  turnItems,
  environmentId,
  turnItemDetailSource,
  onClose,
  onJumpToTarget,
}: TelemetryStepDetailDrawerProps) {
  const gt = useGT();
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const wireItem = turnItems?.find((entry) => entry.id === step.itemId) ?? null;
  const fetchableItem = environmentId ? resolveFetchableStepItem(wireItem) : null;
  const needsFetch = fetchableItem !== null;
  const detailQuery = useTurnItemDetail(
    fetchableItem && environmentId
      ? {
          environmentId,
          threadId: fetchableItem.threadId,
          itemId: fetchableItem.id,
          revision: stepItemDetailRevision(fetchableItem),
        }
      : null,
    turnItemDetailSource,
  );
  const resolvedItem =
    wireItem && detailQuery.data?.item?.type === wireItem.type ? detailQuery.data.item : wireItem;
  const detail = buildTelemetryStepDetail(resolvedItem, step);
  const loadingDetail = Boolean(needsFetch && resolvedItem === wireItem && detailQuery.isPending);
  const detailError = Boolean(needsFetch && resolvedItem === wireItem && detailQuery.error);

  const bucketToken = TELEMETRY_TOOL_BUCKET_CATEGORY[step.bucketId];
  const canJump = onJumpToTarget !== undefined && isJumpTargetActionable(step.jumpTarget);
  const statusTone = detail.failed
    ? "error"
    : detail.status === "running" || detail.status === "pending" || detail.status === "waiting"
      ? "warning"
      : "healthy";
  const StatusIcon =
    statusTone === "error"
      ? AlertCircleIcon
      : statusTone === "warning"
        ? ClockIcon
        : CheckCircle2Icon;

  const handleCopy = (key: string, text: string) => {
    void navigator.clipboard
      ?.writeText(text)
      .then(() => {
        setCopiedKey(key);
      })
      .catch(() => {});
  };

  return (
    <div
      data-slot="telemetry-step-detail-drawer"
      className="motion-safe:animate-surface-in absolute inset-0 z-20 flex flex-col bg-canvas"
    >
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-hairline px-5 py-3 max-sm:px-4">
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <button
            type="button"
            onClick={onClose}
            className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-md px-2 py-1 text-xs font-medium text-text-secondary transition-colors hover:bg-track hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
          >
            <ArrowLeftIcon className="size-3.5" aria-hidden="true" />
            <span>{gt("Back")}</span>
          </button>
          <span className="shrink-0 font-mono text-xs text-text-faint tabular-nums">
            {`#${step.stepOrdinal}`}
          </span>
          <span
            className={cn(
              "inline-flex min-w-0 items-center gap-1 truncate rounded-full border px-2 py-0.5 text-2xs font-medium",
              TELEMETRY_SURFACE_CLASS[bucketToken],
              TELEMETRY_TEXT_CLASS[bucketToken],
              TELEMETRY_BORDER_CLASS[bucketToken],
            )}
          >
            <span className="truncate">{step.toolName}</span>
          </span>
          <StatusIcon
            className={cn("size-3.5 shrink-0", TELEMETRY_TEXT_CLASS[statusTone])}
            aria-hidden="true"
          />
        </div>
        {canJump ? (
          <button
            type="button"
            onClick={() => onJumpToTarget(step.jumpTarget)}
            className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-md border border-hairline px-2 py-1 text-2xs font-medium text-text-secondary transition-colors hover:bg-track hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
          >
            <span>{gt("Locate in chat")}</span>
            <ArrowUpRightIcon className="size-3" aria-hidden="true" />
          </button>
        ) : null}
      </div>

      <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 border-b border-hairline bg-telemetry-tile px-6 py-2 max-sm:px-4 text-2xs tabular-nums text-text-muted">
        {step.turnOrdinal !== null ? (
          <span>{gt("Turn {turn}", { turn: step.turnOrdinal })}</span>
        ) : null}
        <span>{formatCompactDuration(detail.durationMs)}</span>
        <span>
          {detail.estimatedTokens > 0
            ? `${detail.omitted ? "\u2265~" : "~"}${formatCompactTokenCount(detail.estimatedTokens)}`
            : UNAVAILABLE_DASH}
        </span>
        {detail.exitCode !== null && detail.exitCode !== 0 ? (
          <span
            className={cn(
              "rounded-full px-1.5 py-0.5 font-medium",
              TELEMETRY_SURFACE_CLASS.error,
              TELEMETRY_TEXT_CLASS.error,
            )}
          >
            {gt("exit {code}", { code: detail.exitCode })}
          </span>
        ) : null}
      </div>

      <StepDetailSections
        detail={detail}
        loadingDetail={loadingDetail}
        detailError={detailError}
        copiedKey={copiedKey}
        onCopy={handleCopy}
      />
    </div>
  );
}
