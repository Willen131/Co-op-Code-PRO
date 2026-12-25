import type { DraftId } from "~/composerDraftStore";
import { useComposerDraftStore } from "~/composerDraftStore";
import { resolveEnvironmentMachineKind, type ScopedProjectRef } from "@coop-code/contracts";
import { scopedProjectKey, scopeProjectRef } from "@coop-code/client-runtime/environment";
import { isScratchProject } from "@coop-code/client-runtime/state/projects";
import { T, useGT } from "gt-react";
import { FolderIcon, FolderPlusIcon, ZapIcon } from "lucide-react";
import { useAtomValue } from "@effect/atom-react";
import { useRef, useState, type ReactNode } from "react";
import { useRouter } from "@tanstack/react-router";

import { openCommandPalette } from "~/commandPaletteBus";
import { shortcutLabelForCommand } from "~/keybindings";
import { primaryServerKeybindingsAtom } from "~/state/server";
import { useNewThreadHandler } from "~/hooks/useHandleNewThread";
import { useOrderWhileOpen } from "~/hooks/useOrderWhileOpen";
import { useProjectPin } from "~/hooks/useProjectGroupUpdate";
import { useScratchProject } from "~/hooks/useScratchProject";
import { isTriagePrompt } from "@coop-code/shared/triagePrompt";
import { useClientSettings } from "~/hooks/useSettings";
import { seedDraftModelSelection } from "~/lib/seedDraftModelSelection";
import {
  deriveLogicalProjectKeyFromSettings,
  pickableProjectGroups,
  selectProjectGroupingSettings,
} from "@coop-code/client-runtime/state/project-grouping";
import {
  buildSidebarProjectPickerEntries,
  projectGroupsSpanEnvironments,
} from "~/sidebarProjectGrouping";
import { useProjects } from "~/state/entities";
import { useEnvironments, usePrimaryEnvironmentId } from "~/state/environments";
import { ProjectEnvironmentBadge } from "../ProjectEnvironmentBadge";
import { FOLDERLESS_DRAFT_PROJECT_ID, folderlessDraftProjectRef } from "~/lib/folderlessDraft";
import { ProjectFavicon } from "../ProjectFavicon";
import { isProjectPinShortcut, ProjectPinButton } from "../ProjectPinButton";
import { useSortedProjectGroups } from "../CommandPaletteLookups";
import {
  Combobox,
  ComboboxEmpty,
  ComboboxItem,
  ComboboxList,
  ComboboxPopup,
  ComboboxSearchInput,
  ComboboxTrigger,
  useComboboxFilter,
} from "../ui/combobox";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { Button, InlineButton } from "../ui/button";
import { DraftProjectName } from "./DraftProjectName";
import { TriageDraftHero } from "./TriageDraftHero";
import { selectDraftProject, useDraftFolderPicker } from "./useDraftFolderPicker";

const ADD_PROJECT_VALUE = "add-project";

interface PickerItem {
  readonly value: string;
  readonly label: string;
}

interface DraftHeroHeadlineProps {
  readonly draftId: DraftId | null;
  readonly activeProjectRef: ScopedProjectRef | null;
  readonly activeProjectTitle: string | null;
  readonly environmentControl?: ReactNode;
  readonly onEnableAutoMode?: (() => void) | undefined;
  readonly footer?: boolean;
  readonly hideInlinePickers?: boolean;
  readonly regionOwnedByParent?: boolean;
}

export function DraftHeroHeadline({
  draftId,
  activeProjectRef,
  activeProjectTitle,
  environmentControl,
  onEnableAutoMode,
  footer = false,
  hideInlinePickers = false,
  regionOwnedByParent = false,
}: DraftHeroHeadlineProps) {
  const gt = useGT();
  const router = useRouter();
  const projects = useProjects();
  const { environments } = useEnvironments();
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const projectGroupingSettings = useClientSettings(selectProjectGroupingSettings);
  // A boolean, so typing in a draft does not re-render the hero.
  const isTriageDraftPrompt = useComposerDraftStore((store) =>
    draftId ? isTriagePrompt(store.getComposerDraft(draftId)?.prompt ?? "") : false,
  );
  const openAddProject = () => openCommandPalette({ open: "add-project" });
  const { scratchWorkspaceRootFor } = useScratchProject();
  const openProjectDraft = useNewThreadHandler();
  const keybindings = useAtomValue(primaryServerKeybindingsAtom);
  const [pickerOpen, setPickerOpen] = useState(false);
  const [pickerQuery, setPickerQuery] = useState("");
  const pickerFilter = useComboboxFilter();
  const highlightedPickerValueRef = useRef<string | null>(null);
  const { canPinProjectGroup, toggleProjectGroupPin } = useProjectPin();

  const environmentLabelById = new Map(
    environments.map((environment) => [environment.environmentId, environment.label] as const),
  );
  const projectGroups = useSortedProjectGroups(environmentLabelById);
  const showProjectEnvironments = projectGroupsSpanEnvironments(projectGroups);
  const environmentMachineById = new Map(
    environments.map(
      (environment) =>
        [
          environment.environmentId,
          resolveEnvironmentMachineKind(environment.serverConfig),
        ] as const,
    ),
  );
  const projectPickerEntries = buildSidebarProjectPickerEntries({
    groups: pickableProjectGroups(projectGroups),
    preferredProjectRef: activeProjectRef,
  });
  const projectEntryByKey = new Map(
    projectPickerEntries.map((entry) => [entry.group.projectKey, entry] as const),
  );
  const activeProjectGroup =
    activeProjectRef === null
      ? null
      : (projectGroups.find((group) =>
          group.memberProjectRefs.some(
            (projectRef) => scopedProjectKey(projectRef) === scopedProjectKey(activeProjectRef),
          ),
        ) ?? null);
  const activeProjectKey = activeProjectGroup?.projectKey ?? "";
  const hasResolvedProject = activeProjectTitle !== null;
  const canChooseProject = projectPickerEntries.length > 0;
  const shouldShowProjectMenu = canChooseProject;
  const menuEntries = projectPickerEntries.filter(
    ({ targetProject }) =>
      !isScratchProject(targetProject, scratchWorkspaceRootFor(targetProject.environmentId)),
  );
  const activeProject =
    activeProjectRef === null
      ? null
      : (projects.find(
          (project) =>
            project.environmentId === activeProjectRef.environmentId &&
            project.id === activeProjectRef.projectId,
        ) ?? null);
  const isScratchDraft =
    activeProject !== null &&
    isScratchProject(activeProject, scratchWorkspaceRootFor(activeProject.environmentId));
  const withoutFolder =
    isScratchDraft || activeProjectRef?.projectId === FOLDERLESS_DRAFT_PROJECT_ID;
  const draftFolderLabel = withoutFolder
    ? gt("No folder")
    : (activeProjectTitle ?? gt("Choose a folder"));
  const nativeFolder = useDraftFolderPicker({
    environmentId: activeProjectRef?.environmentId ?? primaryEnvironmentId,
    primaryEnvironmentId,
    environments,
    initialPath: !withoutFolder ? activeProject?.workspaceRoot : undefined,
  });

  // Pinning from a row keeps rows in place while the picker is open.
  const pickerItems: readonly PickerItem[] = useOrderWhileOpen(
    [
      ...menuEntries.map(({ group }) => ({ value: group.projectKey, label: group.displayName })),
      { value: ADD_PROJECT_VALUE, label: gt("Add project") },
    ],
    (item) => item.value,
    pickerOpen,
  );
  const pickerSearch = pickerQuery.trim();
  const filteredPickerItems =
    pickerSearch.length === 0
      ? pickerItems
      : pickerItems.filter(
          (item) =>
            item.value !== ADD_PROJECT_VALUE &&
            pickerFilter.contains(item, pickerSearch, (candidate) => candidate.label),
        );
  const selectedPickerItem = pickerItems.find((item) => item.value === activeProjectKey) ?? null;

  const draftTargetKey = () => {
    const session = draftId ? useComposerDraftStore.getState().getDraftSession(draftId) : null;
    return session
      ? `${session.environmentId}:${session.projectId}:${session.logicalProjectKey}`
      : null;
  };
  const selectProject = (project: (typeof projects)[number], logicalProjectKey: string) => {
    if (draftId)
      selectDraftProject(
        draftId,
        scopeProjectRef(project.environmentId, project.id),
        logicalProjectKey,
        openProjectDraft,
      );
  };
  const clearFolder = () => {
    if (!draftId || !activeProjectRef) return;
    const projectRef = folderlessDraftProjectRef(activeProjectRef.environmentId);
    useComposerDraftStore.getState().setProjectDraftThreadId(projectRef, draftId, {
      environmentSelection: "manual",
      loadBalancedEnvironmentId: null,
      envMode: "local",
      branch: null,
      worktreePath: null,
      startFromOrigin: false,
    });
    seedDraftModelSelection(draftId, projectRef);
    document.querySelector<HTMLElement>("[data-draft-project-trigger]")?.focus();
  };

  const pickNativeFolder = async () => {
    const href = router.state.location.href;
    const target = draftTargetKey();
    const isCurrent = () => router.state.location.href === href && draftTargetKey() === target;
    const project = await nativeFolder.pick(isCurrent);
    if (project && isCurrent()) {
      selectProject(project, deriveLogicalProjectKeyFromSettings(project, projectGroupingSettings));
    }
  };

  const projectSelector = nativeFolder.canPick ? (
    <Button
      type="button"
      variant="ghost-muted"
      size={footer ? "xs" : "sm-pill"}
      className="min-w-0"
      aria-label={gt("Choose a folder")}
      data-draft-project-trigger=""
      onClick={() => void pickNativeFolder()}
    >
      <FolderIcon aria-hidden />
      <DraftProjectName value={draftFolderLabel} singleLine />
    </Button>
  ) : shouldShowProjectMenu ? (
    <Combobox
      items={pickerItems}
      filteredItems={filteredPickerItems}
      autoHighlight
      itemToStringLabel={(item) => item.label}
      isItemEqualToValue={(a, b) => a.value === b.value}
      open={pickerOpen}
      onItemHighlighted={(item) => {
        highlightedPickerValueRef.current = item?.value ?? null;
      }}
      onOpenChange={(open) => {
        setPickerOpen(open);
        setPickerQuery("");
      }}
      value={selectedPickerItem}
      onValueChange={(item) => {
        if (!item) return;
        setPickerOpen(false);
        if (item.value === ADD_PROJECT_VALUE) {
          openAddProject();
          return;
        }
        const entry = projectEntryByKey.get(item.value);
        if (!entry || item.value === activeProjectKey) {
          return;
        }
        selectProject(entry.targetProject, entry.group.projectKey);
      }}
    >
      <Tooltip>
        <TooltipTrigger
          render={
            <ComboboxTrigger
              render={<Button variant="ghost-muted" size={footer ? "xs" : "sm-pill"} />}
              data-draft-project-trigger=""
              className="min-w-0"
            />
          }
        >
          <FolderIcon aria-hidden />
          <DraftProjectName value={draftFolderLabel} singleLine />
        </TooltipTrigger>
        {activeProjectTitle && !isScratchDraft ? (
          <TooltipPopup side="top">{activeProjectTitle}</TooltipPopup>
        ) : null}
      </Tooltip>
      <ComboboxPopup align="center" className="w-72 overflow-hidden">
        <ComboboxSearchInput
          aria-label={gt("Search projects")}
          placeholder={gt("Search projects...")}
          value={pickerQuery}
          onChange={(event) => setPickerQuery(event.target.value)}
          onKeyDown={(event) => {
            const highlighted = highlightedPickerValueRef.current;
            const group = highlighted ? projectEntryByKey.get(highlighted)?.group : undefined;
            if (!group || !canPinProjectGroup(group) || !isProjectPinShortcut(event, keybindings)) {
              return;
            }
            event.preventDefault();
            event.stopPropagation();
            toggleProjectGroupPin(group);
          }}
        />
        <ComboboxEmpty>
          <T>No matching projects.</T>
        </ComboboxEmpty>
        <ComboboxList>
          {(item: PickerItem) => {
            const entry = projectEntryByKey.get(item.value);
            return (
              <ComboboxItem key={item.value} hideIndicator value={item}>
                {item.value === ADD_PROJECT_VALUE ? (
                  <FolderPlusIcon className="size-4 shrink-0" />
                ) : entry ? (
                  <ProjectFavicon project={entry.group} className="size-4 shrink-0" />
                ) : null}
                <Tooltip>
                  <TooltipTrigger render={<span className="min-w-0 flex-1 text-sm" />}>
                    <DraftProjectName value={item.label} />
                  </TooltipTrigger>
                  <TooltipPopup side="top">{item.label}</TooltipPopup>
                </Tooltip>
                {entry && canPinProjectGroup(entry.group) ? (
                  <ProjectPinButton
                    name={entry.group.displayName}
                    pinned={entry.group.pinned}
                    shortcutLabel={shortcutLabelForCommand(keybindings, "thread.pin")}
                    onToggle={() => toggleProjectGroupPin(entry.group)}
                  />
                ) : null}
                {entry && showProjectEnvironments ? (
                  <ProjectEnvironmentBadge
                    group={entry.group}
                    primaryEnvironmentId={primaryEnvironmentId}
                    machineByEnvironmentId={environmentMachineById}
                  />
                ) : null}
              </ComboboxItem>
            );
          }}
        </ComboboxList>
      </ComboboxPopup>
    </Combobox>
  ) : (
    <Button
      type="button"
      onClick={openAddProject}
      size={footer ? "xs" : "sm-pill"}
      variant="ghost-muted"
      className="min-w-0"
    >
      <FolderIcon aria-hidden />
      <DraftProjectName value={draftFolderLabel} singleLine />
    </Button>
  );

  if (footer) return projectSelector;

  const noProjectShortcut = shortcutLabelForCommand(keybindings, "chat.newWithoutProject");
  const orStartWithoutProject =
    !withoutFolder && (hasResolvedProject || canChooseProject) ? (
      <Tooltip>
        <TooltipTrigger
          render={
            <InlineButton tone="muted" className="pointer-events-auto" onClick={clearFolder} />
          }
        >
          <T>or start without a project</T>
        </TooltipTrigger>
        {noProjectShortcut ? <TooltipPopup side="bottom">{noProjectShortcut}</TooltipPopup> : null}
      </Tooltip>
    ) : null;

  if (isScratchDraft && isTriageDraftPrompt) {
    const environment = environments.find(
      (entry) => entry.environmentId === activeProject.environmentId,
    );
    return (
      <TriageDraftHero
        machineLabel={environment?.label ?? null}
        serverVersion={environment?.serverConfig?.environment.serverVersion ?? null}
      />
    );
  }

  const heroContent = (
    <>
      <h1 className="animate-surface-in text-2xl leading-tight sm:text-3xl font-semibold tracking-tight text-balance text-text-primary">
        <T>What should we work on?</T>
      </h1>
      {hideInlinePickers ? null : (
        <div
          className="composer-hero-pill-bar animate-surface-in inline-flex max-w-full flex-wrap items-center justify-center gap-1 rounded-full border border-hairline bg-subcard px-1.5 py-1 text-text-secondary"
          style={{ animationDelay: "40ms" }}
        >
          <div className="min-w-0 max-w-full">{projectSelector}</div>
          {environmentControl ? (
            <>
              <span aria-hidden className="h-3.5 w-px shrink-0 bg-hairline" />
              <div className="min-w-0 max-w-full">{environmentControl}</div>
            </>
          ) : null}
        </div>
      )}
      {orStartWithoutProject ? (
        <div
          className="animate-surface-in text-xs text-text-muted"
          style={{ animationDelay: "80ms" }}
        >
          {orStartWithoutProject}
        </div>
      ) : null}
    </>
  );

  return (
    <>
      {regionOwnedByParent ? (
        <div className="mx-auto flex w-full max-w-(--chat-content-max-width) flex-col items-center gap-3 text-center">
          {heroContent}
        </div>
      ) : (
        <section
          aria-label={gt("New thread")}
          className="mx-auto flex w-full max-w-(--chat-content-max-width) flex-col items-center gap-3 text-center"
        >
          {heroContent}
        </section>
      )}
      {onEnableAutoMode && (
        <div className="flex justify-center">
          <Button size="sm-pill" variant="outline" onClick={onEnableAutoMode}>
            <ZapIcon aria-hidden />
            {gt("Enable auto mode")}
          </Button>
        </div>
      )}
    </>
  );
}
