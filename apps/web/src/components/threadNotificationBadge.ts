import { scopedThreadKey } from "@coop-code/client-runtime/environment";
import { threadKey } from "@coop-code/client-runtime/state/entities";
import type { EnvironmentThreadShell } from "@coop-code/client-runtime/state/models";
import {
  effectiveSnoozed,
  hasUnseenRunFailure,
} from "@coop-code/client-runtime/state/thread-settled";
import type {
  EnvironmentId,
  OrchestrationV2ThreadShell,
  ScopedThreadRef,
  ThreadId,
} from "@coop-code/contracts";
import { monitorHoldsWakeCompletion } from "@coop-code/shared/orchestrationV2PendingBackgroundWork";

import { getClientSettings } from "../hooks/useSettings";
import { isLatestRunSettled } from "../session-logic";
import { hasDesktopNotifications, setNotificationBadge } from "../threadNotifications";
import { useUiStateStore } from "../uiStateStore";
import {
  hasUnseenCompletion,
  resolveThreadLastVisitedAt,
  type SidebarThreadStatus,
} from "./Sidebar.logic";
import type {
  ThreadNotificationKind,
  ThreadNotificationObservation,
} from "./ThreadNotificationCoordinator.logic";

interface BadgeState extends ThreadNotificationObservation {
  readonly thread: EnvironmentThreadShell;
  readonly raw: OrchestrationV2ThreadShell;
  readonly status: SidebarThreadStatus;
}

interface BadgeEnvironment {
  readonly previous: ReadonlyMap<ThreadId, BadgeState>;
  readonly gate: { hasPendingRelease(threadId: ThreadId): boolean };
}

export function hasPlan(thread: EnvironmentThreadShell) {
  return (
    thread.interactionMode === "plan" &&
    thread.hasActionableProposedPlan &&
    !thread.hasPendingUserInput
  );
}

function runTime(thread: EnvironmentThreadShell) {
  const run = thread.latestRun;
  return Date.parse(run?.completedAt ?? run?.startedAt ?? run?.requestedAt ?? thread.updatedAt);
}

export function createThreadNotificationBadge({
  watched,
  dirty,
  focusedKey,
  routeKey,
  hiddenFilter,
}: {
  watched: ReadonlyMap<EnvironmentId, BadgeEnvironment>;
  dirty: ReadonlySet<EnvironmentId>;
  focusedKey: () => string | null;
  routeKey: () => string | null;
  hiddenFilter: () => (key: string) => boolean;
}) {
  const unopenedNotified = new Map<
    string,
    { visitedAt: string | undefined; backgroundRoute: boolean }
  >();
  const locallySeenAt = new Map<string, { atMs: number; visitedAt: string | undefined }>();
  const seenPendingRelease = new Map<string, number>();
  let lastBadgeCount: number | null = null;
  const effectiveVisitedAt = (
    ref: ScopedThreadRef,
    thread: EnvironmentThreadShell,
    visits = useUiStateStore.getState().threadLastVisitedAtById,
  ) =>
    resolveThreadLastVisitedAt(
      thread.lastVisitedAt,
      thread.lastVisitedAt === undefined ? visits[scopedThreadKey(ref)] : undefined,
    );
  const markSeen = (ref: ScopedThreadRef, thread: EnvironmentThreadShell) => {
    const key = threadKey(ref);
    unopenedNotified.delete(key);
    locallySeenAt.set(key, { atMs: runTime(thread), visitedAt: effectiveVisitedAt(ref, thread) });
  };
  const computeBadgeCount = () => {
    if (!hasDesktopNotifications(getClientSettings().notificationMode)) return 0;
    const active = focusedKey();
    const currentRoute = routeKey();
    const hidden = hiddenFilter();
    const visits = useUiStateStore.getState().threadLastVisitedAtById;
    const now = new Date().toISOString();
    let count = 0;
    for (const [environmentId, entry] of watched) {
      for (const [threadId, state] of entry.previous) {
        const { thread, status, raw } = state;
        const ref = { environmentId, threadId };
        const key = threadKey(ref);
        if (
          thread.archivedAt !== null ||
          raw.deletedAt !== null ||
          hidden(key) ||
          effectiveSnoozed(thread, { now })
        )
          continue;
        if (status === "approval" || status === "request" || status === "input") {
          count++;
          continue;
        }
        if (
          status !== "failed" &&
          status !== "limited" &&
          status !== "ready" &&
          !hasPlan(thread) &&
          thread.latestRun?.status !== "failed"
        )
          continue;
        const lastVisitedAt = effectiveVisitedAt(ref, thread, visits);
        const unopened = unopenedNotified.get(key);
        if (unopened) {
          if (unopened.backgroundRoute && key !== currentRoute) {
            unopened.backgroundRoute = false;
            unopened.visitedAt = lastVisitedAt;
          }
          const prevMs = Date.parse(unopened.visitedAt ?? "");
          const nextMs = Date.parse(lastVisitedAt ?? "");
          if (
            !unopened.backgroundRoute &&
            lastVisitedAt !== unopened.visitedAt &&
            nextMs >= runTime(thread) &&
            (!Number.isFinite(prevMs) || nextMs > prevMs)
          ) {
            unopenedNotified.delete(key);
          }
        }
        const seen = locallySeenAt.get(key);
        if (seen) {
          if (seen.atMs < runTime(thread)) locallySeenAt.delete(key);
          else if (seen.visitedAt !== lastVisitedAt) {
            if (Date.parse(lastVisitedAt ?? "") >= seen.atMs) seen.visitedAt = lastVisitedAt;
            else locallySeenAt.delete(key);
          }
        }
        if (key === active) continue;
        if (status === "limited") {
          count++;
          continue;
        }
        if (locallySeenAt.has(key)) continue;
        const threadWithVisit =
          thread.lastVisitedAt === undefined && lastVisitedAt
            ? { ...thread, lastVisitedAt }
            : thread;
        const holdFree =
          !state.held &&
          thread.pendingApprovalParentReviewStatus !== "reviewing" &&
          !monitorHoldsWakeCompletion(raw) &&
          !entry.gate.hasPendingRelease(threadId);
        const planReady = hasPlan(thread) && isLatestRunSettled(thread.latestRun, thread.runtime);
        if (
          hasUnseenRunFailure(threadWithVisit) ||
          (status === "failed" && thread.latestRun?.status !== "failed") ||
          (holdFree && planReady) ||
          (holdFree && status === "ready" && hasUnseenCompletion(threadWithVisit)) ||
          (unopenedNotified.has(key) && ((holdFree && state.settled) || status === "failed"))
        )
          count++;
      }
    }
    return count;
  };
  const syncBadge = () => {
    // A synchronous completion can precede another thread's grace timer in the same snapshot.
    if (dirty.size > 0) return;
    const count = computeBadgeCount();
    if (count === lastBadgeCount) return;
    lastBadgeCount = count;
    setNotificationBadge(count);
  };

  function observe(
    ref: ScopedThreadRef,
    state: BadgeState,
    prior: BadgeState | undefined,
    { key, focused, running }: { key: string; focused: boolean; running: boolean },
  ) {
    const { thread, status, settled, held, completedAt } = state;
    const newRun = prior?.latestRunId !== state.latestRunId;
    if (thread.archivedAt !== null || running || newRun) {
      forget(key);
    } else if (!settled || held) {
      seenPendingRelease.delete(key);
    }
    if (
      focused &&
      thread.archivedAt === null &&
      ((settled && (!prior?.settled || prior.completedAt !== completedAt || newRun)) ||
        (status === "failed" && (prior?.status !== "failed" || newRun)))
    ) {
      markSeen(ref, thread);
    }
  }

  function markOpened(ref: ScopedThreadRef) {
    const entry = watched.get(ref.environmentId);
    const state = entry?.previous.get(ref.threadId);
    if (!entry || !state) return;
    markSeen(ref, state.thread);
    if (state.settled && entry.gate.hasPendingRelease(ref.threadId)) {
      rememberPending(threadKey(ref), state);
    }
  }

  function rememberPending(key: string, state: BadgeState) {
    seenPendingRelease.set(key, state.completedAt ?? runTime(state.thread));
  }

  function recordNotification(
    ref: ScopedThreadRef,
    state: BadgeState,
    kind: ThreadNotificationKind,
  ) {
    const { thread, status } = state;
    const key = threadKey(ref);
    if (kind === "completion") {
      const seenAt = seenPendingRelease.get(key);
      if (seenAt !== undefined) {
        seenPendingRelease.delete(key);
        const completedAt = state.completedAt ?? runTime(thread);
        const seen = locallySeenAt.get(key);
        const lastVisitedAt = effectiveVisitedAt(ref, thread);
        const stillLocallySeen =
          seen !== undefined &&
          (!Number.isFinite(completedAt) || seen.atMs >= completedAt) &&
          (seen.visitedAt === lastVisitedAt || Date.parse(lastVisitedAt ?? "") >= seen.atMs);
        if (stillLocallySeen && (!Number.isFinite(completedAt) || seenAt >= completedAt)) {
          if (seen.visitedAt !== lastVisitedAt) seen.visitedAt = lastVisitedAt;
          syncBadge();
          return false;
        }
      }
    }
    if (kind === "completion" || status === "failed") {
      if (key === focusedKey()) {
        markSeen(ref, thread);
      } else {
        locallySeenAt.delete(key);
        unopenedNotified.set(key, {
          visitedAt: effectiveVisitedAt(ref, thread),
          backgroundRoute: key === routeKey(),
        });
      }
    }
    return true;
  }

  function forget(key: string) {
    unopenedNotified.delete(key);
    locallySeenAt.delete(key);
    seenPendingRelease.delete(key);
  }

  function dismiss(matches: (key: string) => boolean) {
    for (const key of unopenedNotified.keys()) if (matches(key)) unopenedNotified.delete(key);
  }

  function removeEnvironments(removed: (key: string) => boolean) {
    for (const key of locallySeenAt.keys()) if (removed(key)) locallySeenAt.delete(key);
    for (const key of seenPendingRelease.keys()) if (removed(key)) seenPendingRelease.delete(key);
  }

  return {
    syncBadge,
    observe,
    markOpened,
    rememberPending,
    recordNotification,
    forget,
    dismiss,
    removeEnvironments,
  };
}
