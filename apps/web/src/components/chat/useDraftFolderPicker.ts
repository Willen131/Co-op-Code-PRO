import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import {
  findProjectByPath,
  inferProjectTitleFromPath,
} from "@coop-code/client-runtime/state/projects";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@coop-code/client-runtime/state/runtime";
import type { EnvironmentProject } from "@coop-code/client-runtime/state/shell";
import {
  PRIMARY_LOCAL_ENVIRONMENT_ID,
  type EnvironmentId,
  type ScopedProjectRef,
} from "@coop-code/contracts";
import { useGT, useMessages } from "gt-react";
import { useRef } from "react";

import { desktopLocalBackendId } from "~/connection/desktopLocal";
import {
  composerDraftHasUserContent,
  useComposerDraftStore,
  type DraftId,
} from "~/composerDraftStore";
import type { NewThreadHandler } from "~/hooks/useHandleNewThread";
import { seedDraftModelSelection } from "~/lib/seedDraftModelSelection";
import { newProjectId } from "~/lib/utils";
import { readProjects, waitForProject } from "~/state/entities";
import { readEnvironment, type EnvironmentPresentation } from "~/state/environments";
import { projectEnvironment } from "~/state/projects";
import { useAtomCommand } from "~/state/use-atom-command";
import { useOrchestrationCommand } from "~/state/use-orchestration-command";
import { reportProjectFailure } from "~/hooks/useProjectGroupUpdate";
import { parseWslUncPath, resolveWslProjectSelection } from "~/wslPaths";
import { stackedThreadToast, toastManager } from "../ui/toast";

export function selectDraftProject(
  draftId: DraftId,
  projectRef: ScopedProjectRef,
  logicalProjectKey: string,
  openThread: NewThreadHandler,
) {
  const store = useComposerDraftStore.getState();
  const session = store.getDraftSession(draftId);
  if (!session || session.promotedTo) return;
  if (!composerDraftHasUserContent(store.getComposerDraft(draftId))) {
    void openThread(projectRef);
    return;
  }
  store.setLogicalProjectDraftThreadId(logicalProjectKey, projectRef, draftId);
  seedDraftModelSelection(draftId, projectRef);
}

export function useDraftFolderPicker(input: {
  readonly environmentId: EnvironmentId | null;
  readonly primaryEnvironmentId: EnvironmentId | null;
  readonly environments: readonly EnvironmentPresentation[];
  readonly initialPath?: string | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();
  const create = useAtomCommand(projectEnvironment.create, { reportFailure: false });
  const update = useOrchestrationCommand(projectEnvironment.update, { label: "project unarchive" });
  const picking = useRef(false);
  const { environmentId, primaryEnvironmentId, environments, initialPath } = input;
  const environment = environments.find((entry) => entry.environmentId === environmentId);
  const canPick = Boolean(
    window.desktopBridge?.pickFolder &&
    environment?.connection.phase === "connected" &&
    (environmentId === primaryEnvironmentId || desktopLocalBackendId(environment.entry.target)),
  );

  const pick = async (isCurrent: () => boolean): Promise<EnvironmentProject | null> => {
    const bridge = window.desktopBridge;
    if (!bridge || !canPick || !environment || picking.current) return null;
    picking.current = true;
    const pickProject = async () => {
      const bootstraps = bridge.getLocalEnvironmentBootstraps();
      const primary = bootstraps.find((bootstrap) => bootstrap.id === PRIMARY_LOCAL_ENVIRONMENT_ID);
      const wslCandidates = environments.flatMap((entry) => {
        const bootstrap = bootstraps.find(
          (candidate) => candidate.httpBaseUrl === entry.displayUrl,
        );
        const backendId = desktopLocalBackendId(entry.entry.target) ?? bootstrap?.id;
        const runningDistro = bootstrap?.runningDistro ?? null;
        if (entry.connection.phase !== "connected" || !backendId) return [];
        if (backendId.startsWith("wsl:")) {
          return [{ environmentId: entry.environmentId, backendId, runningDistro }];
        }
        if (entry.environmentId === primaryEnvironmentId && primary?.runningDistro) {
          return [
            {
              environmentId: entry.environmentId,
              backendId: "wsl:default",
              runningDistro: primary.runningDistro,
            },
          ];
        }
        return [];
      });
      const targetWsl = wslCandidates.find(
        (candidate) => candidate.environmentId === environmentId,
      );
      const picked = await bridge.pickFolder({
        ...(initialPath ? { initialPath } : {}),
        ...(targetWsl ? { targetEnvironmentId: targetWsl.backendId } : {}),
      });
      if (!picked || !isCurrent()) return null;

      let targetEnvironmentId = environment.environmentId;
      let workspaceRoot = picked;
      if (parseWslUncPath(picked)) {
        const selection = resolveWslProjectSelection(picked, wslCandidates);
        if (!selection) {
          throw new Error(gt("Start the matching WSL backend, then choose the folder again."));
        }
        targetEnvironmentId = selection.environmentId;
        workspaceRoot = selection.linuxPath;
      } else if (targetWsl && !picked.startsWith("/")) {
        throw new Error(gt("Choose a folder in the selected environment."));
      }
      if (readEnvironment(targetEnvironmentId)?.connection.phase !== "connected") {
        throw new Error(gt("The selected environment is not connected."));
      }

      const existing = findProjectByPath(
        readProjects().filter((project) => project.environmentId === targetEnvironmentId),
        workspaceRoot,
      );
      if (existing) {
        if (existing.archivedAt != null) {
          void update({
            environmentId: existing.environmentId,
            input: { projectId: existing.id, archived: false },
          }).then((result) => reportProjectFailure(gt("Failed to unarchive project"), result));
        }
        return existing;
      }

      const projectId = newProjectId();
      const result = await create({
        environmentId: targetEnvironmentId,
        input: {
          projectId,
          title: inferProjectTitleFromPath(workspaceRoot),
          workspaceRoot,
          createWorkspaceRootIfMissing: false,
          defaultModelSelection: null,
        },
      });
      if (isAtomCommandInterrupted(result)) return null;
      if (result._tag === "Failure") throw squashAtomCommandFailure(result);
      return await waitForProject({ environmentId: targetEnvironmentId, projectId });
    };
    return pickProject()
      .catch((error) => {
        toastManager.add(
          stackedThreadToast({
            type: "error",
            title: gt("Failed to open project"),
            description: thrownErrorMessage(error, messages) ?? gt("An error occurred."),
          }),
        );
        return null;
      })
      .finally(() => {
        picking.current = false;
      });
  };

  return { canPick, pick };
}
