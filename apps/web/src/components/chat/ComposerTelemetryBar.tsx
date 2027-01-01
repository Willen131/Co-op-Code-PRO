import type {
  EnvironmentId,
  OrchestrationV2Subagent,
  ProviderInstanceId,
  ServerProvider,
  ServerProviderSkill,
  ThreadId,
  UsageLimitSourceSnapshots,
} from "@coop-code/contracts";
import { useGT, useMessages } from "gt-react";
import { DatabaseIcon, GaugeIcon } from "lucide-react";
import { memo, useState } from "react";

import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import type { TurnItemDetailSource } from "~/state/queries";
import {
  deriveComposerTelemetry,
  formatCompactTokenCount,
  type ComposerTelemetryInput,
} from "./composerTelemetry.logic";
import { ComposerTelemetryDialog } from "./ComposerTelemetryDialog";
import type {
  ComposerTelemetryDialogLogicInput,
  TelemetryChangedFileRow,
  TelemetryDialogContextWindow,
  TelemetryDialogTurnItem,
  TelemetryJumpTarget,
} from "./composerTelemetryDialog.logic";
import { formatSpeedDescription, formatTtftDescription } from "./telemetry/telemetryFormat";
import { describeThreadContextBudget } from "./threadDetailsContext.logic";

const RING_RADIUS = 5.5;
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;

export interface ComposerTelemetryBarProps extends Omit<
  ComposerTelemetryInput,
  "contextWindow" | "turnItems"
> {
  readonly environmentId?: EnvironmentId | null | undefined;
  readonly turnItemDetailSource?: TurnItemDetailSource | undefined;
  readonly turnItems?: ReadonlyArray<TelemetryDialogTurnItem> | undefined;
  readonly checkpoints?: ComposerTelemetryDialogLogicInput["checkpoints"];
  readonly historyIncomplete?: boolean | undefined;
  readonly isForkThread?: boolean | undefined;
  readonly awaitingApproval?: boolean | undefined;
  readonly loadedSubagentTokensByThreadId?: ReadonlyMap<string, number> | undefined;
  readonly contextWindow?: TelemetryDialogContextWindow | null | undefined;
  readonly subagents?: ReadonlyArray<OrchestrationV2Subagent> | undefined;
  readonly activeProviderInstanceId?: ProviderInstanceId | null | undefined;
  readonly cwd?: string | null | undefined;
  readonly repositoryRoot?: string | null | undefined;
  readonly providers?: ReadonlyArray<ServerProvider> | undefined;
  readonly usageLimitSources?: UsageLimitSourceSnapshots | undefined;
  readonly activeModelLabel?: string | null | undefined;
  readonly skills?: ReadonlyArray<ServerProviderSkill> | undefined;
  readonly modelMaxContextTokens?: number | null | undefined;
  readonly presetMaxContextTokens?: number | null | undefined;
  readonly onSelectThread?:
    | ((threadId: ThreadId, environmentId?: EnvironmentId) => void)
    | undefined;
  readonly onOpenChangedFile?: ((file: TelemetryChangedFileRow) => void) | undefined;
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
  readonly onOpenSkillManager?: ((skillKey?: string) => void) | undefined;
}

export const ComposerTelemetryBar = memo(function ComposerTelemetryBar(
  props: ComposerTelemetryBarProps,
) {
  const gt = useGT();
  const approximate = props.contextWindow?.estimated ? "≈" : "";
  const messages = useMessages();
  const [dialogOpenedAt, setDialogOpenedAt] = useState<number | null>(null);

  const model = deriveComposerTelemetry({
    runs: props.runs,
    telemetry: props.telemetry,
    providerTurns: props.providerTurns,
    turnItems: props.turnItems,
    liveTokenUsage: props.liveTokenUsage,
    isSubagentThread: props.isSubagentThread,
    contextWindow: props.contextWindow,
    postCompactionPending: props.postCompactionPending,
    modelMaxContextTokens: props.modelMaxContextTokens,
    presetMaxContextTokens: props.presetMaxContextTokens,
  });

  if (!model.visible) {
    return null;
  }

  const hasSpeedSegment = model.showTurnSteps || model.tokensPerSecondLabel !== null;
  const hasUsageSegment = model.totalTokensLabel !== null || model.cacheHitRateLabel !== null;
  const tooltipTtftMs = model.latestTtftMs ?? model.averageTtftMs;
  const hasTooltipDetails =
    model.totalInputTokens > 0 ||
    model.totalCachedInputTokens > 0 ||
    model.totalCacheCreationTokens > 0 ||
    model.totalOutputTokens > 0 ||
    model.outputDurationSecondsLabel !== null ||
    tooltipTtftMs !== null ||
    model.contextUsage !== null ||
    model.contextUsedOnlyTokens !== null ||
    model.postCompactionPending !== null;

  const turnStepsLabel = model.showTurnSteps
    ? gt(
        "{turnCount, plural, one {{turnCount} turn} other {{turnCount} turns}} {stepCount, plural, one {{stepCount} step} other {{stepCount} steps}}",
        { turnCount: model.turnCount, stepCount: model.stepCount },
      )
    : null;
  const cacheLabel =
    model.cacheHitRateLabel !== null ? gt("Cache {rate}", { rate: model.cacheHitRateLabel }) : null;

  const ringDashOffset =
    model.contextUsage !== null ? RING_CIRCUMFERENCE * (1 - model.contextUsage.ratio) : 0;

  const contextLabelClassName =
    model.contextUsage?.tone === "critical"
      ? "font-semibold text-error"
      : model.contextUsage?.tone === "warning"
        ? "font-medium text-warning"
        : undefined;

  const segments = (
    <>
      {hasSpeedSegment ? (
        <span className="inline-flex items-center gap-1">
          <GaugeIcon className="size-3 shrink-0 opacity-75" aria-hidden="true" />
          {turnStepsLabel !== null ? <span>{turnStepsLabel}</span> : null}
          {turnStepsLabel !== null && model.tokensPerSecondLabel !== null ? (
            <span aria-hidden="true">·</span>
          ) : null}
          {model.tokensPerSecondLabel !== null ? (
            <span>{`${model.tokensPerSecondLabel} tok/s`}</span>
          ) : null}
        </span>
      ) : null}
      {hasUsageSegment ? (
        <span className="inline-flex items-center gap-1">
          <DatabaseIcon className="size-3 shrink-0 opacity-75" aria-hidden="true" />
          {model.totalTokensLabel !== null ? <span>{`${model.totalTokensLabel} tok`}</span> : null}
          {model.totalTokensLabel !== null && cacheLabel !== null ? (
            <span aria-hidden="true">·</span>
          ) : null}
          {cacheLabel !== null ? <span>{cacheLabel}</span> : null}
        </span>
      ) : null}
      {model.contextUsage !== null ? (
        <span className="inline-flex items-center gap-1">
          <svg aria-hidden="true" viewBox="0 0 16 16" className="size-3.5 shrink-0">
            <circle
              cx={8}
              cy={8}
              r={RING_RADIUS}
              fill="none"
              stroke="var(--bg-track)"
              strokeWidth={2}
            />
            {model.contextUsage.ratio > 0 ? (
              <circle
                cx={8}
                cy={8}
                r={RING_RADIUS}
                fill="none"
                stroke={model.contextUsage.fillColor}
                strokeWidth={2}
                strokeLinecap="round"
                strokeDasharray={RING_CIRCUMFERENCE}
                strokeDashoffset={ringDashOffset}
                transform="rotate(-90 8 8)"
              />
            ) : null}
          </svg>
          <span className={contextLabelClassName}>
            {approximate}
            {model.contextUsage.label}
          </span>
        </span>
      ) : model.contextUsedOnlyLabel !== null ? (
        <span className="inline-flex items-center gap-1">
          {gt("Context {count}", { count: approximate + model.contextUsedOnlyLabel })}
        </span>
      ) : model.postCompactionPending !== null ? (
        <span className="inline-flex items-center gap-1">
          <svg aria-hidden="true" viewBox="0 0 16 16" className="size-3.5 shrink-0">
            <circle
              cx={8}
              cy={8}
              r={RING_RADIUS}
              fill="none"
              stroke="var(--bg-track)"
              strokeWidth={2}
            />
          </svg>
          <span>{gt("Compacted")}</span>
        </span>
      ) : null}
      {model.compactionCount > 0 ? (
        <span className="inline-flex items-center rounded-md bg-warning/15 px-1.5 py-0.5 font-medium text-warning">
          {gt("Compacted {count}x", { count: model.compactionCount })}
        </span>
      ) : null}
    </>
  );

  const triggerClassName =
    "-mx-1 inline-flex max-w-full cursor-pointer flex-wrap items-center gap-x-3 gap-y-0.5 rounded-md px-1 py-0.5 text-left text-2xs leading-4 text-text-muted tabular-nums transition-colors duration-150 hover:text-foreground/80 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60 motion-reduce:transition-none";

  const openDialog = () => setDialogOpenedAt(Date.now());
  const contextUsageDescription =
    model.contextUsage !== null
      ? describeThreadContextBudget(
          model.contextUsage.budget,
          model.contextUsage.usedTokens,
          formatCompactTokenCount,
          messages,
        )
      : null;
  const pendingContextDescription =
    model.postCompactionPending !== null
      ? describeThreadContextBudget(
          model.postCompactionPending.budget,
          null,
          formatCompactTokenCount,
          messages,
        )
      : null;

  return (
    <div
      data-slot="composer-telemetry-bar"
      aria-label={gt("Session telemetry")}
      className="mt-1.5 flex w-full items-center px-3 select-none"
    >
      {hasTooltipDetails ? (
        <Tooltip>
          <TooltipTrigger
            render={
              <button
                type="button"
                aria-haspopup="dialog"
                onClick={openDialog}
                className={triggerClassName}
              />
            }
          >
            {segments}
          </TooltipTrigger>
          <TooltipPopup side="top">
            <div className="grid grid-cols-[auto_auto] gap-x-4 gap-y-1 py-0.5 text-2xs tabular-nums">
              {model.totalInputTokens > 0 ? (
                <>
                  <span className="text-text-muted">{gt("Input tokens")}</span>
                  <span className="text-right font-medium">
                    {model.totalInputTokens.toLocaleString()}
                  </span>
                </>
              ) : null}
              {model.totalCachedInputTokens > 0 ? (
                <>
                  <span className="text-text-muted">{gt("Cached input")}</span>
                  <span className="text-right font-medium">
                    {model.cacheHitRateLabel !== null
                      ? `${model.totalCachedInputTokens.toLocaleString()} (${model.cacheHitRateLabel})`
                      : model.totalCachedInputTokens.toLocaleString()}
                  </span>
                </>
              ) : null}
              {model.totalCacheCreationTokens > 0 ? (
                <>
                  <span className="text-text-muted">{gt("Cache write")}</span>
                  <span className="text-right font-medium">
                    {model.totalCacheCreationTokens.toLocaleString()}
                  </span>
                </>
              ) : null}
              {model.totalOutputTokens > 0 ? (
                <>
                  <span className="text-text-muted">{gt("Output tokens")}</span>
                  <span className="text-right font-medium">
                    {model.totalOutputTokens.toLocaleString()}
                  </span>
                </>
              ) : null}
              {model.outputDurationSecondsLabel !== null ? (
                <>
                  <span className="text-text-muted">{gt("Model generation time")}</span>
                  <span className="text-right font-medium">{model.outputDurationSecondsLabel}</span>
                </>
              ) : null}
              {tooltipTtftMs !== null ? (
                <>
                  <span className="text-text-muted">TTFT</span>
                  <span className="text-right font-medium">
                    {tooltipTtftMs < 1_000
                      ? `${Math.round(tooltipTtftMs)}ms`
                      : `${(tooltipTtftMs / 1_000).toFixed(1)}s`}
                  </span>
                </>
              ) : null}
              {model.contextUsage !== null ? (
                <>
                  <span className="text-text-muted">{gt("Context window")}</span>
                  <span className="text-right font-medium">
                    {approximate}
                    {contextUsageDescription?.summaryTooltip ??
                      `${formatCompactTokenCount(model.contextUsage.usedTokens)} / ${formatCompactTokenCount(model.contextUsage.budgetTokens)} (${model.contextUsage.label})`}
                  </span>
                </>
              ) : model.contextUsedOnlyTokens !== null ? (
                <>
                  <span className="text-text-muted">{gt("Context window")}</span>
                  <span className="flex flex-col items-end gap-0.5 text-right font-medium">
                    <span>
                      {approximate}
                      {model.contextUsedOnlyTokens.toLocaleString()}
                    </span>
                    <span className="font-normal text-text-muted">
                      {gt("Context window size unavailable")}
                    </span>
                  </span>
                </>
              ) : model.postCompactionPending !== null ? (
                <>
                  <span className="text-text-muted">{gt("Context window")}</span>
                  <span className="flex flex-col items-end gap-0.5 text-right font-medium">
                    <span>{gt("Context usage updates after the next reply.")}</span>
                    {pendingContextDescription?.pendingLimitCaption != null ? (
                      <span className="font-normal text-text-muted">
                        {pendingContextDescription.pendingLimitCaption}
                      </span>
                    ) : null}
                    {model.postCompactionPending.beforeTokenCount !== null ? (
                      <span className="font-normal text-text-muted">
                        {gt("Before {before}", {
                          before: formatCompactTokenCount(
                            model.postCompactionPending.beforeTokenCount,
                          ),
                        })}
                      </span>
                    ) : null}
                  </span>
                </>
              ) : null}
              {model.outputDurationSecondsLabel !== null ? (
                <span className="col-span-2 text-text-muted">{formatSpeedDescription(gt)}</span>
              ) : null}
              {tooltipTtftMs !== null ? (
                <span className="col-span-2 text-text-muted">{formatTtftDescription(gt)}</span>
              ) : null}
            </div>
          </TooltipPopup>
        </Tooltip>
      ) : (
        <button
          type="button"
          aria-haspopup="dialog"
          onClick={openDialog}
          className={triggerClassName}
        >
          {segments}
        </button>
      )}
      {dialogOpenedAt !== null ? (
        <ComposerTelemetryDialog
          environmentId={props.environmentId}
          turnItemDetailSource={props.turnItemDetailSource}
          runs={props.runs}
          checkpoints={props.checkpoints}
          historyIncomplete={props.historyIncomplete}
          isForkThread={props.isForkThread}
          awaitingApproval={props.awaitingApproval}
          loadedSubagentTokensByThreadId={props.loadedSubagentTokensByThreadId}
          open
          onOpenChange={(nextOpen) => {
            if (!nextOpen) setDialogOpenedAt(null);
          }}
          telemetry={props.telemetry}
          providerTurns={props.providerTurns}
          liveTokenUsage={props.liveTokenUsage}
          model={model}
          isSubagentThread={props.isSubagentThread}
          contextWindow={props.contextWindow}
          postCompactionPending={props.postCompactionPending}
          modelMaxContextTokens={props.modelMaxContextTokens}
          presetMaxContextTokens={props.presetMaxContextTokens}
          turnItems={props.turnItems}
          subagents={props.subagents}
          activeProviderInstanceId={props.activeProviderInstanceId}
          providerInstanceId={props.activeProviderInstanceId}
          cwd={props.cwd}
          repositoryRoot={props.repositoryRoot}
          providers={props.providers}
          usageLimitSources={props.usageLimitSources}
          activeModelLabel={props.activeModelLabel}
          skills={props.skills}
          onSelectThread={props.onSelectThread}
          onOpenChangedFile={props.onOpenChangedFile}
          onJumpToTarget={props.onJumpToTarget}
          onOpenSkillManager={props.onOpenSkillManager}
          now={dialogOpenedAt}
        />
      ) : null}
    </div>
  );
});
