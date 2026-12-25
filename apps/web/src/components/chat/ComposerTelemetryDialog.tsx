import type {
  EnvironmentId,
  ProviderInstanceId,
  ServerProviderSkill,
  ThreadId,
} from "@coop-code/contracts";
import { normalizeSkillFilePath } from "@coop-code/shared/toolActivity";
import { AsyncResult } from "effect/reactivity";
import { useGT, useMessages } from "gt-react";
import { useEffect, useId, useRef, useState } from "react";

import { cn } from "~/lib/utils";
import { useStableCallback } from "~/hooks/useStableCallback";
import type { TurnItemDetailSource } from "~/state/queries";
import { serverEnvironment } from "~/state/server";
import { useAtomCommand } from "~/state/use-atom-command";
import { Dialog, DialogPanel, DialogPopup } from "../ui/dialog";
import {
  deriveComposerTelemetryDialogModel,
  type ComposerTelemetryDialogLogicInput,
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

export function ComposerTelemetryDialog(props: ComposerTelemetryDialogProps) {
  const {
    open,
    onOpenChange,
    environmentId,
    providerInstanceId,
    cwd,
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

  const resolvedProviderInstanceId =
    providerInstanceId ?? logicInput.activeProviderInstanceId ?? null;
  const skillsFetchKey =
    open && environmentId && resolvedProviderInstanceId
      ? `${environmentId}:${resolvedProviderInstanceId}:${cwd ?? ""}`
      : null;

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Fetch the full skill list (including disabled entries and full descriptions) once while the telemetry dialog is open.
  useEffect(() => {
    if (!skillsFetchKey || !environmentId || !resolvedProviderInstanceId) return;
    let current = true;
    void listProviderSkillsStable({
      environmentId,
      input: {
        instanceId: resolvedProviderInstanceId,
        ...(cwd ? { cwd } : {}),
      },
    }).then((result) => {
      if (!current || !AsyncResult.isSuccess(result)) return;
      setFetchedSkillsState({
        key: skillsFetchKey,
        skills: result.value.skills.map((item) => ({
          name: item.name,
          ...(item.displayName !== undefined ? { displayName: item.displayName } : {}),
          ...(item.description !== undefined ? { description: item.description } : {}),
          ...(item.shortDescription !== undefined
            ? { shortDescription: item.shortDescription }
            : {}),
          path: item.path,
          scope: item.scope,
          enabled: item.enabled,
        })),
      });
    });
    return () => {
      current = false;
    };
  }, [cwd, environmentId, listProviderSkillsStable, resolvedProviderInstanceId, skillsFetchKey]);

  const fetchedSkills =
    skillsFetchKey && fetchedSkillsState?.key === skillsFetchKey ? fetchedSkillsState.skills : null;
  const mergedSkills = mergeProviderSkills(logicInput.skills, fetchedSkills);

  const viewModel = deriveComposerTelemetryDialogModel({
    ...logicInput,
    skills: mergedSkills,
    resolveMessage: messages,
  });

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
        className="max-w-[740px] max-h-[80vh] overflow-hidden"
        onKeyDownCapture={(event) => {
          if (event.key === "Escape" && selectedStep !== null) {
            event.preventDefault();
            event.stopPropagation();
            setSelectedStep(null);
          }
        }}
      >
        <TelemetryDialogHeader header={viewModel.header} activeModelLabel={activeModelLabel} />
        <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden">
          <TelemetryMetricStrip viewModel={viewModel} model={logicInput.model} />
          <TelemetryAnomalyBanner
            anomalies={viewModel.anomalies}
            now={logicInput.now}
            onJumpToTarget={handleJumpToTarget}
          />
          <div
            role="tablist"
            aria-label={gt("Telemetry sections")}
            className="mt-0.5 flex shrink-0 items-center gap-5 border-b border-hairline px-6"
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
                    "-mb-px cursor-pointer border-b-2 py-2 text-xs font-medium whitespace-nowrap focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60",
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
                  now={logicInput.now}
                  environmentId={environmentId}
                  providerInstanceId={resolvedProviderInstanceId}
                  cwd={cwd}
                  onInspectStep={setSelectedStep}
                  onJumpToTarget={handleJumpToTarget}
                  onOpenChangedFile={handleOpenChangedFile}
                  onOpenSkillManager={handleOpenSkillManager}
                />
              ) : (
                <TelemetrySubagentsTab viewModel={viewModel} onSelectThread={handleSelectThread} />
              )}
            </div>
          </DialogPanel>
          {selectedStep !== null ? (
            <TelemetryStepDetailDrawer
              step={selectedStep}
              turnItems={logicInput.turnItems}
              environmentId={environmentId}
              turnItemDetailSource={turnItemDetailSource}
              onClose={() => setSelectedStep(null)}
              onJumpToTarget={handleJumpToTarget}
            />
          ) : null}
        </div>
      </DialogPopup>
    </Dialog>
  );
}
