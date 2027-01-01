import type { EnvironmentId } from "@coop-code/contracts";
import { useEffect, useEffectEvent } from "react";

import { type DraftId, useComposerDraftStore } from "~/composerDraftStore";
import { useScratchProject } from "~/hooks/useScratchProject";
import { folderlessDraftProjectRef } from "~/lib/folderlessDraft";
import { seedDraftModelSelection } from "~/lib/seedDraftModelSelection";
import { usePrimaryEnvironmentId } from "~/state/environments";

export function resolveFolderlessTargetEnvironmentId(input: {
  readonly preferredEnvironmentId: EnvironmentId | null;
  readonly primaryEnvironmentId: EnvironmentId | null;
  readonly scratchWorkspaceRootFor: (environmentId: EnvironmentId | null) => string | null;
  readonly scratchEnvironmentId: (fallback: EnvironmentId | null) => EnvironmentId | null;
}): EnvironmentId | null {
  if (
    input.preferredEnvironmentId !== null &&
    input.scratchWorkspaceRootFor(input.preferredEnvironmentId) !== null
  ) {
    return input.preferredEnvironmentId;
  }
  return input.scratchEnvironmentId(input.preferredEnvironmentId ?? input.primaryEnvironmentId);
}

export function moveDraftToFolderless(draftId: DraftId, environmentId: EnvironmentId): boolean {
  const store = useComposerDraftStore.getState();
  const session = store.getDraftSession(draftId);
  if (session?.promotedTo != null) return false;
  const projectRef = folderlessDraftProjectRef(environmentId);
  store.setProjectDraftThreadId(projectRef, draftId, {
    environmentSelection: "manual",
    loadBalancedEnvironmentId: null,
    envMode: "local",
    branch: null,
    worktreePath: null,
    startFromOrigin: false,
  });
  seedDraftModelSelection(draftId, projectRef);
  return true;
}

export function useFolderlessDraft(preferredEnvironmentId: EnvironmentId | null) {
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const { scratchWorkspaceRootFor, scratchEnvironmentId } = useScratchProject();
  const scratchTargetEnvId = resolveFolderlessTargetEnvironmentId({
    preferredEnvironmentId,
    primaryEnvironmentId,
    scratchWorkspaceRootFor,
    scratchEnvironmentId,
  });

  return {
    scratchTargetEnvId,
    scratchWorkspaceRootFor,
    scratchEnvironmentId,
    moveToFolderless: (draftId: DraftId | null): boolean => {
      if (!draftId || !scratchTargetEnvId) return false;
      return moveDraftToFolderless(draftId, scratchTargetEnvId);
    },
  };
}

export function useMigrateInvalidProjectDraft(input: {
  readonly enabled: boolean;
  readonly draftId: DraftId | null;
  readonly environmentId: EnvironmentId | null;
  readonly activeEnvironmentBootstrapComplete: boolean;
  readonly hasActiveProject: boolean;
  readonly isFolderlessDraft: boolean;
  readonly isPromoted: boolean;
}): void {
  const { scratchTargetEnvId, moveToFolderless } = useFolderlessDraft(input.environmentId);
  const shouldMigrate =
    input.enabled &&
    input.activeEnvironmentBootstrapComplete &&
    input.draftId !== null &&
    !input.isPromoted &&
    !input.isFolderlessDraft &&
    !input.hasActiveProject &&
    scratchTargetEnvId !== null &&
    scratchTargetEnvId === input.environmentId;
  const migrateDraft = useEffectEvent((draftId: DraftId) => {
    // A deferred automatic migration must not recreate a draft discarded during bootstrap.
    const session = useComposerDraftStore.getState().getDraftSession(draftId);
    if (!session || session.environmentId !== input.environmentId) return;
    moveToFolderless(draftId);
  });

  useEffect(() => {
    if (!shouldMigrate || !input.draftId) return;
    migrateDraft(input.draftId);
  }, [shouldMigrate, input.draftId]);
}
