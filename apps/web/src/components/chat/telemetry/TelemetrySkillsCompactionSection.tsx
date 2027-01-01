import type { EnvironmentId, ProviderInstanceId, ProviderSkillDetail } from "@coop-code/contracts";
import * as Cause from "effect/Cause";
import { AsyncResult } from "effect/reactivity";
import { useGT, useMessages } from "gt-react";
import {
  ArrowUpRightIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  ExternalLinkIcon,
  InfoIcon,
} from "lucide-react";
import { useEffect, useState } from "react";

import { cn } from "~/lib/utils";
import { useStableCallback } from "~/hooks/useStableCallback";
import { serverEnvironment } from "~/state/server";
import { useAtomCommand } from "~/state/use-atom-command";
import { Badge } from "../../ui/badge";
import { Button } from "../../ui/button";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../../ui/tooltip";
import { formatCompactTokenCount } from "../composerTelemetry.logic";
import type {
  ComposerTelemetryDialogModel,
  LatestCompactionSummary,
  TelemetryJumpTarget,
  TelemetrySkillRow,
} from "../composerTelemetryDialog.logic";
import { SkillDetailPane, type SkillBundledFileContent } from "../SkillDetailPane";
import { formatEpochRelative, isJumpTargetActionable, UNAVAILABLE_DASH } from "./telemetryFormat";

type SkillStatusFilter = "all" | "triggered" | "enabled" | "disabled";

interface TelemetrySkillsCompactionSectionProps {
  readonly viewModel: ComposerTelemetryDialogModel;
  readonly now: number;
  readonly environmentId?: EnvironmentId | null | undefined;
  readonly providerInstanceId?: ProviderInstanceId | null | undefined;
  readonly cwd?: string | null | undefined;
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
  readonly onOpenSkillManager?: ((skillKey?: string) => void) | undefined;
}

const SKILL_PREVIEW_LIMIT = 6;

function formatRpcError(cause: unknown, fallback: string): string {
  const err = Cause.isCause(cause) ? Cause.squash(cause) : cause;
  return err instanceof Error && err.message ? err.message : fallback;
}

function CompactionComparison({ entry }: { entry: LatestCompactionSummary }) {
  const { beforeTokenCount: before, afterTokenCount: after, savedPercentLabel } = entry;
  if (
    before === null ||
    after === null ||
    !Number.isFinite(before) ||
    !Number.isFinite(after) ||
    before <= 0 ||
    after < 0
  ) {
    return <span className="text-text-muted">{UNAVAILABLE_DASH}</span>;
  }

  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <span
            tabIndex={0}
            className="inline-flex items-center gap-2 rounded-sm text-text-primary focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
          />
        }
      >
        <span aria-hidden="true" className="flex w-16 flex-col gap-1 sm:w-24">
          <span className="h-1.5 rounded-full bg-telemetry-track">
            <span className="block h-full w-full rounded-full bg-telemetry-cat-uncached" />
          </span>
          <span className="h-1.5 rounded-full bg-telemetry-track">
            <span
              className="block h-full rounded-full bg-telemetry-cat-cached"
              style={{ width: `${Math.min(100, (after / before) * 100)}%` }}
            />
          </span>
        </span>
        <span className="whitespace-nowrap">{`${formatCompactTokenCount(before)} → ${formatCompactTokenCount(after)}`}</span>
        {savedPercentLabel ? (
          <span className="rounded-full bg-telemetry-status-healthy-surface px-1.5 py-0.5 text-2xs font-medium text-telemetry-status-healthy">
            {`-${savedPercentLabel}`}
          </span>
        ) : null}
      </TooltipTrigger>
      <TooltipPopup>{`${before.toLocaleString()} → ${after.toLocaleString()}`}</TooltipPopup>
    </Tooltip>
  );
}

function TelemetrySkillInlineDetail({
  row,
  now,
  environmentId,
  providerInstanceId,
  cwd,
  onJumpToTarget,
  onOpenSkillManager,
}: {
  readonly row: TelemetrySkillRow;
  readonly now: number;
  readonly environmentId?: EnvironmentId | null | undefined;
  readonly providerInstanceId?: ProviderInstanceId | null | undefined;
  readonly cwd?: string | null | undefined;
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
  readonly onOpenSkillManager?: ((skillKey?: string) => void) | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();
  const lastUsedRel = formatEpochRelative(row.lastUsedAtMs ?? null, now, messages);
  const [detailState, setDetailState] = useState<{
    readonly key: string;
    readonly detail: ProviderSkillDetail | null;
    readonly error: string | null;
  } | null>(null);

  const readSkillDetailRpc = useAtomCommand(serverEnvironment.readProviderSkillDetail, {
    reportFailure: false,
    reportDefect: false,
  });
  const readSkillDetailStable = useStableCallback(readSkillDetailRpc);
  const readSkillBundledFileRpc = useAtomCommand(serverEnvironment.readProviderSkillBundledFile, {
    reportFailure: false,
    reportDefect: false,
  });

  const canLoadDetail = Boolean(environmentId && providerInstanceId && row.skill.path);
  const activeDetail = detailState?.key === row.key ? detailState : null;
  const detailLoading = Boolean(canLoadDetail && !activeDetail);

  useEffect(() => {
    if (!environmentId || !providerInstanceId || !row.skill.path) return;
    let current = true;
    void readSkillDetailStable({
      environmentId,
      input: {
        instanceId: providerInstanceId,
        ...(cwd ? { cwd } : {}),
        skillPath: row.skill.path,
      },
    }).then((result) => {
      if (!current) return;
      if (AsyncResult.isSuccess(result)) {
        setDetailState({ key: row.key, detail: result.value, error: null });
      } else {
        setDetailState({
          key: row.key,
          detail: null,
          error: formatRpcError(result.cause, ""),
        });
      }
    });
    return () => {
      current = false;
    };
  }, [cwd, environmentId, providerInstanceId, readSkillDetailStable, row.key, row.skill.path]);

  const title = row.skill.displayName ?? row.skill.name;
  const showRawName = Boolean(row.skill.displayName && row.skill.displayName !== row.skill.name);
  const fullDescription =
    activeDetail?.detail?.description ||
    row.skill.description ||
    row.skill.shortDescription ||
    null;
  const firstTriggerTarget = row.firstTriggerTarget;
  const canJump = Boolean(onJumpToTarget && isJumpTargetActionable(firstTriggerTarget));

  const readBundledFile =
    environmentId && providerInstanceId && row.skill.path
      ? (relativePath: string): Promise<SkillBundledFileContent | null> =>
          readSkillBundledFileRpc({
            environmentId,
            input: {
              instanceId: providerInstanceId,
              ...(cwd ? { cwd } : {}),
              skillPath: row.skill.path,
              relativePath,
            },
          }).then((result) => (AsyncResult.isSuccess(result) ? result.value : null))
      : undefined;

  return (
    <div
      data-slot="telemetry-skill-detail"
      className="space-y-2.5 rounded-xl border border-hairline bg-card p-3"
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
          <span className="truncate text-xs font-semibold text-text-primary">{title}</span>
          {showRawName ? (
            <code className="rounded bg-muted px-1.5 py-0.5 font-mono text-2xs text-text-muted">
              {row.skill.name}
            </code>
          ) : null}
          {row.skill.scope ? (
            <Badge size="sm" variant="tag">
              {row.skill.scope}
            </Badge>
          ) : null}
          <Badge size="sm" variant={row.enabled ? "success" : "secondary"}>
            {row.enabled ? gt("Enabled") : gt("Disabled")}
          </Badge>
          {row.count > 0 ? (
            <Badge size="sm" variant="info">
              {`×${formatCompactTokenCount(row.count)}`}
            </Badge>
          ) : null}
          {row.subagentCount > 0 ? (
            <span className="text-2xs tabular-nums text-text-muted">
              {gt("Main {main} · Subagent {subagent}", {
                main: row.mainCount,
                subagent: row.subagentCount,
              })}
            </span>
          ) : null}
          {lastUsedRel ? (
            <span className="text-2xs tabular-nums text-text-faint">{lastUsedRel}</span>
          ) : null}
        </div>
        <div className="flex shrink-0 flex-wrap items-center gap-1.5">
          {canJump && firstTriggerTarget && onJumpToTarget ? (
            <Button
              type="button"
              size="xs"
              variant="outline"
              onClick={() => onJumpToTarget(firstTriggerTarget)}
            >
              <ArrowUpRightIcon aria-hidden="true" />
              <span>{gt("Jump to trigger")}</span>
            </Button>
          ) : null}
          {onOpenSkillManager && row.skill.path ? (
            <Button
              type="button"
              size="xs"
              variant="ghost"
              onClick={() => onOpenSkillManager(row.skill.path)}
            >
              <ExternalLinkIcon aria-hidden="true" />
              <span>{gt("Open skill manager")}</span>
            </Button>
          ) : null}
        </div>
      </div>

      {fullDescription ? (
        <p className="text-xs leading-relaxed text-text-secondary">{fullDescription}</p>
      ) : null}
      {row.skill.path ? (
        <p className="break-all font-mono text-2xs text-text-faint">{row.skill.path}</p>
      ) : null}

      {row.skill.path ? (
        <SkillDetailPane
          key={row.key}
          hideBack
          hideHeader
          skill={{
            name: row.skill.name,
            displayName: row.skill.displayName,
            path: row.skill.path,
            description: row.skill.description,
            shortDescription: row.skill.shortDescription,
            scope: row.skill.scope,
            enabled: row.enabled,
            manageable: false,
            canToggle: false,
          }}
          detail={activeDetail?.detail ?? null}
          errorMessage={
            activeDetail && !activeDetail.detail
              ? activeDetail.error || gt("Skill file preview is unavailable.")
              : null
          }
          loading={detailLoading}
          onReadBundledFile={readBundledFile}
        />
      ) : null}
    </div>
  );
}

export function TelemetrySkillsCompactionSection({
  viewModel,
  now,
  environmentId,
  providerInstanceId,
  cwd,
  onJumpToTarget,
  onOpenSkillManager,
}: TelemetrySkillsCompactionSectionProps) {
  const gt = useGT();
  const messages = useMessages();
  const [showAllSkills, setShowAllSkills] = useState(false);
  const [skillFilter, setSkillFilter] = useState<SkillStatusFilter>("all");
  const [selectedSkillKey, setSelectedSkillKey] = useState<string | null>(null);
  const [expandedSummaryId, setExpandedSummaryId] = useState<string | null>(null);

  const { skillRows, compaction, compactionHistory } = viewModel;
  const totalCount = viewModel.skillsSummary?.totalCount ?? skillRows.length;
  const enabledCount =
    viewModel.skillsSummary?.enabledCount ?? skillRows.filter((row) => row.enabled).length;
  const disabledCount =
    viewModel.skillsSummary?.disabledCount ?? skillRows.filter((row) => !row.enabled).length;
  const triggeredCount =
    viewModel.skillsSummary?.triggeredCount ?? skillRows.filter((row) => row.count > 0).length;

  const filteredSkillRows = skillRows.filter((row) => {
    if (skillFilter === "triggered") return row.count > 0;
    if (skillFilter === "enabled") return row.enabled;
    if (skillFilter === "disabled") return !row.enabled;
    return true;
  });
  const visibleSkills = showAllSkills
    ? filteredSkillRows
    : filteredSkillRows.slice(0, SKILL_PREVIEW_LIMIT);
  const hiddenSkillCount = Math.max(0, filteredSkillRows.length - visibleSkills.length);
  const canShowLess = showAllSkills && filteredSkillRows.length > SKILL_PREVIEW_LIMIT;
  const selectedRow = selectedSkillKey
    ? (visibleSkills.find((row) => row.key === selectedSkillKey) ?? null)
    : null;
  const hasCompactions =
    compaction.totalCount > 0 || compaction.latest !== null || compaction.usage != null;

  const filterOptions: ReadonlyArray<{
    readonly id: SkillStatusFilter;
    readonly label: string;
    readonly count: number;
  }> = [
    { id: "all", label: gt("All"), count: totalCount },
    { id: "triggered", label: gt("Triggered"), count: triggeredCount },
    { id: "enabled", label: gt("Enabled"), count: enabledCount },
    { id: "disabled", label: gt("Disabled"), count: disabledCount },
  ];

  return (
    <>
      <section data-slot="telemetry-skills" className="space-y-2.5 py-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-1.5">
            <h3 className="text-xs font-medium text-text-primary">{gt("Skills")}</h3>
            <span className="text-2xs tabular-nums text-text-muted">
              {gt(
                "{triggered} triggered · {enabled} enabled · {disabled} disabled · {total} total",
                {
                  triggered: triggeredCount,
                  enabled: enabledCount,
                  disabled: disabledCount,
                  total: totalCount,
                },
              )}
            </span>
            <Tooltip>
              <TooltipTrigger
                render={
                  <button
                    type="button"
                    aria-label={gt("About skill counts")}
                    className="inline-flex size-5 items-center justify-center rounded-sm text-text-muted transition-colors hover:bg-track hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                  />
                }
              >
                <InfoIcon className="size-3.5" aria-hidden="true" />
              </TooltipTrigger>
              <TooltipPopup side="top">
                <p className="max-w-72 text-2xs">
                  {gt(
                    "Counts combine skill triggers detected in the main thread and subagents. Skills injected silently by a provider runtime may not appear as tool calls.",
                  )}
                </p>
              </TooltipPopup>
            </Tooltip>
          </div>

          {skillRows.length > 0 ? (
            <div
              className="flex flex-wrap items-center gap-1"
              role="group"
              aria-label={gt("Filter skills")}
            >
              {filterOptions.map((option) => {
                const active = skillFilter === option.id;
                return (
                  <button
                    key={option.id}
                    type="button"
                    aria-pressed={active}
                    onClick={() => setSkillFilter(option.id)}
                    className={cn(
                      "inline-flex cursor-pointer items-center gap-1 rounded-full border px-2 py-0.5 text-2xs tabular-nums transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60",
                      active
                        ? "border-text-primary/40 bg-track text-text-primary font-medium"
                        : "border-hairline bg-transparent text-text-muted hover:bg-track/50 hover:text-text-primary",
                    )}
                  >
                    <span>{option.label}</span>
                    <span className="text-text-faint">{option.count}</span>
                  </button>
                );
              })}
            </div>
          ) : null}
        </div>

        {skillRows.length === 0 ? (
          <p className="text-xs text-text-muted">{gt("No skills configured")}</p>
        ) : visibleSkills.length === 0 ? (
          <p className="text-xs text-text-muted">{gt("No skills match this filter")}</p>
        ) : (
          <div className="flex flex-wrap items-center gap-1.5">
            {visibleSkills.map((row) => {
              const { skill, count, enabled } = row;
              const title = skill.displayName ?? skill.name;
              const isSelected = selectedSkillKey === row.key;
              return (
                <Tooltip key={row.key}>
                  <TooltipTrigger
                    render={
                      <button
                        type="button"
                        aria-pressed={isSelected}
                        onClick={() =>
                          setSelectedSkillKey((prev) => (prev === row.key ? null : row.key))
                        }
                        className={cn(
                          "inline-flex cursor-pointer items-center gap-1 rounded-md border px-2 py-0.5 text-2xs transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60",
                          !enabled
                            ? "border-dashed border-hairline bg-subcard/60 text-text-muted"
                            : count > 0
                              ? "border-telemetry-cat-output-border bg-telemetry-cat-output-surface text-text-primary"
                              : "border-telemetry-cat-blue-border bg-telemetry-tile text-text-secondary",
                          isSelected && "ring-2 ring-ring/60",
                        )}
                      />
                    }
                  >
                    <span className="max-w-44 truncate">{title}</span>
                    {!enabled ? <span className="text-text-faint">{gt("Disabled")}</span> : null}
                    {count > 0 ? (
                      <span className="font-medium tabular-nums text-text-muted">{`×${formatCompactTokenCount(count)}`}</span>
                    ) : null}
                  </TooltipTrigger>
                  <TooltipPopup side="top">
                    <div className="max-w-72 space-y-0.5 text-2xs">
                      <p className="font-medium">
                        {title}
                        {!enabled ? ` (${gt("Disabled")})` : null}
                        {count > 0 ? ` ×${count.toLocaleString()}` : null}
                      </p>
                      {skill.shortDescription || skill.description ? (
                        <p className="text-text-muted">
                          {skill.shortDescription ?? skill.description}
                        </p>
                      ) : null}
                      {row.lastUsedAtMs != null ? (
                        <p className="text-text-faint">
                          {formatEpochRelative(row.lastUsedAtMs, now, messages)}
                        </p>
                      ) : null}
                      {skill.path ? (
                        <p className="break-all font-mono text-text-faint">{skill.path}</p>
                      ) : null}
                    </div>
                  </TooltipPopup>
                </Tooltip>
              );
            })}
            {hiddenSkillCount > 0 ? (
              <button
                type="button"
                aria-expanded={false}
                onClick={() => setShowAllSkills(true)}
                className="cursor-pointer rounded-md border border-hairline px-2 py-0.5 text-2xs font-medium tabular-nums text-text-muted transition-colors hover:bg-track hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
              >
                {`+${hiddenSkillCount}`}
              </button>
            ) : null}
            {canShowLess ? (
              <button
                type="button"
                aria-expanded={true}
                onClick={() => setShowAllSkills(false)}
                className="cursor-pointer rounded-md border border-hairline px-2 py-0.5 text-2xs font-medium text-text-muted transition-colors hover:bg-track hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
              >
                {gt("Show less")}
              </button>
            ) : null}
          </div>
        )}

        {selectedRow ? (
          <TelemetrySkillInlineDetail
            row={selectedRow}
            now={now}
            environmentId={environmentId}
            providerInstanceId={providerInstanceId}
            cwd={cwd}
            onJumpToTarget={onJumpToTarget}
            onOpenSkillManager={onOpenSkillManager}
          />
        ) : null}
      </section>

      <section data-slot="telemetry-compaction" className="space-y-2 py-4">
        <div className="flex items-center justify-between gap-2 text-xs">
          <h3 className="font-medium text-text-primary">{gt("Compactions")}</h3>
          <Tooltip>
            <TooltipTrigger render={<span className="tabular-nums text-text-muted" />}>
              {formatCompactTokenCount(compaction.totalCount)}
            </TooltipTrigger>
            <TooltipPopup>{compaction.totalCount.toLocaleString()}</TooltipPopup>
          </Tooltip>
        </div>

        {!hasCompactions ? (
          <p className="text-xs text-text-muted">{gt("No context compactions yet")}</p>
        ) : (
          <div className="space-y-2">
            {compaction.usage != null ? (
              <div
                data-slot="telemetry-compaction-usage"
                className="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-lg bg-telemetry-tile px-3 py-1.5 text-2xs tabular-nums text-text-muted"
              >
                <span>{`${gt("Input")} ${formatCompactTokenCount(compaction.usage.inputTokens)}`}</span>
                {compaction.usage.cachedInputTokens > 0 ? (
                  <span>
                    {`${gt("Cached")} ${formatCompactTokenCount(compaction.usage.cachedInputTokens)}`}
                  </span>
                ) : null}
                <span>{`${gt("Output")} ${formatCompactTokenCount(compaction.usage.outputTokens)}`}</span>
              </div>
            ) : null}
            {compaction.unloadedEarlierCount > 0 ? (
              <p className="text-2xs tabular-nums text-text-muted">
                {gt(
                  "{count, plural, one {{count} earlier compaction is outside loaded history.} other {{count} earlier compactions are outside loaded history.}}",
                  { count: compaction.unloadedEarlierCount },
                )}
              </p>
            ) : null}

            {compactionHistory.length === 0 && compaction.latest !== null ? (
              <div className="flex flex-wrap items-center justify-between gap-2 py-1 text-xs tabular-nums">
                <div className="flex items-center gap-2 text-text-secondary">
                  <span>{gt("Latest compaction")}</span>
                  {compaction.latest.trigger ? (
                    <span className="text-2xs text-text-muted">
                      {compaction.latest.trigger === "manual" ? gt("Manual") : gt("Auto")}
                    </span>
                  ) : null}
                  {compaction.latest.turnOrdinal !== null ? (
                    <span className="text-2xs text-text-muted">
                      {gt("Turn {turn}", { turn: compaction.latest.turnOrdinal })}
                    </span>
                  ) : null}
                </div>
                <CompactionComparison entry={compaction.latest} />
              </div>
            ) : null}

            {compactionHistory.length > 0 ? (
              <ul className="divide-y divide-hairline">
                {compactionHistory.map((row) => {
                  const rel = formatEpochRelative(row.completedAtMs, now, messages);
                  const summaryOpen = expandedSummaryId === row.id;
                  const triggerLabel =
                    row.trigger === "manual"
                      ? gt("Manual")
                      : row.trigger === "auto"
                        ? gt("Auto")
                        : null;
                  return (
                    <li key={row.id} className="space-y-1 py-2 text-xs tabular-nums">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex flex-wrap items-center gap-2 text-text-secondary">
                          {row.turnOrdinal !== null ? (
                            <span className="font-medium text-text-primary">
                              {gt("Turn {turn}", { turn: row.turnOrdinal })}
                            </span>
                          ) : null}
                          {triggerLabel ? (
                            <span className="text-2xs text-text-muted">{triggerLabel}</span>
                          ) : null}
                          {rel ? <span className="text-2xs text-text-faint">{rel}</span> : null}
                        </div>
                        <div className="flex items-center gap-2">
                          <CompactionComparison entry={row} />
                          {row.summary ? (
                            <button
                              type="button"
                              aria-expanded={summaryOpen}
                              aria-label={gt("Toggle compaction summary")}
                              onClick={() =>
                                setExpandedSummaryId((prev) => (prev === row.id ? null : row.id))
                              }
                              className="cursor-pointer rounded-sm p-0.5 text-text-muted hover:bg-track hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
                            >
                              {summaryOpen ? (
                                <ChevronDownIcon className="size-3.5" aria-hidden="true" />
                              ) : (
                                <ChevronRightIcon className="size-3.5" aria-hidden="true" />
                              )}
                            </button>
                          ) : null}
                        </div>
                      </div>
                      {row.summary && summaryOpen ? (
                        <p className="text-2xs leading-relaxed text-text-muted">{row.summary}</p>
                      ) : null}
                    </li>
                  );
                })}
              </ul>
            ) : null}
          </div>
        )}
      </section>
    </>
  );
}
