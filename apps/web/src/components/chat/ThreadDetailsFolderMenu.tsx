import { scopeProjectRef } from "@coop-code/client-runtime/environment";
import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import { formatFilePathForClipboard } from "@coop-code/client-runtime/media-actions";
import {
  deriveLogicalProjectKeyFromSettings,
  selectProjectGroupingSettings,
} from "@coop-code/client-runtime/state/project-grouping";
import { AuthOrchestrationOperateScope, type EnvironmentId } from "@coop-code/contracts";
import { fileBasename } from "@coop-code/shared/path";
import { useRouter } from "@tanstack/react-router";
import { msg, useGT, useMessages } from "gt-react";
import { FolderIcon } from "lucide-react";

import { openCommandPalette } from "~/commandPaletteBus";
import { useComposerDraftStore, type DraftId } from "~/composerDraftStore";
import { useFileContextMenu } from "~/fileContextMenu";
import { writeTextToClipboard } from "~/hooks/useCopyToClipboard";
import { useNewThreadHandler } from "~/hooks/useHandleNewThread";
import { useClientSettings } from "~/hooks/useSettings";
import { useEnvironments, usePrimaryEnvironmentId } from "~/state/environments";
import { useEnvironmentScope } from "~/state/session";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "../ui/menu";
import { stackedThreadToast, toastManager } from "../ui/toast";
import { ThreadDetailsControl } from "./ThreadDetailsControl";
import { THREAD_DETAILS_PANEL_ICON_CLASS } from "./threadDetailsPanelStyles";
import { selectDraftProject, useDraftFolderPicker } from "./useDraftFolderPicker";

export function ThreadDetailsFolderMenu({
  environmentId,
  workspacePath,
  editableDraftId,
  onOpenInTerminal,
}: {
  environmentId: EnvironmentId;
  workspacePath: string;
  editableDraftId: DraftId | undefined;
  onOpenInTerminal: (() => void) | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();
  const router = useRouter();
  const openThread = useNewThreadHandler();
  const { environments } = useEnvironments();
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const projectGroupingSettings = useClientSettings(selectProjectGroupingSettings);
  const canOperate = useEnvironmentScope(environmentId, AuthOrchestrationOperateScope);
  const fileActions = useFileContextMenu(environmentId);
  const folderPicker = useDraftFolderPicker({
    environmentId,
    environments,
    primaryEnvironmentId,
    initialPath: workspacePath,
  });
  const revealLabel = canOperate ? fileActions.capabilities.revealLabel : undefined;
  const folderName = fileBasename(workspacePath);
  const parentWithSeparator = workspacePath.replace(/[\\/]+$/, "").slice(0, -folderName.length);
  const parentPath = /^[a-z]:[\\/]$/i.test(parentWithSeparator)
    ? parentWithSeparator
    : parentWithSeparator.replace(/[\\/]+$/, "") || parentWithSeparator;

  const copyPath = async () => {
    try {
      await writeTextToClipboard(formatFilePathForClipboard(workspacePath), {
        target: "workspace path",
        unavailableMessage: msg("Clipboard API is unavailable while copying workspace path."),
        failureMessage: msg("Failed to copy workspace path to the clipboard."),
      });
    } catch (error) {
      toastManager.add(
        stackedThreadToast({
          type: "error",
          title: gt("Failed to copy path"),
          description: thrownErrorMessage(error, messages) ?? gt("An error occurred."),
        }),
      );
    }
  };

  const pickFolder = async (draftId?: DraftId) => {
    if (!folderPicker.canPick) {
      openCommandPalette({ open: "add-project" });
      return;
    }
    const href = router.state.location.href;
    const getDraft = () =>
      draftId === undefined ? null : useComposerDraftStore.getState().getDraftSession(draftId);
    const originalDraft = getDraft();
    const isCurrent = () => router.state.location.href === href && getDraft() === originalDraft;
    const project = await folderPicker.pick(isCurrent);
    if (!project || !isCurrent()) return;
    const projectRef = scopeProjectRef(project.environmentId, project.id);
    if (draftId === undefined) {
      await openThread(projectRef);
    } else {
      selectDraftProject(
        draftId,
        projectRef,
        deriveLogicalProjectKeyFromSettings(project, projectGroupingSettings),
        openThread,
      );
    }
  };

  return (
    <Menu>
      <MenuTrigger
        render={<ThreadDetailsControl part="select" />}
        aria-label={gt("Folder actions for {folder}", { folder: folderName })}
        aria-description={workspacePath}
      >
        <FolderIcon aria-hidden className={THREAD_DETAILS_PANEL_ICON_CLASS} />
        <span className="truncate">
          {folderName}
          {parentPath ? <span className="text-muted-foreground"> · {parentPath}</span> : null}
        </span>
      </MenuTrigger>
      <MenuPopup align="start" className="w-(--anchor-width)">
        {revealLabel ? (
          <>
            <MenuItem onClick={() => void fileActions.revealPath(workspacePath)}>
              {revealLabel}
            </MenuItem>
            <MenuSeparator />
          </>
        ) : null}
        <MenuItem onClick={() => void copyPath()}>{gt("Copy path")}</MenuItem>
        {canOperate && editableDraftId && folderPicker.canPick ? (
          <MenuItem onClick={() => void pickFolder(editableDraftId)}>
            {gt("Change folder…")}
          </MenuItem>
        ) : null}
        {canOperate ? (
          <MenuItem onClick={() => void pickFolder()}>{gt("Add folder…")}</MenuItem>
        ) : null}
        {onOpenInTerminal ? (
          <>
            <MenuSeparator />
            <MenuItem onClick={onOpenInTerminal}>{gt("Open in terminal")}</MenuItem>
          </>
        ) : null}
      </MenuPopup>
    </Menu>
  );
}
