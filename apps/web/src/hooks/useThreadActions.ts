import { requestConfirmDialog, type ConfirmationChoice } from "../confirmDialog";
import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import {
  parseScopedThreadKey,
  scopeProjectRef,
  scopeThreadRef,
  scopedThreadKey,
} from "@coop-code/client-runtime/environment";
import { settlePromise, squashAtomCommandFailure } from "@coop-code/client-runtime/state/runtime";
import { canSnooze, threadWokeAt } from "@coop-code/client-runtime/state/thread-settled";
import { threadRuntimeCanArchive } from "@coop-code/client-runtime/state/models";
import {
  AuthOrchestrationOperateScope,
  AuthSourceControlWriteScope,
  EnvironmentAuthorizationError,
  EnvironmentId,
  type OrchestrationV2ThreadShell,
  type ProjectId,
  type ScopedThreadRef,
  ThreadId,
  sessionGrantsScope,
} from "@coop-code/contracts";
import { resolveWorktreeCleanup } from "@coop-code/shared/projectSettings";
import * as Cause from "effect/Cause";
import * as Schema from "effect/Schema";
import { AsyncResult } from "effect/reactivity";
import { msg } from "gt-react";
import { type RouterHistory, useRouter } from "@tanstack/react-router";

import {
  deleteSelectedThreadEntries,
  getFallbackThreadIdAfterDelete,
  pinOrderKeyBetween,
} from "../components/Sidebar.logic";
import { useComposerDraftStore } from "../composerDraftStore";
import { environmentSession, readEnvironmentScope } from "../state/session";
import { appAtomRegistry } from "../rpc/atomRegistry";
import { environmentServerConfigsAtom, serverEnvironment } from "../state/server";
import { isScratchProject } from "@coop-code/client-runtime/state/projects";
import { orchestrationEnvironment } from "../state/orchestration";
import { projectEnvironment } from "../state/projects";
import { evictDeletedThreads, threadEnvironment } from "../state/threads";
import { vcsEnvironment } from "../state/vcs";
import { useNewThreadHandler } from "./useHandleNewThread";
import { refreshArchivedThreadsForEnvironment } from "../lib/archivedThreadsState";
import { releaseComposerDraftUploads } from "../lib/composerDraftUploads";
import { announce } from "../lib/announce";
import { m } from "../i18n/messages";
import { readLocalApi } from "../localApi";
import {
  readDelegatedUnderParent,
  readEnvironmentServerConfigLoaded,
  readEnvironmentSupportsAutoSettleOptOut,
  readEnvironmentThreadRefs,
  readProject,
  readThreadShell,
  readThreadShells,
} from "../state/entities";
import { useUiStateStore } from "../uiStateStore";
import { useDiffPanelStore } from "../diffPanelStore";
import { usePreviewMiniPlayerStore } from "../previewMiniPlayerStore";
import { clearThreadPreviewState } from "../previewStateStore";
import { useRightPanelStore } from "../rightPanelStore";
import { useTerminalUiStateStore } from "../terminalUiStateStore";
import { buildThreadRouteParams, resolveThreadRouteRef } from "../threadRoutes";
import {
  formatWorktreePathForDisplay,
  getOrphanedWorktreePathForThread,
  isExclusiveWorktreeOccupant,
  isManagedWorktreePath,
} from "../worktreeCleanup";
import { stackedThreadToast, toastManager } from "../components/ui/toast";
import { useClientSettings } from "./useSettings";
import * as ThreadUndo from "@coop-code/client-runtime/state/thread-undo";
import { showThreadUndoNotice } from "./showThreadUndoNotice";
import { useAtomCommand } from "../state/use-atom-command";
import { useOrchestrationCommand } from "../state/use-orchestration-command";
import { useAtomQueryRunner } from "../state/use-atom-query-runner";
import {
  collectActuallyDeletedThreadIds,
  collectDelegatedSubagentChildren,
  mergeFamilyMembers,
  planBulkThreadDeletions,
  type ThreadDeleteFamilyMember,
} from "./threadDeleteFamily";

export class ThreadArchiveBlockedError extends Schema.TaggedError<ThreadArchiveBlockedError>()(
  "ThreadArchiveBlockedError",
  {
    environmentId: EnvironmentId,
    threadId: ThreadId,
  },
) {
  override get message(): string {
    return m(msg("Cannot archive while the provider is active."));
  }
}

export class ThreadSettlementUnsupportedError extends Schema.TaggedError<ThreadSettlementUnsupportedError>()(
  "ThreadSettlementUnsupportedError",
  {
    environmentId: EnvironmentId,
    threadId: ThreadId,
  },
) {
  override get message(): string {
    return m(
      msg(
        "This environment's server does not support settling yet. Update the server to use Settle.",
      ),
    );
  }
}

export class ThreadSnoozeUnsupportedError extends Schema.TaggedError<ThreadSnoozeUnsupportedError>()(
  "ThreadSnoozeUnsupportedError",
  {
    environmentId: EnvironmentId,
    threadId: ThreadId,
  },
) {
  override get message(): string {
    return m(
      msg(
        "This environment's server does not support snoozing yet. Update the server to use Snooze.",
      ),
    );
  }
}

export class ThreadSnoozeBlockedError extends Schema.TaggedError<ThreadSnoozeBlockedError>()(
  "ThreadSnoozeBlockedError",
  {
    environmentId: EnvironmentId,
    threadId: ThreadId,
  },
) {
  override get message(): string {
    return m(
      msg("This thread is waiting on you. Respond to the pending request before snoozing it."),
    );
  }
}

function topOfPinnedRunOrderKey(): string | undefined {
  let firstKey: string | null = null;
  for (const shell of readThreadShells()) {
    if (shell.pinnedAt == null || shell.pinOrderKey == null) continue;
    if (firstKey === null || shell.pinOrderKey < firstKey) firstKey = shell.pinOrderKey;
  }
  return pinOrderKeyBetween(null, firstKey) ?? undefined;
}

export class ThreadAutoSettleOptOutUnsupportedError extends Schema.TaggedError<ThreadAutoSettleOptOutUnsupportedError>()(
  "ThreadAutoSettleOptOutUnsupportedError",
  {
    environmentId: EnvironmentId,
    threadId: ThreadId,
  },
) {
  override get message(): string {
    return m(
      msg(
        "This environment's server does not support turning auto-settle off per thread yet. Update the server to use it.",
      ),
    );
  }
}

export class ThreadPinningUnsupportedError extends Schema.TaggedError<ThreadPinningUnsupportedError>()(
  "ThreadPinningUnsupportedError",
  {
    environmentId: EnvironmentId,
    threadId: ThreadId,
  },
) {
  override get message(): string {
    return m(
      msg("This environment's server does not support pinning yet. Update the server to use Pin."),
    );
  }
}

export class ThreadPinReorderUnsupportedError extends Schema.TaggedError<ThreadPinReorderUnsupportedError>()(
  "ThreadPinReorderUnsupportedError",
  {
    environmentId: EnvironmentId,
    threadId: ThreadId,
  },
) {
  override get message(): string {
    return m(
      msg(
        "This environment's server does not support reordering pinned threads yet. Update the server to reorder pins.",
      ),
    );
  }
}

export class ThreadActiveReorderUnsupportedError extends Schema.TaggedError<ThreadActiveReorderUnsupportedError>()(
  "ThreadActiveReorderUnsupportedError",
  {
    environmentId: EnvironmentId,
    threadId: ThreadId,
  },
) {
  override get message(): string {
    return m(msg("Update this environment's server to reorder active threads."));
  }
}

async function requestThreadUnpinConfirmation(input: {
  enabled: boolean;
  title: string | null;
  confirm: ((message: string) => Promise<boolean>) | null;
}) {
  const { confirm } = input;
  if (!input.enabled || confirm === null) {
    return AsyncResult.success(true);
  }

  return settlePromise(() =>
    confirm(
      [
        input.title === null
          ? m(msg('Unpin thread "this thread"?'))
          : m(msg('Unpin thread "{title}"?', { title: input.title })),
        m(msg("This will move the thread out of your pinned section.")),
      ].join("\n"),
    ),
  );
}

export async function trackThreadArchive<TResult>(
  run: (opts: { onArchived: () => void }) => Promise<TResult>,
): Promise<{ readonly didArchive: boolean; readonly result: TResult }> {
  let didArchive = false;
  const result = await run({
    onArchived: () => {
      didArchive = true;
    },
  });
  return { didArchive, result };
}

function watchNonReplaceNavigation(history: RouterHistory) {
  let navigated = false;
  const stop = history.subscribe(({ action }) => {
    if (action.type !== "REPLACE") navigated = true;
  });
  return {
    stop,
    didNavigate: () => navigated,
  };
}

function createDeleteConfirmationChoices(input: {
  readonly children: { id: ThreadId; title: string }[];
  readonly scratchPath: string | undefined;
}) {
  let delegatedThreadIds: ThreadId[] | undefined =
    input.children.length > 0 ? input.children.map((child) => child.id) : undefined;
  let scratchPathToDelete: string | undefined;
  const choices: ConfirmationChoice[] = [];
  if (input.children.length > 0) {
    choices.push({
      label: m(msg("Also delete delegated conversations")),
      items: input.children,
      defaultChecked: true,
      onChange: (checked) => {
        delegatedThreadIds = checked ? input.children.map((child) => child.id) : undefined;
      },
    });
  }
  if (input.scratchPath !== undefined) {
    const scratchPath = input.scratchPath;
    choices.push({
      label: m(msg("Also permanently delete the generated folder")),
      detail: scratchPath,
      onChange: (checked) => {
        scratchPathToDelete = checked ? scratchPath : undefined;
      },
    });
  }
  return {
    choices,
    readSelection: () => ({
      delegatedThreadIds,
      scratchPathToDelete,
    }),
  };
}

function createBulkDeleteConfirmationChoices(
  items: ReadonlyArray<{ readonly id: string; readonly title: string }>,
) {
  let includeDelegated = true;
  const choices: ConfirmationChoice[] =
    items.length > 0
      ? [
          {
            label: m(msg("Also delete delegated conversations")),
            items,
            defaultChecked: true,
            onChange: (checked) => {
              includeDelegated = checked;
            },
          },
        ]
      : [];
  return {
    choices,
    readSelection: () => includeDelegated,
  };
}

export async function navigateAfterThreadDeletion(navigate: () => Promise<void>) {
  const result = await settlePromise(navigate);
  if (result._tag === "Failure") {
    const error = squashAtomCommandFailure(result);
    toastManager.add(
      stackedThreadToast({
        type: "error",
        title: m(msg("Thread deleted, but navigation failed")),
        description: thrownErrorMessage(error, m) ?? m(msg("An error occurred.")),
      }),
    );
  }
}

function useMarkThreadUnread() {
  const markThreadUnreadMutation = useAtomCommand(threadEnvironment.markUnread, {
    reportFailure: false,
  });
  const markThreadUnreadLocal = useUiStateStore((state) => state.markThreadUnread);
  return (target: ScopedThreadRef) => {
    if (readEnvironmentServerConfigLoaded(target.environmentId)) {
      void markThreadUnreadMutation({
        environmentId: target.environmentId,
        input: { threadId: target.threadId },
      });
      return;
    }
    const thread = readThreadShell(target);
    markThreadUnreadLocal(scopedThreadKey(target), thread?.latestRun?.completedAt);
  };
}

export function useAcknowledgeThreadWoke() {
  const visitThreadMutation = useAtomCommand(threadEnvironment.visit, { reportFailure: false });
  const markThreadVisited = useUiStateStore((state) => state.markThreadVisited);
  return (target: ScopedThreadRef, wokeAt: string) => {
    if (readEnvironmentServerConfigLoaded(target.environmentId)) {
      void visitThreadMutation({
        environmentId: target.environmentId,
        input: { threadId: target.threadId, visitedAt: wokeAt },
      });
      return;
    }
    markThreadVisited(scopedThreadKey(target), wokeAt);
  };
}

// These Undos restore a thread's place in the list, which archiving or deleting it ends.
const LIST_PLACEMENT_UNDO_KINDS = ["settle", "snooze", "pin"];

function expireThreadUndos(target: ScopedThreadRef, kinds: readonly string[]) {
  for (const kind of kinds) ThreadUndo.invalidate(kind, scopedThreadKey(target));
}

function clearDeletedThreadPanelState(ref: ScopedThreadRef) {
  clearThreadPreviewState(ref);
  useRightPanelStore.getState().removeThread(ref);
  useDiffPanelStore.getState().removeThread(ref);
  usePreviewMiniPlayerStore.getState().removeThread(ref);
}

/** A No project thread that already has its own folder, on a server that can promote it. */
export function canTurnThreadIntoProject(threadRef: ScopedThreadRef): boolean {
  const thread = readThreadShell(threadRef);
  const config = appAtomRegistry.get(environmentServerConfigsAtom).get(threadRef.environmentId);
  if (!thread?.worktreePath || config?.environment.capabilities.threadProjectFromScratch !== true) {
    return false;
  }
  const project = readProject({
    environmentId: threadRef.environmentId,
    projectId: thread.projectId,
  });
  return project !== null && isScratchProject(project, config.scratchWorkspaceRoot);
}

function threadOperationFailure(target: ScopedThreadRef) {
  return readEnvironmentScope(target.environmentId, AuthOrchestrationOperateScope)
    ? null
    : AsyncResult.failure(
        Cause.fail(
          new EnvironmentAuthorizationError({
            message: m(msg("This connection cannot change threads.")),
            requiredScope: AuthOrchestrationOperateScope,
          }),
        ),
      );
}

export function useThreadActions() {
  const archiveThreadMutation = useOrchestrationCommand(threadEnvironment.archive, {
    reportFailure: false,
  });
  const unarchiveThreadMutation = useOrchestrationCommand(threadEnvironment.unarchive, {
    reportFailure: false,
  });
  const deleteThreadMutation = useOrchestrationCommand(threadEnvironment.delete, {
    reportFailure: false,
  });
  const settleThreadMutation = useOrchestrationCommand(threadEnvironment.settle, {
    reportFailure: false,
  });
  const unsettleThreadMutation = useOrchestrationCommand(threadEnvironment.unsettle, {
    reportFailure: false,
  });
  const pinThreadMutation = useOrchestrationCommand(threadEnvironment.pin, {
    reportFailure: false,
  });
  const unpinThreadMutation = useOrchestrationCommand(threadEnvironment.unpin, {
    reportFailure: false,
  });
  const setThreadAutoSettleMutation = useOrchestrationCommand(threadEnvironment.setAutoSettle, {
    reportFailure: false,
  });
  const reorderPinnedThreadMutation = useOrchestrationCommand(threadEnvironment.reorderPin, {
    reportFailure: false,
  });
  const reorderActiveThreadMutation = useOrchestrationCommand(threadEnvironment.reorderActive, {
    reportFailure: false,
  });
  const snoozeThreadMutation = useOrchestrationCommand(threadEnvironment.snooze, {
    reportFailure: false,
  });
  const unsnoozeThreadMutation = useOrchestrationCommand(threadEnvironment.unsnooze, {
    reportFailure: false,
  });
  const markThreadUnread = useMarkThreadUnread();
  const createProjectFromThread = useAtomCommand(projectEnvironment.createFromThread, {
    reportFailure: false,
  });
  const stopThreadSession = useOrchestrationCommand(threadEnvironment.stopSession);
  const removeWorktree = useAtomCommand(vcsEnvironment.removeWorktree, {
    reportFailure: false,
  });
  const loadSessionState = useAtomQueryRunner(environmentSession.sessionStateAtom, {
    reportFailure: false,
  });
  const loadWorktreeThreadIds = useAtomQueryRunner(orchestrationEnvironment.worktreeThreadIds, {
    reportFailure: false,
    refresh: true,
  });
  const loadThreadFamily = useAtomQueryRunner(orchestrationEnvironment.threadFamily, {
    reportFailure: false,
    refresh: true,
  });
  const deleteThreadWithScratchFolder = useAtomCommand(
    serverEnvironment.deleteThreadWithScratchFolder,
    {
      reportFailure: false,
    },
  );
  const refreshVcsStatus = useAtomCommand(vcsEnvironment.refreshStatus, {
    reportFailure: false,
  });
  const sidebarThreadSortOrder = useClientSettings((settings) => settings.sidebarThreadSortOrder);
  const confirmThreadDelete = useClientSettings((settings) => settings.confirmThreadDelete);
  const confirmThreadUnpin = useClientSettings((settings) => settings.confirmThreadUnpin);
  const clearComposerDraftForThread = useComposerDraftStore((store) => store.clearDraftThread);
  const clearProjectDraftThreadById = useComposerDraftStore(
    (store) => store.clearProjectDraftThreadById,
  );
  const clearTerminalUiState = useTerminalUiStateStore((state) => state.clearTerminalUiState);
  const markThreadVisited = useUiStateStore((state) => state.markThreadVisited);
  const router = useRouter();
  const handleNewThread = useNewThreadHandler();

  const resolveThreadTarget = (target: ScopedThreadRef) => {
    const thread = readThreadShell(target);
    if (!thread) {
      return null;
    }
    return {
      thread,
      threadRef: target,
    };
  };
  const getCurrentRouteThreadRef = () => {
    const currentRouteParams = router.state.matches[router.state.matches.length - 1]?.params ?? {};
    return resolveThreadRouteRef(currentRouteParams);
  };

  const unarchiveThread = async (target: ScopedThreadRef, opts: { navigate?: boolean } = {}) => {
    ThreadUndo.invalidate("archive", scopedThreadKey(target));
    const result = await unarchiveThreadMutation({
      environmentId: target.environmentId,
      input: { threadId: target.threadId },
    });
    if (result._tag === "Failure") {
      return result;
    }
    refreshArchivedThreadsForEnvironment(target.environmentId);
    if (opts.navigate) {
      return settlePromise(() =>
        router.navigate({
          to: "/$environmentId/$threadId",
          params: buildThreadRouteParams(target),
        }),
      );
    }
    return result;
  };

  const archiveThread = async (target: ScopedThreadRef, opts: { onArchived?: () => void } = {}) => {
    const resolved = resolveThreadTarget(target);
    if (!resolved) return AsyncResult.success(undefined);
    const { thread, threadRef } = resolved;
    if (!threadRuntimeCanArchive(thread.runtime)) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadArchiveBlockedError({
            environmentId: threadRef.environmentId,
            threadId: threadRef.threadId,
          }),
        ),
      );
    }

    const requestingRouteHref = router.state.location.href;
    const currentRouteThreadRef = getCurrentRouteThreadRef();
    const shouldNavigateToDraft =
      currentRouteThreadRef?.threadId === threadRef.threadId &&
      currentRouteThreadRef.environmentId === threadRef.environmentId;
    const action = ThreadUndo.begin("archive", scopedThreadKey(threadRef));
    const archiveResult = await archiveThreadMutation({
      environmentId: threadRef.environmentId,
      input: { threadId: threadRef.threadId },
    });
    if (archiveResult._tag === "Failure") {
      action.finish();
      return archiveResult;
    }
    expireThreadUndos(threadRef, LIST_PLACEMENT_UNDO_KINDS);
    const wokeAt = threadWokeAt(thread, { now: new Date().toISOString() });
    if (wokeAt !== null) {
      markThreadVisited(scopedThreadKey(threadRef), wokeAt);
    }
    refreshArchivedThreadsForEnvironment(threadRef.environmentId);
    opts.onArchived?.();
    showThreadUndoNotice({
      action: "Archived",
      claim: action,
      undo: () => unarchiveThread(threadRef, { navigate: shouldNavigateToDraft }),
      failureTitle: m(msg("Failed to undo archive")),
    });

    if (shouldNavigateToDraft && router.state.location.href === requestingRouteHref) {
      const navigationResult = await settlePromise(() =>
        handleNewThread(scopeProjectRef(thread.environmentId, thread.projectId)),
      );
      if (navigationResult._tag === "Failure") {
        return navigationResult;
      }
      return archiveResult;
    }

    return archiveResult;
  };

  const readLocalEnvironmentThreads = (environmentId: EnvironmentId) =>
    readEnvironmentThreadRefs(environmentId).flatMap((ref) => {
      const shell = readThreadShell(ref);
      return shell === null ? [] : [shell];
    });

  const cleanupDeletedThreadMembers = (
    environmentId: EnvironmentId,
    deletedThreadIds: readonly ThreadId[],
    memberProjectIdById: ReadonlyMap<ThreadId, ProjectId>,
  ) => {
    evictDeletedThreads(environmentId, deletedThreadIds);
    for (const deletedId of deletedThreadIds) {
      const ref = scopeThreadRef(environmentId, deletedId);
      expireThreadUndos(ref, [...LIST_PLACEMENT_UNDO_KINDS, "archive"]);
      releaseComposerDraftUploads(ref);
      clearComposerDraftForThread(ref);
      const projectId = memberProjectIdById.get(deletedId);
      if (projectId !== undefined) {
        clearProjectDraftThreadById(scopeProjectRef(environmentId, projectId), ref);
      }
      clearTerminalUiState(ref);
      clearDeletedThreadPanelState(ref);
    }
    refreshArchivedThreadsForEnvironment(environmentId);
  };

  const deleteThread = async (
    target: ScopedThreadRef,
    opts: {
      deletedThreadKeys?: ReadonlySet<string>;
      delegatedThreadIds?: ReadonlyArray<ThreadId>;
      scratchPath?: string;
      familyMembers?: ReadonlyArray<ThreadDeleteFamilyMember>;
    } = {},
  ) => {
    const permissionFailure = threadOperationFailure(target);
    if (permissionFailure) return permissionFailure;
    const delegatedThreadIdsToSend =
      opts.delegatedThreadIds && opts.delegatedThreadIds.length > 0
        ? opts.delegatedThreadIds
        : undefined;
    const submitDeletion = async () => {
      const input = {
        threadId: target.threadId,
        ...(delegatedThreadIdsToSend && { delegatedThreadIds: delegatedThreadIdsToSend }),
      };
      if (opts.scratchPath === undefined)
        return deleteThreadMutation({ environmentId: target.environmentId, input });
      const result = await deleteThreadWithScratchFolder({
        environmentId: target.environmentId,
        // Older folder-delete callers omitted the list to cascade unconditionally.
        input: {
          ...input,
          worktreePath: opts.scratchPath,
          delegatedThreadIds: delegatedThreadIdsToSend ?? [],
        },
      });
      if (result._tag === "Success" && result.value.folderCleanupError !== null) {
        toastManager.add(
          stackedThreadToast({
            type: "error",
            title: m(msg("Thread deleted, but its generated folder could not be removed")),
            description: result.value.folderCleanupError,
          }),
        );
      }
      return result;
    };
    const resolved = resolveThreadTarget(target);
    const threads = readLocalEnvironmentThreads(target.environmentId);
    const environmentConfig = appAtomRegistry
      .get(environmentServerConfigsAtom)
      .get(target.environmentId);
    let familyMembers: readonly ThreadDeleteFamilyMember[] = opts.familyMembers ?? threads;
    if (opts.familyMembers === undefined && environmentConfig?.shellThreadFamilies) {
      const family = await loadThreadFamily({
        environmentId: target.environmentId,
        input: { threadId: target.threadId, includeArchived: true },
      });
      if (family._tag === "Success") familyMembers = family.value.threads;
    }
    const actuallyDeletedIds = collectActuallyDeletedThreadIds({
      rootThreadId: target.threadId,
      members: familyMembers,
      delegatedThreadIds: delegatedThreadIdsToSend,
    });
    const actuallyDeletedSet = new Set<ThreadId>(actuallyDeletedIds);
    const memberProjectIdById = new Map<ThreadId, ProjectId>();
    for (const member of [...threads, ...familyMembers]) {
      if (member.projectId !== undefined && !memberProjectIdById.has(member.id)) {
        memberProjectIdById.set(member.id, member.projectId);
      }
    }
    const deletedIds =
      opts.deletedThreadKeys && opts.deletedThreadKeys.size > 0
        ? new Set<ThreadId>(
            [...opts.deletedThreadKeys].flatMap((threadKey) => {
              const ref = parseScopedThreadKey(threadKey);
              return ref && ref.environmentId === target.environmentId ? [ref.threadId] : [];
            }),
          )
        : undefined;
    if (!resolved) {
      const deletedThreadIds = new Set<ThreadId>([...(deletedIds ?? []), ...actuallyDeletedIds]);
      const currentRouteThreadRef = getCurrentRouteThreadRef();
      const shouldNavigateToFallback =
        currentRouteThreadRef !== null &&
        currentRouteThreadRef.environmentId === target.environmentId &&
        actuallyDeletedSet.has(currentRouteThreadRef.threadId);
      const fallbackAnchorId =
        currentRouteThreadRef !== null &&
        currentRouteThreadRef.environmentId === target.environmentId
          ? currentRouteThreadRef.threadId
          : target.threadId;
      const fallbackThreadId = getFallbackThreadIdAfterDelete({
        threads,
        deletedThreadId: fallbackAnchorId,
        deletedThreadIds,
        sortOrder: sidebarThreadSortOrder,
        now: new Date().toISOString(),
        delegatedUnderParent: readDelegatedUnderParent(),
      });
      const navigationWatch = watchNonReplaceNavigation(router.history);
      const result = await submitDeletion().finally(navigationWatch.stop);
      if (result._tag === "Success") {
        cleanupDeletedThreadMembers(target.environmentId, actuallyDeletedIds, memberProjectIdById);
        if (shouldNavigateToFallback && !navigationWatch.didNavigate()) {
          const fallbackThread =
            fallbackThreadId && !deletedThreadIds.has(fallbackThreadId)
              ? readThreadShell(scopeThreadRef(target.environmentId, fallbackThreadId))
              : null;
          await navigateAfterThreadDeletion(() =>
            fallbackThread
              ? router.navigate({
                  to: "/$environmentId/$threadId",
                  params: buildThreadRouteParams(
                    scopeThreadRef(fallbackThread.environmentId, fallbackThread.id),
                  ),
                  replace: true,
                })
              : router.navigate({ to: "/", replace: true }),
          );
        }
      }
      return result;
    }
    const { thread, threadRef } = resolved;
    const threadProject = readProject({
      environmentId: threadRef.environmentId,
      projectId: thread.projectId,
    });
    // Deleting a thread also deletes its side chats, provider subagents, and chosen delegated children.
    const removedIds = new Set<ThreadId>(deletedIds);
    for (const deletedId of actuallyDeletedIds) {
      if (deletedId !== threadRef.threadId) {
        removedIds.add(deletedId);
      }
    }
    const survivingThreads = threads.filter(
      (entry) => entry.id === threadRef.threadId || !removedIds.has(entry.id),
    );
    const environmentSettings = environmentConfig?.settings;
    const automaticWorktreeCleanup = environmentSettings
      ? resolveWorktreeCleanup(environmentSettings, thread.projectId).worktreeOnDelete
      : false;
    const isThreadScratchProject =
      threadProject !== null &&
      isScratchProject(threadProject, environmentConfig?.scratchWorkspaceRoot);
    let orphanedWorktreePath = getOrphanedWorktreePathForThread(
      survivingThreads,
      threadRef.threadId,
    );
    if (
      orphanedWorktreePath !== null &&
      (threadProject === null ||
        thread.archivedAt != null ||
        isThreadScratchProject ||
        !isManagedWorktreePath(orphanedWorktreePath, {
          scratchWorkspaceRoot: environmentConfig?.scratchWorkspaceRoot,
          settings: environmentSettings,
          projectWorkspaceRoot: threadProject.workspaceRoot,
        }))
    ) {
      orphanedWorktreePath = null;
    }
    // A shell that leaves idle subagent or older settled threads out cannot prove
    // nobody else uses the worktree, so the server's list decides.
    const requireServerOccupants =
      environmentConfig?.shellThreadFamilies === true ||
      environmentConfig?.shellOlderSettled === true;
    if (orphanedWorktreePath !== null && requireServerOccupants) {
      const occupants =
        environmentConfig?.shellThreadFamilies === true
          ? await loadWorktreeThreadIds({
              environmentId: threadRef.environmentId,
              input: { worktreePath: orphanedWorktreePath },
            })
          : null;
      if (
        !isExclusiveWorktreeOccupant({
          threadId: threadRef.threadId,
          removedIds,
          serverOccupantIds: occupants?._tag === "Success" ? occupants.value.threadIds : null,
        })
      ) {
        orphanedWorktreePath = null;
      }
    }
    const displayWorktreePath = orphanedWorktreePath
      ? formatWorktreePathForDisplay(orphanedWorktreePath)
      : null;
    const localApi = readLocalApi();
    let hasWorktreeWriteScope = false;
    if (orphanedWorktreePath !== null && (automaticWorktreeCleanup || localApi != null)) {
      const sessionResult = await loadSessionState(threadRef.environmentId);
      const permissionFailure = threadOperationFailure(threadRef);
      if (permissionFailure) return permissionFailure;
      hasWorktreeWriteScope =
        sessionResult._tag === "Success" &&
        sessionGrantsScope(sessionResult.value, AuthSourceControlWriteScope);
    }
    let shouldDeleteWorktree = hasWorktreeWriteScope && automaticWorktreeCleanup;
    if (hasWorktreeWriteScope && !automaticWorktreeCleanup && localApi && orphanedWorktreePath) {
      const confirmationResult = await settlePromise(() =>
        localApi.dialogs.confirm(
          [
            m(msg("This thread is the only one linked to this worktree:")),
            displayWorktreePath ?? orphanedWorktreePath,
            "",
            m(msg("Delete the worktree too?")),
          ].join("\n"),
          { variant: "destructive" },
        ),
      );
      if (confirmationResult._tag === "Failure") {
        return confirmationResult;
      }
      shouldDeleteWorktree = confirmationResult.value;
    }

    if (thread.runtime !== null) {
      await stopThreadSession({
        environmentId: threadRef.environmentId,
        input: { threadId: threadRef.threadId },
      });
    }

    const deletedThreadIds = new Set<ThreadId>([...(deletedIds ?? []), ...actuallyDeletedIds]);
    const currentRouteThreadRef = getCurrentRouteThreadRef();
    const shouldNavigateToFallback =
      currentRouteThreadRef !== null &&
      currentRouteThreadRef.environmentId === threadRef.environmentId &&
      actuallyDeletedSet.has(currentRouteThreadRef.threadId);
    const fallbackThreadId = getFallbackThreadIdAfterDelete({
      threads,
      deletedThreadId: threadRef.threadId,
      deletedThreadIds,
      sortOrder: sidebarThreadSortOrder,
      now: new Date().toISOString(),
      delegatedUnderParent: readDelegatedUnderParent(),
    });
    // The missing-thread redirect and the index draft replace this entry; any other history
    // action while the delete is pending is the user's own choice, which must win.
    const navigationWatch = watchNonReplaceNavigation(router.history);
    const deleteResult = await submitDeletion().finally(navigationWatch.stop);
    if (deleteResult._tag === "Failure") {
      return deleteResult;
    }
    cleanupDeletedThreadMembers(threadRef.environmentId, actuallyDeletedIds, memberProjectIdById);

    if (shouldNavigateToFallback && !navigationWatch.didNavigate()) {
      const fallbackThread =
        fallbackThreadId && !deletedThreadIds.has(fallbackThreadId)
          ? readThreadShell(scopeThreadRef(threadRef.environmentId, fallbackThreadId))
          : null;
      await navigateAfterThreadDeletion(() =>
        fallbackThread
          ? router.navigate({
              to: "/$environmentId/$threadId",
              params: buildThreadRouteParams(
                scopeThreadRef(fallbackThread.environmentId, fallbackThread.id),
              ),
              replace: true,
            })
          : router.navigate({ to: "/", replace: true }),
      );
    }

    if (!shouldDeleteWorktree || !orphanedWorktreePath || !threadProject) {
      return deleteResult;
    }

    const removeResult = readEnvironmentScope(threadRef.environmentId, AuthSourceControlWriteScope)
      ? await removeWorktree({
          environmentId: threadRef.environmentId,
          input: {
            cwd: threadProject.workspaceRoot,
            path: orphanedWorktreePath,
            force: true,
          },
        })
      : AsyncResult.failure(
          Cause.fail(
            new EnvironmentAuthorizationError({
              message: m(msg("This connection can no longer remove worktrees.")),
              requiredScope: AuthSourceControlWriteScope,
            }),
          ),
        );
    const refreshResult =
      removeResult._tag === "Success"
        ? await refreshVcsStatus({
            environmentId: threadRef.environmentId,
            input: { cwd: threadProject.workspaceRoot },
          })
        : null;
    const cleanupFailure =
      removeResult._tag === "Failure"
        ? removeResult
        : refreshResult?._tag === "Failure"
          ? refreshResult
          : null;
    if (cleanupFailure) {
      const removalFailed = removeResult._tag === "Failure";
      const error = squashAtomCommandFailure(cleanupFailure);
      const message = thrownErrorMessage(error, m) ?? m(msg("An error occurred."));
      console.error("Worktree cleanup failed after thread deletion", {
        threadId: threadRef.threadId,
        projectCwd: threadProject.workspaceRoot,
        worktreePath: orphanedWorktreePath,
        error,
      });
      toastManager.add(
        stackedThreadToast({
          type: "error",
          title: removalFailed
            ? m(msg("Failed to delete worktree"))
            : m(msg("Worktree deleted, but Git status refresh failed")),
          description: removalFailed
            ? m(
                msg("Could not remove {path}. {message}", {
                  path: displayWorktreePath ?? orphanedWorktreePath,
                  message,
                }),
              )
            : message,
        }),
      );
      // Cleanup has its own toast; reporting its failure would falsely imply deletion failed.
    }
    return deleteResult;
  };

  const unsettleThread = async (target: ScopedThreadRef, restoreUnsettledAt?: string | null) => {
    if (!readEnvironmentServerConfigLoaded(target.environmentId)) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadSettlementUnsupportedError({
            environmentId: target.environmentId,
            threadId: target.threadId,
          }),
        ),
      );
    }
    ThreadUndo.invalidate("settle", scopedThreadKey(target));
    // reason "user" pins active until real activity, suppressing auto-settle.
    return unsettleThreadMutation({
      environmentId: target.environmentId,
      input: {
        threadId: target.threadId,
        reason: "user",
        ...(restoreUnsettledAt === undefined ? {} : { restoreUnsettledAt }),
      },
    });
  };

  const setThreadAutoSettle = async (target: ScopedThreadRef, enabled: boolean) => {
    if (!readEnvironmentSupportsAutoSettleOptOut(target.environmentId)) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadAutoSettleOptOutUnsupportedError({
            environmentId: target.environmentId,
            threadId: target.threadId,
          }),
        ),
      );
    }
    return setThreadAutoSettleMutation({
      environmentId: target.environmentId,
      input: { threadId: target.threadId, enabled },
    });
  };

  const sendPin = async (target: ScopedThreadRef, opts: { orderKey?: string } = {}) => {
    if (!readEnvironmentServerConfigLoaded(target.environmentId)) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadPinningUnsupportedError({
            environmentId: target.environmentId,
            threadId: target.threadId,
          }),
        ),
      );
    }
    const orderKey = opts.orderKey ?? topOfPinnedRunOrderKey();
    ThreadUndo.invalidate("pin", scopedThreadKey(target));
    // Pinning clears snooze, so older Settled or Snoozed undos would fight this pin.
    ThreadUndo.invalidate("settle", scopedThreadKey(target));
    ThreadUndo.invalidate("snooze", scopedThreadKey(target));
    return pinThreadMutation({
      environmentId: target.environmentId,
      input: {
        threadId: target.threadId,
        ...(orderKey !== undefined ? { orderKey } : {}),
      },
    });
  };

  const pinThread = async (target: ScopedThreadRef, opts: { orderKey?: string } = {}) => {
    const result = await sendPin(target, opts);
    if (result._tag === "Success") announce(m(msg("Pinned 1 thread")));
    return result;
  };

  const unpinThread = async (target: ScopedThreadRef) => {
    if (!readEnvironmentServerConfigLoaded(target.environmentId)) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadPinningUnsupportedError({
            environmentId: target.environmentId,
            threadId: target.threadId,
          }),
        ),
      );
    }
    const thread = readThreadShell(target);
    const undoPlan = ThreadUndo.planThreadUndo("unpin", thread);
    const action = ThreadUndo.begin("pin", scopedThreadKey(target));
    const result = await unpinThreadMutation({
      environmentId: target.environmentId,
      input: { threadId: target.threadId },
    });
    if (result._tag === "Success" && action.isCurrent()) {
      showThreadUndoNotice({
        action: "Unpinned",
        claim: action,
        undo: () => runUndoPlan(target, undoPlan),
        failureTitle: m(msg("Failed to undo unpin")),
      });
    } else {
      action.finish();
    }
    return result;
  };

  const settleThread = async (target: ScopedThreadRef) => {
    if (!readEnvironmentServerConfigLoaded(target.environmentId)) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadSettlementUnsupportedError({
            environmentId: target.environmentId,
            threadId: target.threadId,
          }),
        ),
      );
    }
    const resolved = resolveThreadTarget(target);
    // oxlint-disable-next-line react/purity -- runs in an event handler (oxc#27309)
    const nowIso = new Date().toISOString();
    const wokeAt = resolved ? threadWokeAt(resolved.thread, { now: nowIso }) : null;
    const undoPlan = ThreadUndo.planThreadUndo("settle", resolved?.thread);
    // An older unpin/snooze Undo would re-pin or re-snooze, and the server
    // treats either as a promotion that un-settles; settling supersedes them.
    ThreadUndo.invalidate("pin", scopedThreadKey(target));
    ThreadUndo.invalidate("snooze", scopedThreadKey(target));
    const action = ThreadUndo.begin("settle", scopedThreadKey(target));
    const result = await settleThreadMutation({
      environmentId: target.environmentId,
      input: { threadId: target.threadId },
    });
    if (result._tag !== "Success") {
      action.finish();
      return result;
    }
    if (wokeAt !== null) {
      markThreadVisited(scopedThreadKey(target), wokeAt);
    }
    showThreadUndoNotice({
      action: "Settled",
      claim: action,
      undo: () => runUndoPlan(target, undoPlan),
      failureTitle: m(msg("Failed to undo settle")),
    });
    return result;
  };

  const confirmAndUnpinThread = async (target: ScopedThreadRef) => {
    const permissionFailure = threadOperationFailure(target);
    if (permissionFailure) return permissionFailure;
    const localApi = readLocalApi();
    const resolved = resolveThreadTarget(target);
    const confirmationResult = await requestThreadUnpinConfirmation({
      enabled: confirmThreadUnpin,
      title: resolved?.thread.title ?? null,
      confirm: localApi ? (message) => localApi.dialogs.confirm(message) : null,
    });
    if (confirmationResult._tag === "Failure") {
      return confirmationResult;
    }
    if (!confirmationResult.value) {
      return AsyncResult.success(undefined);
    }
    return unpinThread(target);
  };

  const reorderPinnedThread = async (target: ScopedThreadRef, orderKey: string) => {
    if (!readEnvironmentServerConfigLoaded(target.environmentId)) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadPinReorderUnsupportedError({
            environmentId: target.environmentId,
            threadId: target.threadId,
          }),
        ),
      );
    }
    ThreadUndo.invalidate("pin", scopedThreadKey(target));
    return reorderPinnedThreadMutation({
      environmentId: target.environmentId,
      input: { threadId: target.threadId, orderKey },
    });
  };

  const reorderActiveThread = async (target: ScopedThreadRef, orderKey: string) => {
    if (!readEnvironmentServerConfigLoaded(target.environmentId)) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadActiveReorderUnsupportedError({
            environmentId: target.environmentId,
            threadId: target.threadId,
          }),
        ),
      );
    }
    return reorderActiveThreadMutation({
      environmentId: target.environmentId,
      input: { threadId: target.threadId, orderKey },
    });
  };

  const unsnoozeThread = async (target: ScopedThreadRef) => {
    if (!readEnvironmentServerConfigLoaded(target.environmentId)) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadSnoozeUnsupportedError({
            environmentId: target.environmentId,
            threadId: target.threadId,
          }),
        ),
      );
    }
    ThreadUndo.invalidate("snooze", scopedThreadKey(target));
    return unsnoozeThreadMutation({
      environmentId: target.environmentId,
      input: { threadId: target.threadId, reason: "user" },
    });
  };

  const snoozeThread = async (target: ScopedThreadRef, snoozedUntil: string) => {
    if (!readEnvironmentServerConfigLoaded(target.environmentId)) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadSnoozeUnsupportedError({
            environmentId: target.environmentId,
            threadId: target.threadId,
          }),
        ),
      );
    }
    const resolved = resolveThreadTarget(target);
    // oxlint-disable-next-line react/purity -- runs in an event handler (oxc#27309)
    if (resolved && !canSnooze(resolved.thread, { now: new Date().toISOString() })) {
      return AsyncResult.failure(
        Cause.fail(
          new ThreadSnoozeBlockedError({
            environmentId: resolved.threadRef.environmentId,
            threadId: resolved.threadRef.threadId,
          }),
        ),
      );
    }
    const action = ThreadUndo.begin("snooze", scopedThreadKey(target));
    const result = await snoozeThreadMutation({
      environmentId: target.environmentId,
      input: { threadId: target.threadId, snoozedUntil },
    });
    if (result._tag !== "Success") {
      action.finish();
      return result;
    }
    showThreadUndoNotice({
      action: "Snoozed",
      claim: action,
      undo: () => runUndoPlan(target, ThreadUndo.planThreadUndo("snooze")),
      failureTitle: m(msg("Failed to wake thread")),
    });
    return result;
  };

  const runUndoPlan = (target: ScopedThreadRef, plan: ThreadUndo.ThreadUndoPlan) =>
    ThreadUndo.executeThreadUndo(
      plan,
      async (step) => {
        switch (step.action) {
          case "unsettle":
            return unsettleThread(target, step.restoreUnsettledAt);
          case "unsnooze":
            return unsnoozeThread(target);
          case "pin":
            return sendPin(target, step.orderKey === undefined ? {} : { orderKey: step.orderKey });
          case "reorderActive":
            return reorderActiveThread(target, step.orderKey);
          case "snooze":
            return snoozeThreadMutation({
              environmentId: target.environmentId,
              input: { threadId: target.threadId, snoozedUntil: step.snoozedUntil },
            });
        }
      },
      (result) => result._tag === "Success",
    );

  const confirmAndDeleteThread = async (
    target: ScopedThreadRef,
    knownTitle?: string,
    opts?: { readonly knownFamilyMembers?: readonly ThreadDeleteFamilyMember[] | undefined },
  ) => {
    const permissionFailure = threadOperationFailure(target);
    if (permissionFailure) return permissionFailure;
    const localApi = readLocalApi();
    const resolved = resolveThreadTarget(target);
    const config = appAtomRegistry.get(environmentServerConfigsAtom).get(target.environmentId);
    let familyMembers: readonly ThreadDeleteFamilyMember[];
    let familyThread: OrchestrationV2ThreadShell | undefined;
    if (config?.shellThreadFamilies) {
      const family = await loadThreadFamily({
        environmentId: target.environmentId,
        input: { threadId: target.threadId, includeArchived: true },
      });
      if (family._tag !== "Success") return family;
      familyMembers = family.value.threads;
      familyThread = family.value.threads.find((entry) => entry.id === target.threadId);
    } else {
      familyMembers = mergeFamilyMembers(
        readLocalEnvironmentThreads(target.environmentId),
        opts?.knownFamilyMembers,
      );
    }
    const children = collectDelegatedSubagentChildren(target.threadId, familyMembers);

    let delegatedThreadIds: ThreadId[] | undefined =
      children.length > 0 ? children.map((child) => child.id) : undefined;
    let scratchPathToDelete: string | undefined;
    if (confirmThreadDelete && localApi) {
      const title = resolved?.thread.title ?? familyThread?.title ?? knownTitle ?? null;
      const message = [
        title === null
          ? m(msg('Delete thread "this thread"?'))
          : m(msg('Delete thread "{title}"?', { title })),
        m(msg("This permanently clears conversation history for this thread.")),
      ].join("\n");
      const candidate = resolved?.thread ?? familyThread;
      let candidateScratchPath: string | undefined;
      if (
        candidate?.worktreePath &&
        candidate.branch === null &&
        candidate.lineage.parentThreadId === null &&
        config?.environment.capabilities.deleteThreadWithScratchFolder &&
        appAtomRegistry.get(
          serverEnvironment.deleteThreadWithScratchFolder.permissionAtom(target.environmentId),
        )
      ) {
        const project = readProject(scopeProjectRef(target.environmentId, candidate.projectId));
        if (project && isScratchProject(project, config.scratchWorkspaceRoot)) {
          candidateScratchPath = candidate.worktreePath;
        }
      }
      const { choices, readSelection } = createDeleteConfirmationChoices({
        children,
        scratchPath: candidateScratchPath,
      });
      const confirmationResult = await settlePromise(async () =>
        choices.length === 0
          ? localApi.dialogs.confirm(message, { variant: "destructive" })
          : ((await requestConfirmDialog(
              children.length === 0
                ? message
                : message +
                    "\n" +
                    (choices.length > 1
                      ? m(msg("Independent forks and original agent histories are kept."))
                      : m(
                          msg(
                            "Only Co-op Code records are removed. Independent forks and original agent histories are kept.",
                          ),
                        )),
              { variant: "destructive", choices },
            )) ?? false),
      );
      if (confirmationResult._tag === "Failure") {
        return confirmationResult;
      }
      if (!confirmationResult.value) {
        return AsyncResult.success(undefined);
      }
      const selection = readSelection();
      delegatedThreadIds = selection.delegatedThreadIds;
      scratchPathToDelete = selection.scratchPathToDelete;
    }

    return deleteThread(target, {
      ...(delegatedThreadIds && { delegatedThreadIds }),
      ...(scratchPathToDelete !== undefined && { scratchPath: scratchPathToDelete }),
      familyMembers,
    });
  };

  const confirmAndDeleteThreads = async (targets: readonly ScopedThreadRef[]) => {
    const emptyOutcome = {
      deletedThreadKeys: new Set<string>(),
      firstFailure: null as AsyncResult.Failure<unknown, unknown> | null,
    };
    const uniqueTargets: ScopedThreadRef[] = [];
    const seenKeys = new Set<string>();
    for (const target of targets) {
      const key = scopedThreadKey(target);
      if (seenKeys.has(key)) continue;
      seenKeys.add(key);
      uniqueTargets.push(target);
    }
    if (uniqueTargets.length === 0) return emptyOutcome;
    for (const target of uniqueTargets) {
      const permissionFailure = threadOperationFailure(target);
      if (permissionFailure) {
        return { deletedThreadKeys: new Set<string>(), firstFailure: permissionFailure };
      }
    }

    const localThreadsByEnv = new Map<EnvironmentId, readonly ThreadDeleteFamilyMember[]>();
    const membersByTargetKey = new Map<string, readonly ThreadDeleteFamilyMember[]>();
    for (const target of uniqueTargets) {
      const key = scopedThreadKey(target);
      const config = appAtomRegistry.get(environmentServerConfigsAtom).get(target.environmentId);
      if (config?.shellThreadFamilies) {
        const family = await loadThreadFamily({
          environmentId: target.environmentId,
          input: { threadId: target.threadId, includeArchived: true },
        });
        if (family._tag !== "Success") {
          return { deletedThreadKeys: new Set<string>(), firstFailure: family };
        }
        membersByTargetKey.set(key, family.value.threads);
      } else {
        let localThreads = localThreadsByEnv.get(target.environmentId);
        if (localThreads === undefined) {
          localThreads = readLocalEnvironmentThreads(target.environmentId);
          localThreadsByEnv.set(target.environmentId, localThreads);
        }
        membersByTargetKey.set(key, localThreads);
      }
    }

    const plan = planBulkThreadDeletions({ targets: uniqueTargets, membersByTargetKey });
    let includeDelegated = true;
    const localApi = readLocalApi();
    if (confirmThreadDelete && localApi) {
      const count = plan.uniqueTargets.length;
      const message = [
        m(
          msg("{count, plural, one {Delete {count} thread?} other {Delete {count} threads?}}", {
            count,
          }),
        ),
        m(msg("This permanently clears conversation history for these threads.")),
      ].join("\n");
      const { choices, readSelection } = createBulkDeleteConfirmationChoices(
        plan.unselectedDelegated,
      );
      const confirmationResult = await settlePromise(async () =>
        choices.length === 0
          ? localApi.dialogs.confirm(message, { variant: "destructive" })
          : ((await requestConfirmDialog(
              `${message}\n${m(
                msg(
                  "Only Co-op Code records are removed. Independent forks and original agent histories are kept.",
                ),
              )}`,
              { variant: "destructive", choices },
            )) ?? false),
      );
      if (confirmationResult._tag === "Failure" || !confirmationResult.value) {
        return emptyOutcome;
      }
      includeDelegated = readSelection();
    }

    const entries = plan.buildEntries(includeDelegated);
    return deleteSelectedThreadEntries({
      entries,
      delete: async (entry, deletedThreadKeys) =>
        deleteThread(entry.target, {
          deletedThreadKeys,
          ...(entry.delegatedThreadIds && { delegatedThreadIds: entry.delegatedThreadIds }),
          familyMembers: entry.members,
        }),
    });
  };

  return {
    archiveThread,
    unarchiveThread,
    deleteThread,
    confirmAndDeleteThread,
    confirmAndDeleteThreads,
    settleThread,
    unsettleThread,
    snoozeThread,
    unsnoozeThread,
    pinThread,
    unpinThread,
    confirmAndUnpinThread,
    reorderPinnedThread,
    reorderActiveThread,
    markThreadUnread,
    setThreadAutoSettle,
    turnThreadIntoProject: (target: ScopedThreadRef) =>
      createProjectFromThread({
        environmentId: target.environmentId,
        input: { threadId: target.threadId },
      }),
  };
}
