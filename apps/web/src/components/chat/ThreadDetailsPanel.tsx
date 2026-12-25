import type {
  EditorId,
  EnvironmentId,
  ProjectId,
  ProjectMemoryExtractResult,
  ProjectScript,
  ResolvedKeybindingsConfig,
  ThreadId,
} from "@coop-code/contracts";
import { useAtomValue } from "@effect/atom-react";
import { squashAtomCommandFailure } from "@coop-code/client-runtime/state/runtime";

import { scopeProjectRef } from "@coop-code/client-runtime/environment";
import { isScratchProject } from "@coop-code/client-runtime/state/projects";

import type { ComposerThreadTarget, DraftId } from "../../composerDraftStore";
import { useCoopProjectFileScripts } from "../../hooks/useCoopProjectFileScripts";
import { type EnvMode, type EnvironmentOption } from "../BranchToolbar.logic";
import { BranchToolbar } from "../BranchToolbar";
import GitActionsControl from "../GitActionsControl";
import ProjectScriptsControl, {
  type NewProjectScriptInput,
  type ProjectScriptActionResult,
} from "../ProjectScriptsControl";
import { Link } from "@tanstack/react-router";
import { T, useGT } from "gt-react";
import { useState, type ComponentProps } from "react";
import { ThreadDetailsCard } from "./ThreadDetailsCard";
import { ThreadDetailsFolderMenu } from "./ThreadDetailsFolderMenu";
import { OpenInPicker } from "./OpenInPicker";
import { InspectorSection } from "./InspectorSection";
import { ContextSkillManager } from "./SkillManagerDialog";
import { ThreadAutomationsPanel } from "./ThreadAutomationsPanel";
import { ThreadRelationshipsPanel } from "./ThreadRelationshipsControl";
import { ThreadServersPanel } from "./ThreadServersPanel";
import {
  ContextSkillLaunch,
  ThreadDetailsContext,
  type ThreadDetailsUsageInput,
} from "./ThreadDetailsUsage";
import { ThreadDetailsItemsMenuItems } from "./ThreadDetailsItemsMenu";
import { resolveThreadDetailsVisibility, THREAD_DETAILS_ITEMS } from "./threadDetailsItems";
import { useClientSettings } from "../../hooks/useSettings";
import { useProject, useServerConfigs, useThreadShell } from "../../state/entities";
import { ThreadDetailsThreadPrRows } from "./ThreadDetailsPrRows";
import { cn } from "../../lib/utils";
import { BookOpenIcon, SlidersHorizontalIcon } from "lucide-react";
import { ThreadDetailsControl } from "./ThreadDetailsControl";
import {
  THREAD_DETAILS_PANEL_ICON_CLASS,
  THREAD_DETAILS_PANEL_LABEL_CLASS,
  THREAD_DETAILS_PANEL_SPLIT_GROUP_CLASS,
  THREAD_DETAILS_PANEL_SPLIT_SEPARATOR_CLASS,
} from "./threadDetailsPanelStyles";
import { Menu, MenuPopup } from "../ui/menu";
import { toastManager } from "../ui/toast";
import { projectMemoriesEnvironment, useExtractProjectMemory } from "../../state/projectMemories";
import { canExtractLessonsFromThread } from "./extractProjectMemory.logic";
import { ExtractProjectMemoryDialog } from "./ExtractProjectMemoryDialog";

interface ThreadDetailsPanelProps extends Pick<
  ComponentProps<typeof ThreadDetailsCard>,
  "anchor" | "handle"
> {
  forceNewWorktree?: boolean;
  environmentId: EnvironmentId;
  threadId: ThreadId;
  projectId: ProjectId;
  worktreePath: string | null;
  isServerThread: boolean;
  draftId?: DraftId;
  composerDraftTarget: ComposerThreadTarget;
  activeProjectName: string | undefined;
  activeProjectScripts: ReadonlyArray<ProjectScript> | undefined;
  preferredScriptId: string | null;
  keybindings: ResolvedKeybindingsConfig;
  availableEditors: ReadonlyArray<EditorId>;
  showOpenInPicker: boolean;
  openInShortcutEnabled: boolean;
  gitCwd: string | null;
  workspaceMutationId: string | null;
  isGitRepo: boolean;
  envLocked: boolean;
  availableEnvironments: readonly EnvironmentOption[];
  autoEnvironmentLabel?: string | undefined;
  onAutoEnvironment?: (() => void) | undefined;
  onEnvironmentChange?: (environmentId: EnvironmentId) => void;
  onEnvModeChange: (mode: EnvMode) => void;
  envMode: EnvMode;
  activeThreadBranchOverride?: string | null;
  onActiveThreadBranchOverrideChange?: (branch: string | null) => void;
  startFromOrigin: boolean;
  onStartFromOriginChange: (startFromOrigin: boolean) => void;
  onCheckoutPullRequestRequest?: (reference: string) => void;
  onComposerFocusRequest: () => void;
  onOpenChanges?: () => void;
  onOpenFolderInTerminal?: (() => void) | undefined;
  onRunProjectScript: (script: ProjectScript) => void;
  onAddProjectScript: (input: NewProjectScriptInput) => Promise<ProjectScriptActionResult>;
  onUpdateProjectScript: (
    scriptId: string,
    input: NewProjectScriptInput,
  ) => Promise<ProjectScriptActionResult>;
  onDeleteProjectScript: (scriptId: string) => Promise<ProjectScriptActionResult>;
  onOpenSkillManager?: ((skillKey?: string) => void) | undefined;
  usage: ThreadDetailsUsageInput;
}

export function ThreadDetailsPanel(props: ThreadDetailsPanelProps) {
  const [managerOpen, setManagerOpen] = useState(false);
  const [extractingLessons, setExtractingLessons] = useState(false);
  const [extractDialogState, setExtractDialogState] = useState<{
    key: number;
    result: ProjectMemoryExtractResult;
  } | null>(null);
  const extractLessons = useExtractProjectMemory();
  const canExtractPermission = useAtomValue(
    projectMemoriesEnvironment.extractFromThread.permissionAtom(props.environmentId),
  );
  const canSaveMemoryPermission = useAtomValue(
    projectMemoriesEnvironment.save.permissionAtom(props.environmentId),
  );
  const visible = useClientSettings(resolveThreadDetailsVisibility);
  const gt = useGT();
  const [menuPosition, setMenuPosition] = useState<{ x: number; y: number } | null>(null);
  const fileScripts = useCoopProjectFileScripts(
    props.environmentId,
    props.activeProjectScripts && visible.scripts ? props.gitCwd : null,
  );
  const activeThreadRef = { environmentId: props.environmentId, threadId: props.threadId };
  const threadShell = useThreadShell(activeThreadRef);
  const project = useProject(scopeProjectRef(props.environmentId, props.projectId));
  const serverConfig = useServerConfigs().get(props.environmentId);
  const workspacePath = props.gitCwd ?? project?.workspaceRoot;
  const workspaceFolderName =
    workspacePath
      ?.replace(/[\\/]+$/, "")
      .split(/[\\/]/)
      .filter(Boolean)
      .at(-1) || props.activeProjectName;
  const activeBranchName = props.activeThreadBranchOverride ?? threadShell?.branch ?? null;
  // A No project thread's folder sits inside the shared scratch root, so it must never get git.
  // Until the config and project load, a No project thread looks like any other folder.
  const isScratch =
    project === null ||
    serverConfig === undefined ||
    isScratchProject(project, serverConfig.scratchWorkspaceRoot);
  const offersGit = props.gitCwd !== null && !isScratch;
  const showExtractLessons =
    canExtractPermission &&
    canSaveMemoryPermission &&
    canExtractLessonsFromThread({
      isServerThread: props.isServerThread,
      hasDraftId: Boolean(props.draftId),
      isScratchProject: isScratch,
      threadShell,
    });
  const handleExtractLessons = async () => {
    if (extractingLessons) return;
    setExtractingLessons(true);
    const res = await extractLessons({
      environmentId: props.environmentId,
      input: { projectId: props.projectId, threadId: props.threadId },
    });
    setExtractingLessons(false);
    if (res._tag === "Success") {
      setExtractDialogState((prev) => ({ key: (prev?.key ?? 0) + 1, result: res.value }));
      return;
    }
    const err = squashAtomCommandFailure(res);
    toastManager.add({
      type: "error",
      title: gt("Could not extract lessons"),
      description: err instanceof Error ? err.message : undefined,
    });
  };
  const branchToolbarProps = {
    showGitControls: props.isGitRepo,
    environmentId: props.environmentId,
    threadId: props.threadId,
    projectId: props.projectId,
    worktreePath: props.worktreePath,
    isServerThread: props.isServerThread,
    ...(props.draftId ? { draftId: props.draftId } : {}),
    onEnvModeChange: props.onEnvModeChange,
    startFromOrigin: props.startFromOrigin,
    onStartFromOriginChange: props.onStartFromOriginChange,
    envMode: props.envMode,
    ...(props.activeThreadBranchOverride !== undefined
      ? { activeThreadBranchOverride: props.activeThreadBranchOverride }
      : {}),
    ...(props.onActiveThreadBranchOverrideChange
      ? { onActiveThreadBranchOverrideChange: props.onActiveThreadBranchOverrideChange }
      : {}),
    envLocked: props.envLocked,
    forceNewWorktree: props.forceNewWorktree ?? false,
    onComposerFocusRequest: props.onComposerFocusRequest,
    ...(props.onCheckoutPullRequestRequest
      ? { onCheckoutPullRequestRequest: props.onCheckoutPullRequestRequest }
      : {}),
  };

  return (
    <>
      <ContextSkillLaunch.Provider
        value={() => (props.onOpenSkillManager ? props.onOpenSkillManager() : setManagerOpen(true))}
      >
        <ThreadDetailsCard
          threadRef={{ environmentId: props.environmentId, threadId: props.threadId }}
          anchor={props.anchor}
          handle={props.handle}
          contentKey={THREAD_DETAILS_ITEMS.filter((item) => visible[item.id])
            .map((item) => item.id)
            .join(",")}
          onContextMenu={(event) => {
            // Popups the card opens bubble here through React; they, fields, links, and selected text
            // keep their own menus.
            const target = event.target;
            const selection = window.getSelection();
            if (
              !(target instanceof Element) ||
              !event.currentTarget.contains(target) ||
              target.closest("input, textarea, [contenteditable], a[href]") ||
              (selection &&
                !selection.isCollapsed &&
                (event.currentTarget.contains(selection.anchorNode) ||
                  event.currentTarget.contains(selection.focusNode)))
            )
              return;
            event.preventDefault();
            setMenuPosition({ x: event.clientX, y: event.clientY });
          }}
        >
          {(density) => {
            // Section flags follow the rows that will render, so no empty section steals the divider rule.
            const show = {
              environment: visible.environment,
              openIn: density !== "essential" && visible.openIn && props.showOpenInPicker,
              scripts: visible.scripts && props.activeProjectScripts !== undefined,
              branch: offersGit && props.isGitRepo && visible.branch,
              // Without a branch selector, linked pull requests still need somewhere to show.
              pullRequests: !(offersGit && props.isGitRepo) && visible.branch,
              git:
                offersGit &&
                props.activeProjectName !== undefined &&
                (visible.gitActions || (visible.changes && props.isGitRepo)),
            };
            const hasEnvironmentSection =
              show.environment || show.openIn || show.scripts || show.branch || show.pullRequests;
            const hasVisibleDirectSection =
              hasEnvironmentSection ||
              visible.context ||
              showExtractLessons ||
              (show.git && Boolean(props.gitCwd));
            return (
              <>
                <div className="group/details-items flex flex-col gap-2">
                  {hasEnvironmentSection ? (
                    <InspectorSection
                      id="environment"
                      headingId="thread-details-workspace-heading"
                      title={gt("Environment")}
                      separated={false}
                      collapsedSummary={
                        workspaceFolderName ? (
                          <span className="max-w-[120px] truncate text-xs text-muted-foreground">
                            {workspaceFolderName}
                          </span>
                        ) : undefined
                      }
                    >
                      <div className="flex flex-col">
                        {show.environment ? (
                          <BranchToolbar
                            layout="panel"
                            panelSection="workspace"
                            availableEnvironments={props.availableEnvironments}
                            {...(props.onEnvironmentChange
                              ? { onEnvironmentChange: props.onEnvironmentChange }
                              : {})}
                            autoEnvironmentLabel={props.autoEnvironmentLabel}
                            onAutoEnvironment={props.onAutoEnvironment}
                            {...branchToolbarProps}
                          />
                        ) : null}
                        {show.environment && workspacePath ? (
                          <ThreadDetailsFolderMenu
                            environmentId={props.environmentId}
                            workspacePath={workspacePath}
                            editableDraftId={
                              props.isServerThread || props.envLocked ? undefined : props.draftId
                            }
                            onOpenInTerminal={props.onOpenFolderInTerminal}
                          />
                        ) : null}
                        {show.branch ? (
                          <BranchToolbar
                            layout="panel"
                            panelSection="branch"
                            {...branchToolbarProps}
                          />
                        ) : null}
                        {show.pullRequests ? (
                          <ThreadDetailsThreadPrRows
                            threadRef={activeThreadRef}
                            project={project}
                            composerTarget={props.composerDraftTarget}
                          />
                        ) : null}

                        {show.openIn ? (
                          <OpenInPicker
                            keybindings={props.keybindings}
                            environmentId={props.environmentId}
                            availableEditors={props.availableEditors}
                            openInCwd={props.gitCwd}
                            enableShortcut={props.openInShortcutEnabled}
                            displayMode="panel"
                          />
                        ) : null}

                        {show.scripts && props.activeProjectScripts ? (
                          <ProjectScriptsControl
                            environmentId={props.environmentId}
                            displayMode="panel"
                            scripts={props.activeProjectScripts}
                            fileScripts={fileScripts}
                            preferredScriptId={props.preferredScriptId}
                            onRunScript={props.onRunProjectScript}
                            onAddScript={props.onAddProjectScript}
                            onUpdateScript={props.onUpdateProjectScript}
                            onDeleteScript={props.onDeleteProjectScript}
                          />
                        ) : null}
                      </div>
                    </InspectorSection>
                  ) : null}

                  {visible.context ? (
                    <ThreadDetailsContext usage={props.usage.contextWindow} details={props.usage} />
                  ) : null}

                  {showExtractLessons ? (
                    <div className="rounded-xl bg-subcard p-2">
                      <div className={THREAD_DETAILS_PANEL_SPLIT_GROUP_CLASS}>
                        <ThreadDetailsControl
                          size="xs"
                          variant="ghost"
                          part="primary"
                          panel
                          disabled={extractingLessons}
                          onClick={() => void handleExtractLessons()}
                        >
                          <BookOpenIcon className={THREAD_DETAILS_PANEL_ICON_CLASS} aria-hidden />
                          <span className={cn("ml-0.5", THREAD_DETAILS_PANEL_LABEL_CLASS)}>
                            {extractingLessons
                              ? gt("Extracting lessons...")
                              : gt("Extract lessons")}
                          </span>
                        </ThreadDetailsControl>
                        <span className={THREAD_DETAILS_PANEL_SPLIT_SEPARATOR_CLASS} aria-hidden />
                        <ThreadDetailsControl
                          size="xs"
                          variant="ghost"
                          part="secondary"
                          panel
                          aria-label={gt("Manage memories")}
                          title={gt("Manage memories")}
                          render={<Link to="/settings/memories" />}
                        >
                          <SlidersHorizontalIcon
                            className={THREAD_DETAILS_PANEL_ICON_CLASS}
                            aria-hidden
                          />
                        </ThreadDetailsControl>
                      </div>
                    </div>
                  ) : null}

                  {show.git && props.gitCwd ? (
                    <InspectorSection
                      id={props.isGitRepo ? "changes" : "vcs"}
                      headingId="thread-details-version-control-heading"
                      title={props.isGitRepo ? gt("Changes") : gt("Version Control")}
                      collapsedSummary={
                        props.isGitRepo && activeBranchName ? (
                          <span className="max-w-[120px] truncate text-xs text-muted-foreground">
                            {activeBranchName}
                          </span>
                        ) : undefined
                      }
                    >
                      <div className="flex flex-col">
                        <GitActionsControl
                          compact={density !== "full"}
                          showActions={visible.gitActions}
                          showChanges={visible.changes}
                          gitCwd={props.gitCwd}
                          workspaceMutationId={props.workspaceMutationId}
                          activeThreadRef={activeThreadRef}
                          {...(props.draftId ? { draftId: props.draftId } : {})}
                          {...(props.onOpenChanges ? { onOpenChanges: props.onOpenChanges } : {})}
                        />
                      </div>
                    </InspectorSection>
                  ) : null}

                  {density === "full" && !props.draftId && visible.servers ? (
                    <ThreadServersPanel
                      environmentId={props.environmentId}
                      threadId={props.threadId}
                    />
                  ) : null}

                  {density === "full" && !props.draftId && visible.automations ? (
                    <ThreadAutomationsPanel
                      environmentId={props.environmentId}
                      threadId={props.threadId}
                    />
                  ) : null}

                  {density === "full" &&
                  !props.draftId &&
                  (visible.lineage || visible.sideChats) ? (
                    <ThreadRelationshipsPanel
                      environmentId={props.environmentId}
                      threadId={props.threadId}
                      showLineage={visible.lineage}
                      showSideChats={visible.sideChats}
                    />
                  ) : null}

                  {/* Shown only when no section above has content, so an emptied card can be refilled. */}
                  {!hasVisibleDirectSection ? (
                    <div className="rounded-xl bg-subcard p-2 group-has-[>section>:last-child:not(:empty)]/details-items:hidden group-has-[[data-inspector-section]]/details-items:hidden">
                      <ThreadDetailsControl
                        size="xs"
                        variant="ghost"
                        part="row"
                        panel
                        onClick={(event) => {
                          const rect = event.currentTarget.getBoundingClientRect();
                          setMenuPosition({ x: rect.left, y: rect.bottom });
                        }}
                      >
                        <SlidersHorizontalIcon
                          className={THREAD_DETAILS_PANEL_ICON_CLASS}
                          aria-hidden
                        />
                        <span className={cn("ml-0.5", THREAD_DETAILS_PANEL_LABEL_CLASS)}>
                          <T>Choose what to show</T>
                        </span>
                      </ThreadDetailsControl>
                    </div>
                  ) : null}
                </div>

                <Menu
                  open={menuPosition !== null}
                  onOpenChange={(open) => !open && setMenuPosition(null)}
                >
                  <MenuPopup
                    anchor={
                      menuPosition
                        ? {
                            getBoundingClientRect: () =>
                              new DOMRect(menuPosition.x, menuPosition.y, 0, 0),
                          }
                        : undefined
                    }
                    align="start"
                    side="bottom"
                  >
                    <ThreadDetailsItemsMenuItems />
                  </MenuPopup>
                </Menu>
              </>
            );
          }}
        </ThreadDetailsCard>
      </ContextSkillLaunch.Provider>
      {managerOpen ? (
        <ContextSkillManager
          key={`skills:${props.environmentId}:${props.threadId}:${props.usage.providerInstanceId ?? ""}:${props.gitCwd ?? ""}`}
          details={props.usage}
          close={() => setManagerOpen(false)}
        />
      ) : null}
      {extractDialogState ? (
        <ExtractProjectMemoryDialog
          key={`extract:${extractDialogState.key}`}
          open
          environmentId={props.environmentId}
          projectId={props.projectId}
          extractResult={extractDialogState.result}
          onOpenChange={(open) => {
            if (!open) setExtractDialogState(null);
          }}
        />
      ) : null}
    </>
  );
}
