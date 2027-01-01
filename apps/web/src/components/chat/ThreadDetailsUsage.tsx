import { scopedThreadKey } from "@coop-code/client-runtime/environment";
import type {
  ThreadStructure,
  ThreadStructureVisibleTurnItem,
} from "@coop-code/client-runtime/state/shell";
import {
  contextConnectors,
  deriveContextOutputGroups,
  describeThreadContextBudget,
  resolveThreadContextBudget,
  resolveThreadPresetMaxContextTokens,
  type ContextOutputFile,
  type ContextOutputGroups,
} from "./threadDetailsContext.logic";
import { BookOpenIcon, ChevronRightIcon, FileTextIcon, PlugIcon } from "lucide-react";
import type {
  AutoCompactThresholdSource,
  EnvironmentId,
  ProviderInstanceId,
  ScopedThreadRef,
  ServerProvider,
  ServerProviderSkill,
  ThreadId,
  UsageLimitSourceSnapshots,
} from "@coop-code/contracts";
import type {
  ContextWindowSnapshot,
  PostCompactionPendingContext,
} from "@coop-code/client-runtime/state/context-window";
import { useGT, useMessages } from "gt-react";
import { createContext, useContext, useMemo, useState } from "react";

import { Tooltip, TooltipTrigger, TooltipPopup } from "../ui/tooltip";
import { useRightPanelStore } from "../../rightPanelStore";
import { formatCompactTokenCount } from "./composerTelemetry.logic";
import { computeContextUsagePill, ContextUsageMiniPill } from "./ContextUsageMiniPill";
import { InspectorSection } from "./InspectorSection";
import { ThreadDetailsControl } from "./ThreadDetailsControl";

export interface ThreadDetailsUsageInput {
  readonly providerInstanceId: ProviderInstanceId | null;
  readonly providers: readonly ServerProvider[];
  readonly sources: UsageLimitSourceSnapshots;
  readonly contextWindow: ContextWindowSnapshot | null;
  readonly postCompactionPending?: PostCompactionPendingContext | null | undefined;
  readonly environmentId?: EnvironmentId | undefined;
  readonly threadId?: ThreadId | undefined;
  readonly projection?: ThreadStructure | null | undefined;
  readonly turnItems?: ReadonlyArray<ThreadStructureVisibleTurnItem> | undefined;
  readonly modelConfig?:
    | {
        readonly maxContextTokens?: number | undefined;
        readonly autoCompactThreshold?: number | undefined;
        readonly autoCompactThresholdSource?: AutoCompactThresholdSource | null | undefined;
      }
    | null
    | undefined;
  readonly skills?: ReadonlyArray<ServerProviderSkill> | undefined;
  readonly threadTags?: ReadonlyArray<string> | undefined;
  readonly presetMaxContextTokens?: number | null | undefined;
  readonly onCompactContext?: (() => void) | undefined;
  readonly compactDisabled?: boolean | undefined;
  readonly threadRef?: ScopedThreadRef | null | undefined;
  readonly workspaceRoot?: string | undefined;
  readonly gitCwd?: string | null | undefined;
  readonly repositoryRoot?: string | null | undefined;
  readonly onOpenFile?: ((path: string) => void) | undefined;
}

export const ContextSkillLaunch = createContext<(() => void) | null>(null);

const DEFAULT_OUTPUT_LIMIT = 8;

function OutputFileRow({
  file,
  onOpen,
}: {
  readonly file: ContextOutputFile;
  readonly onOpen: (file: ContextOutputFile) => void;
}) {
  const gt = useGT();
  const additions = file.additions;
  const deletions = file.deletions;
  const hasLineCounts =
    (additions !== null && additions > 0) || (deletions !== null && deletions > 0);
  const tooltipContent = (
    <div className="flex flex-col gap-0.5">
      <span>{file.displayPath}</span>
      {file.relativePath === null && file.fullPath !== file.displayPath ? (
        <span className="text-2xs text-text-muted">{file.fullPath}</span>
      ) : null}
    </div>
  );

  if (file.deleted) {
    return (
      <Tooltip>
        <TooltipTrigger
          render={
            <div className="flex h-8 w-full min-w-0 items-center gap-2 rounded-lg px-2.5 text-left text-xs text-muted-foreground opacity-75" />
          }
        >
          <FileTextIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
          <span className="flex min-w-0 flex-1 items-baseline gap-1.5 overflow-hidden">
            <span className="truncate line-through">{file.name}</span>
            {file.directoryLabel ? (
              <span className="truncate text-2xs font-normal text-text-muted">
                {file.directoryLabel}
              </span>
            ) : null}
          </span>
          <span className="shrink-0 rounded bg-muted px-1.5 py-0.5 text-2xs font-medium text-muted-foreground">
            {gt("Deleted")}
          </span>
        </TooltipTrigger>
        <TooltipPopup>{tooltipContent}</TooltipPopup>
      </Tooltip>
    );
  }

  return (
    <Tooltip>
      <TooltipTrigger render={<ThreadDetailsControl type="button" onClick={() => onOpen(file)} />}>
        <FileTextIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
        <span className="flex min-w-0 flex-1 items-baseline gap-1.5 overflow-hidden">
          <span className="truncate">{file.name}</span>
          {file.directoryLabel ? (
            <span className="truncate text-2xs font-normal text-text-muted">
              {file.directoryLabel}
            </span>
          ) : null}
        </span>
        {hasLineCounts ? (
          <span className="flex shrink-0 items-center gap-1 font-mono text-2xs tabular-nums">
            {additions !== null && additions > 0 ? (
              <span className="text-diff-addition-foreground">{`+${additions}`}</span>
            ) : null}
            {deletions !== null && deletions > 0 ? (
              <span className="text-diff-deletion-foreground">{`-${deletions}`}</span>
            ) : null}
          </span>
        ) : null}
      </TooltipTrigger>
      <TooltipPopup>{tooltipContent}</TooltipPopup>
    </Tooltip>
  );
}

/** The thread's context window breakdown and session output file list. */
export function ThreadDetailsContext({
  usage,
  details,
}: {
  readonly usage: ContextWindowSnapshot | null;
  readonly details?: ThreadDetailsUsageInput;
}) {
  const gt = useGT();
  const messages = useMessages();
  const launchSkills = useContext(ContextSkillLaunch);
  const d = details;

  const pendingCompaction = usage === null ? (d?.postCompactionPending ?? null) : null;
  const modelMaxTokens =
    usage?.maxTokens ?? pendingCompaction?.maxTokens ?? d?.modelConfig?.maxContextTokens ?? 0;
  const used = usage?.usedTokens;
  const approximate = usage?.estimated ? "≈" : "";
  const rawCompactAt =
    usage != null
      ? usage.compactsAutomatically === false
        ? null
        : (usage.autoCompactThreshold ?? d?.modelConfig?.autoCompactThreshold ?? null)
      : pendingCompaction != null
        ? pendingCompaction.compactsAutomatically === false
          ? null
          : (pendingCompaction.autoCompactThreshold ?? d?.modelConfig?.autoCompactThreshold ?? null)
        : (d?.modelConfig?.autoCompactThreshold ?? null);
  const rawCompactSource =
    usage?.autoCompactThreshold != null
      ? usage.autoCompactThresholdSource
      : pendingCompaction?.autoCompactThreshold != null
        ? pendingCompaction.autoCompactThresholdSource
        : d?.modelConfig?.autoCompactThreshold != null
          ? (d.modelConfig.autoCompactThresholdSource ?? ("override" as const))
          : null;
  const presetMaxContextTokens =
    d?.presetMaxContextTokens ?? resolveThreadPresetMaxContextTokens(d?.threadTags);
  const budget = resolveThreadContextBudget({
    usedTokens: used,
    modelMaxTokens,
    presetMaxContextTokens,
    autoCompactThreshold: rawCompactAt,
    autoCompactThresholdSource: rawCompactAt !== null ? rawCompactSource : null,
  });
  const compactBudget = budget.compactBudgetTokens;
  const pill = computeContextUsagePill(used, compactBudget);
  const description = describeThreadContextBudget(budget, used, formatCompactTokenCount, messages);
  const captionText =
    used == null && pendingCompaction != null
      ? description.pendingLimitCaption
      : description.caption;
  const rows =
    used == null
      ? []
      : [
          {
            id: "used" as const,
            label: gt("Used"),
            tokens: used,
            color: pill.fillColor,
            percentLabel: compactBudget > 0 ? `${budget.usedPercent}%` : "–",
          },
          ...(compactBudget > 0
            ? [
                {
                  id: "available" as const,
                  label: description.availableLabel,
                  tokens: budget.space.available,
                  color: "var(--bg-track)",
                  percentLabel: `${budget.availablePercent}%`,
                },
              ]
            : []),
        ];
  const lastTurnUsage = [
    { label: gt("Input"), tokens: usage?.lastInputTokens },
    { label: gt("Cached input"), tokens: usage?.lastCachedInputTokens },
    { label: gt("Output"), tokens: usage?.lastOutputTokens },
    { label: gt("Reasoning"), tokens: usage?.lastReasoningOutputTokens },
  ].filter((row) => row.tokens != null);
  const activeCwd = d?.gitCwd ?? d?.workspaceRoot ?? null;
  // oxlint-disable-next-line coop/no-manual-memo -- Keep file indexing tied to quiet projection arrays as the context usage changes.
  const outputGroups = useMemo(
    () =>
      deriveContextOutputGroups({
        checkpointScopes: d?.projection?.checkpointScopes,
        checkpoints: d?.projection?.checkpoints,
        runs: d?.projection?.runs,
        turnItems: d?.turnItems,
        messages: d?.projection?.messages,
        workspaceRoot: activeCwd,
        repositoryRoot: d?.repositoryRoot,
      }),
    [
      d?.projection?.checkpointScopes,
      d?.projection?.checkpoints,
      d?.projection?.runs,
      d?.turnItems,
      d?.projection?.messages,
      activeCwd,
      d?.repositoryRoot,
    ],
  );
  // oxlint-disable-next-line coop/no-manual-memo -- Connector history is independent of live usage changes.
  const connectors = useMemo(() => contextConnectors(d?.turnItems), [d?.turnItems]);

  const openOutputFile = (file: ContextOutputFile) => {
    if (file.deleted) return;
    const targetPath = file.relativePath ?? file.fullPath;
    if (d?.threadRef) {
      useRightPanelStore.getState().openFile(d.threadRef, targetPath);
    } else {
      d?.onOpenFile?.(targetPath);
    }
  };

  return (
    <>
      <InspectorSection
        id="context"
        headingId="thread-details-context-heading"
        title={gt("Context")}
        data-thread-details-context=""
        collapsedSummary={
          used == null && pendingCompaction != null ? (
            <Tooltip>
              <TooltipTrigger render={<span className="inline-flex shrink-0 items-center gap-2" />}>
                <span className="text-xs text-text-muted">{gt("Compacted")}</span>
              </TooltipTrigger>
              <TooltipPopup side="top">
                <div className="flex flex-col gap-0.5 text-2xs tabular-nums">
                  <span>{gt("Context usage updates after the next reply.")}</span>
                  {description.pendingLimitCaption !== null ? (
                    <span className="text-text-muted">{description.pendingLimitCaption}</span>
                  ) : null}
                </div>
              </TooltipPopup>
            </Tooltip>
          ) : (
            <ContextUsageMiniPill
              usedTokens={used}
              maxTokens={budget.compactBudgetTokens}
              {...(description.summaryTooltip !== null
                ? { tooltipLabel: description.summaryTooltip }
                : used != null && !compactBudget
                  ? {
                      tooltipLabel: `${approximate}${formatCompactTokenCount(used)} · ${gt("Context window size unavailable")}`,
                    }
                  : {})}
            />
          )
        }
      >
        <div className="flex flex-col gap-2.5 px-1 pt-0.5 text-xs">
          <div className="flex items-baseline justify-between">
            <span className="text-sm font-semibold tabular-nums text-text-primary">
              {used != null && approximate}
              {used == null
                ? pendingCompaction != null
                  ? gt("Compacted")
                  : "–"
                : !compactBudget
                  ? formatCompactTokenCount(used)
                  : gt("{percent}% used", { percent: budget.usedPercent })}
            </span>
            <span className="text-xs tabular-nums text-text-muted">
              {used != null && approximate}
              {!compactBudget
                ? used == null
                  ? pendingCompaction != null
                    ? gt("Compacted")
                    : "–"
                  : gt("Used")
                : `${used == null ? (pendingCompaction != null ? gt("Compacted") : "–") : formatCompactTokenCount(used)} / ${formatCompactTokenCount(compactBudget)}`}
            </span>
          </div>
          <div aria-hidden className="h-1.5 w-full overflow-hidden rounded-full bg-track">
            {used != null && pill.hasRatio && pill.ratio > 0 ? (
              <div
                className="h-full rounded-full"
                style={{
                  width: `${Math.min(100, Math.max(0, pill.ratio * 100)).toFixed(1)}%`,
                  backgroundColor: pill.fillColor,
                }}
              />
            ) : null}
          </div>
          {used == null && pendingCompaction != null ? (
            <span className="text-2xs text-text-muted">
              {gt("Context usage updates after the next reply.")}
            </span>
          ) : !compactBudget && (used != null || d?.modelConfig != null) ? (
            <span className="text-2xs text-text-muted">
              <span>{gt("Context window size unavailable")}</span>
              <span className="block">{gt("You can set the limit in model settings.")}</span>
            </span>
          ) : null}
          <div className="mt-0.5 flex flex-col gap-0.5">
            {rows.map((row) => (
              <div
                key={row.id}
                aria-label={gt("{label}: {count} tokens ({percent})", {
                  label: row.label,
                  count: row.tokens,
                  percent: row.percentLabel,
                })}
                className="flex min-h-6 items-center justify-between gap-2"
              >
                <div className="flex min-w-0 items-center gap-2">
                  <span
                    className={
                      row.id === "available"
                        ? "size-2 shrink-0 rounded-full ring-1 ring-inset ring-border/50"
                        : "size-2 shrink-0 rounded-full"
                    }
                    style={{ backgroundColor: row.color }}
                  />
                  <span className="truncate text-text-muted">{row.label}</span>
                </div>
                <div className="flex shrink-0 items-center gap-3 tabular-nums">
                  <span className="text-text-muted">
                    {approximate}
                    {formatCompactTokenCount(row.tokens)}
                  </span>
                  <span className="w-11 text-right font-medium text-text-primary">
                    {row.percentLabel}
                  </span>
                </div>
              </div>
            ))}
          </div>
          {description.overshootNotice !== null ? (
            <span className="text-2xs font-medium text-warning">{description.overshootNotice}</span>
          ) : null}
          {captionText !== null ? (
            description.tooltip !== null ? (
              <Tooltip>
                <TooltipTrigger
                  render={
                    <span
                      tabIndex={0}
                      className="inline-flex w-fit cursor-help text-2xs tabular-nums text-muted-foreground underline decoration-dotted underline-offset-3 focus-visible:outline-none"
                    />
                  }
                >
                  {captionText}
                </TooltipTrigger>
                <TooltipPopup side="top">
                  <div className="max-w-64 text-2xs leading-relaxed">{description.tooltip}</div>
                </TooltipPopup>
              </Tooltip>
            ) : (
              <span className="text-2xs tabular-nums text-muted-foreground">{captionText}</span>
            )
          ) : null}
          {lastTurnUsage.length > 0 ? (
            <div className="grid gap-1 border-t border-hairline pt-2">
              <span className="font-medium text-text-primary">{gt("Last turn")}</span>
              <dl className="grid grid-cols-2 gap-x-3 gap-y-0.5 text-text-muted">
                {lastTurnUsage.map(({ label, tokens }) => (
                  <div key={label} className="flex min-w-0 justify-between gap-1">
                    <dt className="truncate">{label}</dt>
                    <dd className="shrink-0 tabular-nums">
                      {formatCompactTokenCount(tokens ?? 0)}
                    </dd>
                  </div>
                ))}
              </dl>
            </div>
          ) : null}
          <div className="flex flex-wrap items-center justify-between gap-2">
            {launchSkills && (
              <button
                type="button"
                className="inline-flex cursor-pointer items-center gap-1.5 rounded-full px-2 py-1 text-start text-text-secondary transition-colors hover:bg-track hover:text-text-primary disabled:opacity-50"
                onClick={launchSkills}
              >
                <BookOpenIcon aria-hidden className="size-3.5 text-text-muted" />
                {gt("Skills")}
              </button>
            )}
            <button
              type="button"
              disabled={!d?.onCompactContext || Boolean(d?.compactDisabled)}
              onClick={() => d?.onCompactContext?.()}
              className="cursor-pointer rounded-full bg-track px-2.5 py-1 text-xs font-medium text-text-primary transition-colors hover:bg-track-hover active:scale-98 disabled:opacity-40"
            >
              {gt("Compact thread")}
            </button>
          </div>
        </div>
      </InspectorSection>
      {connectors.length > 0 && (
        <InspectorSection
          id="connectors"
          headingId="thread-details-connectors-heading"
          title={gt("Connectors")}
          data-thread-details-connectors=""
          collapsedSummary={
            <span className="text-xs text-muted-foreground">
              {gt("{count} connected", { count: connectors.length })}
            </span>
          }
        >
          <ul
            aria-label={gt("Connectors used in this thread")}
            className="max-h-40 overflow-y-auto px-1"
          >
            {connectors.map((source) => (
              <li key={source.key} className="flex min-h-8 items-center gap-2 text-sm">
                <PlugIcon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
                <span className="min-w-0 wrap-anywhere">{source.name}</span>
              </li>
            ))}
          </ul>
        </InspectorSection>
      )}
      {outputGroups.totalCount > 0 ? (
        <ThreadOutputFiles
          key={
            d?.threadRef
              ? scopedThreadKey(d.threadRef)
              : JSON.stringify([d?.environmentId, d?.threadId ?? d?.projection?.thread.id])
          }
          outputGroups={outputGroups}
          openOutputFile={openOutputFile}
        />
      ) : null}
    </>
  );
}

function ThreadOutputFiles({
  outputGroups,
  openOutputFile,
}: {
  readonly outputGroups: ContextOutputGroups;
  readonly openOutputFile: (file: ContextOutputFile) => void;
}) {
  const gt = useGT();
  const [showAllChanged, setShowAllChanged] = useState(false);
  const [showAllReferenced, setShowAllReferenced] = useState(false);
  return (
    <InspectorSection
      id="outputs"
      headingId="thread-details-outputs-heading"
      title={gt("Output")}
      data-thread-details-outputs=""
      collapsedSummary={
        <span className="text-xs text-muted-foreground tabular-nums">
          {outputGroups.changed.length > 0
            ? gt("{count} modified", { count: outputGroups.changed.length })
            : gt("{count} files", { count: outputGroups.totalCount })}
        </span>
      }
    >
      <div className="flex flex-col gap-1">
        {outputGroups.changed.length > 0 ? (
          <div className="flex flex-col gap-0.5">
            <div
              className={
                showAllChanged
                  ? "flex max-h-64 flex-col gap-0.5 overflow-y-auto"
                  : "flex flex-col gap-0.5"
              }
            >
              {(showAllChanged
                ? outputGroups.changed
                : outputGroups.changed.slice(0, DEFAULT_OUTPUT_LIMIT)
              ).map((file) => (
                <OutputFileRow key={file.key} file={file} onOpen={openOutputFile} />
              ))}
            </div>
            {outputGroups.changed.length > DEFAULT_OUTPUT_LIMIT ? (
              <ThreadDetailsControl
                type="button"
                tone="muted"
                aria-expanded={showAllChanged}
                onClick={() => setShowAllChanged((prev) => !prev)}
              >
                {showAllChanged
                  ? gt("Show less")
                  : gt("Show all ({count})", { count: outputGroups.changed.length })}
              </ThreadDetailsControl>
            ) : null}
            {outputGroups.hasTruncatedCheckpoints ? (
              <span className="px-2.5 pt-0.5 text-2xs text-text-muted">
                {gt("Large checkpoints list only the first files.")}
              </span>
            ) : null}
          </div>
        ) : null}
        {outputGroups.referenced.length > 0 ? (
          outputGroups.changed.length > 0 ? (
            <details className="group/ref mt-0.5 border-t border-hairline pt-1.5">
              <summary className="flex cursor-pointer list-none items-center justify-between gap-2 rounded-lg px-2 py-1 text-xs font-medium text-muted-foreground select-none hover:bg-track hover:text-text-primary [&::-webkit-details-marker]:hidden">
                <span className="flex items-center gap-1.5">
                  <ChevronRightIcon
                    aria-hidden
                    className="size-3.5 shrink-0 transition-transform duration-150 group-open/ref:rotate-90"
                  />
                  <span>{gt("Referenced")}</span>
                </span>
                <span className="text-2xs tabular-nums">{outputGroups.referenced.length}</span>
              </summary>
              <div className="mt-1 flex max-h-64 flex-col gap-0.5 overflow-y-auto">
                {outputGroups.referenced.map((file) => (
                  <OutputFileRow key={file.key} file={file} onOpen={openOutputFile} />
                ))}
              </div>
            </details>
          ) : (
            <div className="flex flex-col gap-0.5">
              <div
                className={
                  showAllReferenced
                    ? "flex max-h-64 flex-col gap-0.5 overflow-y-auto"
                    : "flex flex-col gap-0.5"
                }
              >
                {(showAllReferenced
                  ? outputGroups.referenced
                  : outputGroups.referenced.slice(0, DEFAULT_OUTPUT_LIMIT)
                ).map((file) => (
                  <OutputFileRow key={file.key} file={file} onOpen={openOutputFile} />
                ))}
              </div>
              {outputGroups.referenced.length > DEFAULT_OUTPUT_LIMIT ? (
                <ThreadDetailsControl
                  type="button"
                  tone="muted"
                  aria-expanded={showAllReferenced}
                  onClick={() => setShowAllReferenced((prev) => !prev)}
                >
                  {showAllReferenced
                    ? gt("Show less")
                    : gt("Show all ({count})", { count: outputGroups.referenced.length })}
                </ThreadDetailsControl>
              ) : null}
            </div>
          )
        ) : null}
      </div>
    </InspectorSection>
  );
}
