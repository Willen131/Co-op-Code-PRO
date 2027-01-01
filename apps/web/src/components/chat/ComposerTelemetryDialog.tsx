import type {
  EnvironmentId,
  OrchestrationV2Subagent,
  ProviderInstanceId,
  ScopedThreadRef,
  ServerProviderSkill,
  ThreadId,
} from "@coop-code/contracts";
import { sessionCanReadUsage } from "@coop-code/client-runtime/state/usage-access";
import { normalizeSkillFilePath } from "@coop-code/shared/toolActivity";
import { AsyncResult } from "effect/reactivity";
import { useGT, useMessages } from "gt-react";
import { useEffect, useId, useRef, useState } from "react";

import { isMobileAccessView } from "~/environments/primary/target";
import { cn } from "~/lib/utils";
import { getVisibleSecondTick } from "~/lib/visibleClock";
import { useStableCallback } from "~/hooks/useStableCallback";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import type { TurnItemDetailSource } from "~/state/queries";
import { serverEnvironment } from "~/state/server";
import { useEnvironmentSessionState } from "~/state/session";
import { environmentThreadDetails } from "~/state/threads";
import { useAtomCommand } from "~/state/use-atom-command";
import { Dialog, DialogPanel, DialogPopup } from "../ui/dialog";
import { deriveComposerTelemetry, telemetryScope } from "./composerTelemetry.logic";
import {
  deriveComposerTelemetryDialogModel,
  type ComposerTelemetryDialogLogicInput,
  type ComposerTelemetryDialogModel,
  type TelemetryChangedFileRow,
  type TelemetryJumpTarget,
  type TelemetryTabId,
} from "./composerTelemetryDialog.logic";
import { TelemetryAnomalyBanner } from "./telemetry/TelemetryAnomalyBanner";
import { TelemetryDialogHeader } from "./telemetry/TelemetryDialogHeader";
import { TelemetryMetricStrip } from "./telemetry/TelemetryMetricStrip";
import { TelemetryOverviewTab } from "./telemetry/TelemetryOverviewTab";
import { TelemetryStepDetailDrawer } from "./telemetry/TelemetryStepDetailDrawer";
import { TelemetrySubagentsTab } from "./telemetry/TelemetrySubagentsTab";
import { TelemetryTokenTab } from "./telemetry/TelemetryTokenTab";
import { TelemetryToolsTab } from "./telemetry/TelemetryToolsTab";
import type { TelemetrySelectedStep } from "./telemetry/telemetryStepDetail.logic";

export interface ComposerTelemetryDialogProps extends Omit<
  ComposerTelemetryDialogLogicInput,
  "resolveMessage"
> {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly environmentId?: EnvironmentId | null | undefined;
  readonly providerInstanceId?: ProviderInstanceId | null | undefined;
  readonly cwd?: string | null | undefined;
  readonly turnItemDetailSource?: TurnItemDetailSource | undefined;
  readonly activeModelLabel?: string | null | undefined;
  readonly onSelectThread?:
    | ((threadId: ThreadId, environmentId?: EnvironmentId) => void)
    | undefined;
  readonly onOpenChangedFile?: ((file: TelemetryChangedFileRow) => void) | undefined;
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
  readonly onOpenSkillManager?: ((skillKey?: string) => void) | undefined;
}

const TELEMETRY_TABS: readonly TelemetryTabId[] = ["overview", "tokens", "tools", "subagents"];

let rememberedTelemetryTab: TelemetryTabId = "overview";

function readRememberedTelemetryTab(): TelemetryTabId {
  return rememberedTelemetryTab;
}

function rememberTelemetryTab(next: TelemetryTabId): void {
  rememberedTelemetryTab = next;
}

function mergeProviderSkills(
  baseSkills: ReadonlyArray<ServerProviderSkill> | undefined,
  fetchedSkills: ReadonlyArray<ServerProviderSkill> | null,
): ReadonlyArray<ServerProviderSkill> | undefined {
  if (!fetchedSkills || fetchedSkills.length === 0) return baseSkills;
  const fetchedByPath = new Map<string, ServerProviderSkill>();
  for (const skill of fetchedSkills) {
    const key = normalizeSkillFilePath(skill.path) || skill.path;
    fetchedByPath.set(key, skill);
  }
  const merged: ServerProviderSkill[] = [];
  const seen = new Set<string>();
  for (const base of baseSkills ?? []) {
    const key = normalizeSkillFilePath(base.path) || base.path;
    seen.add(key);
    const fetched = fetchedByPath.get(key);
    if (fetched) {
      merged.push({
        ...base,
        ...fetched,
        description: fetched.description ?? base.description,
        shortDescription: fetched.shortDescription ?? base.shortDescription,
        displayName: fetched.displayName ?? base.displayName,
        scope: fetched.scope ?? base.scope,
        ...(base.userInvocationOnly !== undefined
          ? { userInvocationOnly: base.userInvocationOnly }
          : {}),
        ...(base.userInvocable !== undefined ? { userInvocable: base.userInvocable } : {}),
      });
    } else {
      merged.push(base);
    }
  }
  for (const fetched of fetchedSkills) {
    const key = normalizeSkillFilePath(fetched.path) || fetched.path;
    if (seen.has(key)) continue;
    seen.add(key);
    merged.push(fetched);
  }
  return merged;
}

function resolveSubagentThreadRefs(
  subagents: ReadonlyArray<OrchestrationV2Subagent> | undefined,
  defaultEnvironmentId: EnvironmentId | null | undefined,
): readonly ScopedThreadRef[] {
  if (!subagents || subagents.length === 0) return [];
  const refs: ScopedThreadRef[] = [];
  const seen = new Set<string>();
  for (const subagent of subagents) {
    const ref: ScopedThreadRef | null = subagent.remoteChild
      ? {
          environmentId: subagent.remoteChild.environmentId,
          threadId: subagent.remoteChild.threadId,
        }
      : subagent.childThreadId && defaultEnvironmentId
        ? { environmentId: defaultEnvironmentId, threadId: subagent.childThreadId }
        : null;
    if (!ref) continue;
    const key = `${ref.environmentId}:${ref.threadId}`;
    if (seen.has(key)) continue;
    seen.add(key);
    refs.push(ref);
  }
  return refs;
}

function resolveLiveSelectedStep(
  selectedStep: TelemetrySelectedStep | null,
  viewModel: ComposerTelemetryDialogModel,
  rawTurnItems: ComposerTelemetryDialogLogicInput["turnItems"],
  retainedTurnItems: ComposerTelemetryDialogLogicInput["turnItems"],
): TelemetrySelectedStep | null {
  if (selectedStep === null) return null;
  if (
    rawTurnItems?.some((item) => item.id === selectedStep.itemId) &&
    !retainedTurnItems?.some((item) => item.id === selectedStep.itemId)
  ) {
    return null;
  }
  for (const bucket of viewModel.toolDistribution) {
    const call = bucket.calls.find((row) => row.itemId === selectedStep.itemId);
    if (call) {
      return {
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
      };
    }
  }
  const topStep =
    viewModel.topSlowSteps.find((row) => row.itemId === selectedStep.itemId) ??
    viewModel.topTokenSteps.find((row) => row.itemId === selectedStep.itemId);
  if (topStep) {
    return {
      ...selectedStep,
      stepOrdinal: topStep.stepOrdinal,
      turnOrdinal: topStep.turnOrdinal,
      bucketId: topStep.bucketId,
      toolName: topStep.toolName,
      label: topStep.detailLabel || topStep.toolName,
      durationMs: topStep.durationMs,
      estimatedTokens: topStep.estimatedTokens,
      failed: topStep.failed,
      exitCode: topStep.exitCode ?? selectedStep.exitCode,
      omitted: topStep.omitted ?? selectedStep.omitted,
      jumpTarget: topStep.jumpTarget,
    };
  }
  return selectedStep;
}

export function ComposerTelemetryDialog(props: ComposerTelemetryDialogProps) {
  const {
    open,
    onOpenChange,
    environmentId,
    providerInstanceId,
    cwd: requestedCwd,
    turnItemDetailSource,
    activeModelLabel,
    onSelectThread,
    onOpenChangedFile,
    onJumpToTarget,
    onOpenSkillManager,
    ...logicInput
  } = props;
  const gt = useGT();
  const messages = useMessages();
  const idPrefix = useId();
  const [activeTab, setActiveTab] = useState<TelemetryTabId>(readRememberedTelemetryTab);
  const [selectedStep, setSelectedStep] = useState<TelemetrySelectedStep | null>(null);
  const [clockState, setClockState] = useState<{
    readonly baseNow: number;
    readonly now: number;
  }>(() => ({ baseNow: logicInput.now, now: logicInput.now }));
  const clockAnchorRef = useRef<{ readonly baseNow: number; readonly anchorMs: number } | null>(
    null,
  );
  const [subscribedSubagentTokens, setSubscribedSubagentTokens] = useState<{
    readonly key: string;
    readonly map: ReadonlyMap<string, number>;
  } | null>(null);
  const [fetchedSkillsState, setFetchedSkillsState] = useState<{
    readonly key: string;
    readonly skills: readonly ServerProviderSkill[];
  } | null>(null);
  const tabButtonRefs = useRef<Partial<Record<TelemetryTabId, HTMLButtonElement | null>>>({});
  const listProviderSkills = useAtomCommand(serverEnvironment.listProviderSkills, {
    reportFailure: false,
    reportDefect: false,
  });
  const listProviderSkillsStable = useStableCallback(listProviderSkills);
  const sessionState = useEnvironmentSessionState(environmentId ?? null);
  const mobile = isMobileAccessView(sessionState.data);
  const cwd = mobile ? undefined : requestedCwd;
  const allowUsageLimits =
    logicInput.allowUsageLimits ??
    (sessionState.data !== null ? sessionCanReadUsage(sessionState.data) : true);

  const resolvedProviderInstanceId =
    providerInstanceId ?? logicInput.activeProviderInstanceId ?? null;
  const skillsFetchKey =
    open && environmentId && resolvedProviderInstanceId
      ? JSON.stringify([environmentId, resolvedProviderInstanceId, mobile, cwd])
      : null;

  useEffect(() => {
    if (!skillsFetchKey || !environmentId || !resolvedProviderInstanceId) return;
    const controller = new AbortController();
    void listProviderSkillsStable({
      environmentId,
      input: {
        instanceId: resolvedProviderInstanceId,
        ...(cwd ? { cwd } : {}),
      },
    }).then((result) => {
      if (controller.signal.aborted || !AsyncResult.isSuccess(result)) return;
      setFetchedSkillsState({
        key: skillsFetchKey,
        skills: result.value.skills.map((item) => ({
          name: item.name,
          ...(item.displayName !== undefined ? { displayName: item.displayName } : {}),
          ...(item.description !== undefined ? { description: item.description } : {}),
          ...(item.shortDescription !== undefined
            ? { shortDescription: item.shortDescription }
            : {}),
          path: mobile ? "" : item.path,
          scope: item.scope,
          enabled: item.enabled,
        })),
      });
    });
    return () => {
      controller.abort();
    };
  }, [
    cwd,
    environmentId,
    listProviderSkillsStable,
    mobile,
    resolvedProviderInstanceId,
    skillsFetchKey,
  ]);

  const subagentRefs =
    open && activeTab === "subagents" && !logicInput.isSubagentThread
      ? resolveSubagentThreadRefs(logicInput.subagents, environmentId)
      : [];
  const subagentRefsKey = subagentRefs
    .map((ref) => `${ref.environmentId}:${ref.threadId}`)
    .join("\n");

  useEffect(() => {
    if (!subagentRefsKey) return;
    const refs = subagentRefsKey.split("\n").map((entry) => {
      const idx = entry.indexOf(":");
      return {
        environmentId: entry.slice(0, idx) as EnvironmentId,
        threadId: entry.slice(idx + 1) as ThreadId,
      };
    });
    const tokensByThreadId = new Map<string, number>();
    const publish = () => {
      setSubscribedSubagentTokens(
        tokensByThreadId.size > 0 ? { key: subagentRefsKey, map: new Map(tokensByThreadId) } : null,
      );
    };
    const unsubscribes = refs.map((ref) =>
      appAtomRegistry.subscribe(
        environmentThreadDetails.quietThreadAtom(ref),
        (scoped) => {
          const projection = scoped?.projection;
          const total = projection
            ? deriveComposerTelemetry({
                runs: projection.runs,
                telemetry: projection.telemetry,
                providerTurns: projection.providerTurns,
                isSubagentThread: true,
              }).totalTokens
            : 0;
          const previous = tokensByThreadId.get(ref.threadId);
          if (total > 0) {
            if (previous === total) return;
            tokensByThreadId.set(ref.threadId, total);
            publish();
          } else if (previous !== undefined) {
            tokensByThreadId.delete(ref.threadId);
            publish();
          }
        },
        { immediate: true },
      ),
    );
    return () => {
      for (const stop of unsubscribes) stop();
    };
  }, [subagentRefsKey]);

  const effectiveNow = clockState.baseNow === logicInput.now ? clockState.now : logicInput.now;
  const activeSubscribedTokens =
    subagentRefsKey && subscribedSubagentTokens?.key === subagentRefsKey
      ? subscribedSubagentTokens.map
      : null;
  const loadedSubagentTokensByThreadId =
    activeSubscribedTokens && activeSubscribedTokens.size > 0
      ? new Map([...(logicInput.loadedSubagentTokensByThreadId ?? []), ...activeSubscribedTokens])
      : logicInput.loadedSubagentTokensByThreadId;

  const fetchedSkills =
    skillsFetchKey && fetchedSkillsState?.key === skillsFetchKey ? fetchedSkillsState.skills : null;
  const mergedSkills = mobile
    ? (fetchedSkills ?? [])
    : mergeProviderSkills(logicInput.skills, fetchedSkills);

  const viewModel = deriveComposerTelemetryDialogModel({
    ...logicInput,
    workspaceRoot: logicInput.workspaceRoot ?? requestedCwd,
    allowUsageLimits,
    loadedSubagentTokensByThreadId,
    now: effectiveNow,
    skills: mergedSkills,
    resolveMessage: messages,
  });

  const isLiveActive =
    open &&
    (viewModel.header.status === "running" || viewModel.header.status === "awaiting_approval");

  useEffect(() => {
    if (!isLiveActive) return;
    const clock = getVisibleSecondTick(typeof document !== "undefined" ? document : null);
    if (clockAnchorRef.current === null || clockAnchorRef.current.baseNow !== logicInput.now) {
      clockAnchorRef.current = { baseNow: logicInput.now, anchorMs: clock.getSnapshot() };
    }
    const anchor = clockAnchorRef.current;
    const syncNow = () => {
      const nextNow = logicInput.now + Math.max(0, clock.getSnapshot() - anchor.anchorMs);
      setClockState((prev) =>
        prev.baseNow === logicInput.now && prev.now === nextNow
          ? prev
          : { baseNow: logicInput.now, now: nextNow },
      );
    };
    syncNow();
    return clock.subscribe(syncNow);
  }, [isLiveActive, logicInput.now]);

  const retainedTurnItems = logicInput.turnItems
    ? logicInput.turnItems.filter(telemetryScope(logicInput.runs, logicInput.providerTurns))
    : undefined;
  const resolvedSelectedStep = resolveLiveSelectedStep(
    selectedStep,
    viewModel,
    logicInput.turnItems,
    retainedTurnItems,
  );

  const handleDialogOpenChange = (nextOpen: boolean) => {
    if (!nextOpen) setSelectedStep(null);
    onOpenChange(nextOpen);
  };

  const selectTab = (next: TelemetryTabId) => {
    rememberTelemetryTab(next);
    setActiveTab(next);
  };

  const handleTabKeyDown = (index: number, event: React.KeyboardEvent<HTMLButtonElement>) => {
    let nextIndex: number | null = null;
    if (event.key === "ArrowRight") nextIndex = (index + 1) % TELEMETRY_TABS.length;
    else if (event.key === "ArrowLeft")
      nextIndex = (index - 1 + TELEMETRY_TABS.length) % TELEMETRY_TABS.length;
    else if (event.key === "Home") nextIndex = 0;
    else if (event.key === "End") nextIndex = TELEMETRY_TABS.length - 1;
    if (nextIndex === null) return;
    event.preventDefault();
    const nextTab = TELEMETRY_TABS[nextIndex]!;
    selectTab(nextTab);
    tabButtonRefs.current[nextTab]?.focus();
  };

  const handleJumpToTarget = onJumpToTarget
    ? (target: TelemetryJumpTarget) => {
        handleDialogOpenChange(false);
        onJumpToTarget(target);
      }
    : undefined;

  const handleOpenChangedFile = onOpenChangedFile
    ? (file: TelemetryChangedFileRow) => {
        handleDialogOpenChange(false);
        onOpenChangedFile(file);
      }
    : undefined;

  const handleSelectThread = onSelectThread
    ? (threadId: ThreadId, environmentId?: EnvironmentId) => {
        handleDialogOpenChange(false);
        onSelectThread(threadId, environmentId);
      }
    : undefined;

  const handleOpenSkillManager = onOpenSkillManager
    ? (skillKey?: string) => {
        handleDialogOpenChange(false);
        onOpenSkillManager(skillKey);
      }
    : undefined;

  const tabItems: readonly { readonly id: TelemetryTabId; readonly label: string }[] = [
    { id: "overview", label: gt("Overview") },
    { id: "tokens", label: gt("Tokens") },
    { id: "tools", label: gt("Tools") },
    { id: "subagents", label: gt("Subagents") },
  ];

  const activeTabId = `${idPrefix}-tab-${activeTab}`;
  const activePanelId = `${idPrefix}-panel-${activeTab}`;

  return (
    <Dialog open={open} onOpenChange={handleDialogOpenChange}>
      <DialogPopup
        className="max-w-[740px] max-h-[80vh] max-sm:max-h-[90dvh] overflow-hidden"
        onKeyDownCapture={(event) => {
          if (event.key === "Escape" && resolvedSelectedStep !== null) {
            event.preventDefault();
            event.stopPropagation();
            setSelectedStep(null);
          }
        }}
      >
        <div
          data-slot="telemetry-dialog"
          className="flex min-h-0 flex-1 flex-col overflow-hidden [&>[data-slot=dialog-header]]:pe-14"
        >
          <TelemetryDialogHeader header={viewModel.header} activeModelLabel={activeModelLabel} />
          <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
            <TelemetryMetricStrip viewModel={viewModel} model={logicInput.model} />
            <TelemetryAnomalyBanner
              anomalies={viewModel.anomalies}
              now={effectiveNow}
              onJumpToTarget={handleJumpToTarget}
            />
            <div
              data-slot="telemetry-tabs"
              role="tablist"
              aria-label={gt("Telemetry sections")}
              className="mt-0.5 flex shrink-0 items-center gap-5 overflow-x-auto scrollbar-none [scrollbar-width:none] [&::-webkit-scrollbar]:hidden border-b border-hairline px-6 max-sm:px-4"
            >
              {tabItems.map((tab, index) => {
                const selected = activeTab === tab.id;
                return (
                  <button
                    key={tab.id}
                    ref={(node) => {
                      tabButtonRefs.current[tab.id] = node;
                    }}
                    id={`${idPrefix}-tab-${tab.id}`}
                    data-slot={selected ? "dialog-action" : undefined}
                    type="button"
                    role="tab"
                    aria-selected={selected}
                    aria-controls={`${idPrefix}-panel-${tab.id}`}
                    tabIndex={selected ? 0 : -1}
                    onClick={() => selectTab(tab.id)}
                    onKeyDown={(event) => handleTabKeyDown(index, event)}
                    className={cn(
                      "-mb-px shrink-0 cursor-pointer border-b-2 py-2 text-xs font-medium whitespace-nowrap focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60",
                      selected
                        ? "border-text-primary text-text-primary"
                        : "border-transparent text-text-muted hover:text-text-primary",
                    )}
                  >
                    {tab.label}
                  </button>
                );
              })}
            </div>
            <DialogPanel>
              <div
                key={activeTab}
                role="tabpanel"
                id={activePanelId}
                aria-labelledby={activeTabId}
                className="pt-2.5"
              >
                {activeTab === "overview" ? (
                  <TelemetryOverviewTab
                    viewModel={viewModel}
                    onInspectStep={setSelectedStep}
                    onJumpToTarget={handleJumpToTarget}
                  />
                ) : activeTab === "tokens" ? (
                  <TelemetryTokenTab viewModel={viewModel} model={logicInput.model} />
                ) : activeTab === "tools" ? (
                  <TelemetryToolsTab
                    viewModel={viewModel}
                    now={effectiveNow}
                    environmentId={environmentId}
                    providerInstanceId={mobile ? null : resolvedProviderInstanceId}
                    cwd={cwd}
                    onInspectStep={setSelectedStep}
                    onJumpToTarget={handleJumpToTarget}
                    onOpenChangedFile={mobile ? undefined : handleOpenChangedFile}
                    onOpenSkillManager={mobile ? undefined : handleOpenSkillManager}
                  />
                ) : (
                  <TelemetrySubagentsTab
                    viewModel={viewModel}
                    onSelectThread={handleSelectThread}
                  />
                )}
              </div>
            </DialogPanel>
            {resolvedSelectedStep !== null ? (
              <TelemetryStepDetailDrawer
                step={resolvedSelectedStep}
                turnItems={retainedTurnItems}
                environmentId={environmentId}
                turnItemDetailSource={turnItemDetailSource}
                onClose={() => setSelectedStep(null)}
                onJumpToTarget={handleJumpToTarget}
              />
            ) : null}
          </div>
        </div>
      </DialogPopup>
    </Dialog>
  );
}
