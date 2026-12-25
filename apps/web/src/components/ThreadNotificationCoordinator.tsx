import { msg } from "gt-react";
import { scopedThreadKey } from "@coop-code/client-runtime/environment";
import { m } from "../i18n/messages";
import {
  type EnvironmentThreadShell,
  type PendingSubagentRequest,
  presentThreadShell,
} from "@coop-code/client-runtime/state/models";
import { isShownUnderParent } from "@coop-code/client-runtime/state/threads";
import {
  effectiveSnoozed,
  hasUnseenRunFailure,
} from "@coop-code/client-runtime/state/thread-settled";
import type { AnyRouter } from "@tanstack/react-router";
import { parseThreadKey, threadKey } from "@coop-code/client-runtime/state/entities";
import {
  isListedThreadLineage,
  isProviderNativeSubagentThread,
  type EnvironmentId,
  type OrchestrationV2ThreadShell,
  type ThreadId,
} from "@coop-code/contracts";
import {
  backgroundWorkHoldsCompletion,
  monitorHoldsWakeCompletion,
} from "@coop-code/shared/orchestrationV2PendingBackgroundWork";
import type { ClientSettings } from "@coop-code/contracts/settings";
import * as Option from "effect/Option";
import type { AtomRegistry } from "effect/reactivity";
import {
  CircleAlertIcon,
  CircleCheckIcon,
  MessageCircleQuestionIcon,
  ShieldQuestionIcon,
} from "lucide-react";

import { getClientSettings, subscribeClientSettings } from "../hooks/useSettings";
import { isWindowsPlatform } from "../lib/utils";
import { environmentSummaries } from "../state/presentation";
import { environmentShell } from "../state/shell";
import { environmentThreadShells } from "../state/threads";
import {
  hasDesktopNotifications,
  hasNotificationSound,
  playNotificationSound,
  setNotificationBadge,
  threadNotificationTag,
  unlockNotificationAudio,
} from "../threadNotifications";
import { resolveBackgroundThreadRequest } from "./backgroundThreadAnnouncement";
import { isLatestRunSettled } from "../session-logic";
import { useUiStateStore } from "../uiStateStore";
import {
  hasUnseenCompletion,
  resolveThreadLastVisitedAt,
  resolveSidebarThreadStatus,
  type SidebarThreadStatus,
} from "./Sidebar.logic";
import {
  createThreadNotificationGate,
  isSnoozedForNotification,
  type ThreadNotificationKind,
  type ThreadNotificationObservation,
} from "./ThreadNotificationCoordinator.logic";
import { toastManager } from "./ui/toast";

interface NotificationState extends ThreadNotificationObservation {
  readonly held: boolean;
  readonly raw: OrchestrationV2ThreadShell;
  readonly subagentRequest: PendingSubagentRequest | null;
  readonly thread: EnvironmentThreadShell;
  readonly status: SidebarThreadStatus;
}

type ToastId = ReturnType<typeof toastManager.add>;

interface WatchedEnvironment {
  threads: ReadonlyArray<OrchestrationV2ThreadShell> | null;
  threadsById: Map<ThreadId, OrchestrationV2ThreadShell>;
  previousSubagents: Map<ThreadId, NotificationState>;
  readonly subagentGate: ReturnType<typeof createThreadNotificationGate<ThreadId>>;
  unsubscribe: () => void;
  previous: Map<ThreadId, NotificationState>;
  reconnecting: boolean;
  readonly gate: ReturnType<typeof createThreadNotificationGate<ThreadId>>;
}

function isChildRunLive(raw: OrchestrationV2ThreadShell) {
  return raw.activityRunStatus !== undefined
    ? raw.activityRunStatus !== null
    : raw.status === "preparing" ||
        raw.status === "starting" ||
        raw.status === "running" ||
        raw.status === "waiting";
}

function isSubagent(raw: OrchestrationV2ThreadShell) {
  return raw.lineage.relationshipToParent === "subagent" || raw.delegatedFrom != null;
}

function backgroundHeld(raw: OrchestrationV2ThreadShell) {
  return (
    raw.pendingDelegatedWake === true ||
    backgroundWorkHoldsCompletion(raw.pendingBackgroundTasks ?? [])
  );
}

function hasPlan(thread: EnvironmentThreadShell) {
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

function* ancestors(
  watched: ReadonlyMap<EnvironmentId, WatchedEnvironment>,
  environmentId: EnvironmentId,
  raw: OrchestrationV2ThreadShell,
) {
  const seen = new Set([threadKey({ environmentId, threadId: raw.id })]);
  while (true) {
    const { parentThreadId } = raw.lineage;
    const ref =
      !isListedThreadLineage(raw.lineage) && parentThreadId !== null
        ? { environmentId, threadId: parentThreadId }
        : raw.delegatedFrom;
    if (!ref) return;
    const key = threadKey(ref);
    if (seen.has(key)) return;
    seen.add(key);
    environmentId = ref.environmentId;
    const parent = watched.get(environmentId)?.threadsById.get(ref.threadId);
    yield { key, parent };
    if (!parent) return;
    raw = parent;
  }
}

/**
 * Turns thread status transitions in every connected environment into sounds, in-app toasts,
 * and desktop notifications, and keeps the dock badge in step with the unread ones.
 */
export function startThreadNotifications(
  registry: AtomRegistry.AtomRegistry,
  router: AnyRouter,
): () => void {
  const openNotifications = new Map<string, { key: string; notification: Notification }>();
  const unopenedNotified = new Map<
    string,
    { visitedAt: string | undefined; backgroundRoute: boolean }
  >();
  const locallySeenAt = new Map<string, { atMs: number; visitedAt: string | undefined }>();
  const seenPendingRelease = new Map<string, number>();
  let lastBadgeCount: number | null = null;
  const watched = new Map<EnvironmentId, WatchedEnvironment>();
  const dirty = new Set<EnvironmentId>();
  // Toast ids by thread key, so hiding or opening a thread, or removing its environment, closes them.
  const openToasts = new Map<string, Array<ToastId>>();
  const forgetToast = (key: string, toastId: ToastId) => {
    const remaining = (openToasts.get(key) ?? []).filter((id) => id !== toastId);
    if (remaining.length === 0) openToasts.delete(key);
    else openToasts.set(key, remaining);
  };
  const closeToasts = (shouldClose: (key: string) => boolean) => {
    for (const [key, toastIds] of openToasts) {
      if (!shouldClose(key)) continue;
      for (const toastId of toastIds) toastManager.close(toastId);
      openToasts.delete(key);
    }
  };
  const activeThread = () =>
    (router.state.matches.at(-1)?.params ?? {}) as {
      environmentId?: EnvironmentId;
      threadId?: ThreadId;
    };
  const routeKey = () => {
    const { environmentId, threadId } = activeThread();
    return environmentId && threadId ? threadKey({ environmentId, threadId }) : null;
  };
  const focusedKey = () =>
    document.visibilityState === "visible" && document.hasFocus() ? routeKey() : null;
  const effectiveVisitedAt = (
    ref: { environmentId: EnvironmentId; threadId: ThreadId },
    thread: EnvironmentThreadShell,
    visits = useUiStateStore.getState().threadLastVisitedAtById,
  ) =>
    resolveThreadLastVisitedAt(
      thread.lastVisitedAt,
      thread.lastVisitedAt === undefined ? visits[scopedThreadKey(ref)] : undefined,
    );
  const closeNotifications = (matches: (key: string) => boolean) => {
    for (const [tag, { key, notification }] of openNotifications) {
      if (!matches(key)) continue;
      notification.close();
      openNotifications.delete(tag);
    }
  };
  const dismiss = (matches: (key: string) => boolean) => {
    closeToasts(matches);
    closeNotifications(matches);
    for (const key of unopenedNotified.keys()) if (matches(key)) unopenedNotified.delete(key);
  };
  const hiddenFilter = () => {
    const hidden = registry.get(environmentThreadShells.hiddenThreadKeysAtom);
    const live = registry.get(environmentThreadShells.anyEnvironmentHidingAtom)
      ? new Set(registry.get(environmentThreadShells.threadRefsAtom).map(threadKey))
      : null;
    return (key: string) => hidden.has(key) || (live !== null && !live.has(key));
  };
  const markSeen = (
    ref: { environmentId: EnvironmentId; threadId: ThreadId },
    thread: EnvironmentThreadShell,
  ) => {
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
  const openThread = () => {
    const { environmentId, threadId } = activeThread();
    if (environmentId && threadId) {
      const ref = { environmentId, threadId };
      const key = threadKey(ref);
      dismiss((other) => other === key);
      const entry = watched.get(environmentId);
      const state = entry?.previous.get(threadId);
      if (entry && state) {
        markSeen(ref, state.thread);
        if (state.settled && entry.gate.hasPendingRelease(threadId)) {
          seenPendingRelease.set(key, state.completedAt ?? runTime(state.thread));
        }
      }
    }
    syncBadge();
  };
  const closeHiddenPending = () => {
    dismiss(hiddenFilter());
    syncBadge();
  };

  const present = (
    environmentId: EnvironmentId,
    state: NotificationState,
    kind: ThreadNotificationKind,
    title: string,
    body: string,
  ) => {
    const { thread, status } = state;
    const key = threadKey({ environmentId, threadId: thread.id });
    const { notificationMode: mode, inAppNotificationsEnabled } = getClientSettings();
    const active = activeThread();
    if (hasNotificationSound(mode)) {
      void playNotificationSound(kind, () =>
        hasNotificationSound(getClientSettings().notificationMode),
      );
    }
    if (
      inAppNotificationsEnabled &&
      document.visibilityState === "visible" &&
      document.hasFocus() &&
      (active.environmentId !== environmentId || active.threadId !== thread.id)
    ) {
      const toastId: ToastId = toastManager.add({
        onRemove: (): void => forgetToast(key, toastId),
        type: kind === "completion" ? "success" : status === "failed" ? "error" : "warning",
        title,
        description: body,
        data: {
          hideCopyButton: true,
          leadingIcon:
            kind === "completion" ? (
              <CircleCheckIcon aria-hidden className="size-4 text-success-foreground" />
            ) : status === "approval" ? (
              <ShieldQuestionIcon aria-hidden className="size-4 text-warning-foreground" />
            ) : status === "limited" ? (
              <CircleAlertIcon aria-hidden className="size-4 text-warning-foreground" />
            ) : status === "failed" ? (
              <CircleAlertIcon aria-hidden className="size-4 text-destructive-foreground" />
            ) : (
              <MessageCircleQuestionIcon aria-hidden className="size-4 text-info-foreground" />
            ),
        },
        actionProps: {
          children: m(msg("Open thread")),
          onClick: () => {
            toastManager.close(toastId);
            forgetToast(key, toastId);
            void router.navigate({
              to: "/$environmentId/$threadId",
              params: { environmentId, threadId: thread.id },
            });
          },
        },
      });
      openToasts.set(key, [...(openToasts.get(key) ?? []), toastId]);
      return;
    }
    if (
      !hasDesktopNotifications(mode) ||
      (document.visibilityState === "visible" && document.hasFocus()) ||
      typeof Notification === "undefined" ||
      Notification.permission !== "granted"
    )
      return;
    try {
      const notification = new Notification(title, {
        body,
        tag: threadNotificationTag(environmentId, thread.id),
        silent: true,
        // Windows drops clicks after a toast moves into Notification Center.
        requireInteraction: kind === "completion" && isWindowsPlatform(navigator.platform),
      });
      openNotifications.get(notification.tag)?.notification.close();
      openNotifications.set(notification.tag, { key, notification });
      const forget = () => {
        if (openNotifications.get(notification.tag)?.notification === notification)
          openNotifications.delete(notification.tag);
      };
      notification.addEventListener("close", forget);
      notification.addEventListener("click", () => {
        forget();
        notification.close();
        window.focus();
        void window.desktopBridge?.revealWindow().catch(() => undefined);
        void router.navigate({
          to: "/$environmentId/$threadId",
          params: { environmentId, threadId: thread.id },
        });
      });
    } catch {
      // Some browsers expose Notification but reject desktop presentation.
    }
  };

  const presentSubagent = (
    environmentId: EnvironmentId,
    state: NotificationState,
    kind: ThreadNotificationKind,
  ) => {
    if (!getClientSettings().subagentCompletionNotificationsEnabled) return;
    if (hiddenFilter()(threadKey({ environmentId, threadId: state.thread.id }))) return;
    let parentTitle = "";
    for (const { parent } of ancestors(watched, environmentId, state.raw)) {
      parentTitle = parent?.title.trim() || parentTitle;
    }
    const title = kind === "completion" ? m(msg("Subagent completed")) : m(msg("Subagent failed"));
    const body = parentTitle ? `${parentTitle} · ${state.thread.title}` : state.thread.title;
    present(environmentId, state, kind, title, body);
  };

  const presentTopLevel = (
    environmentId: EnvironmentId,
    state: NotificationState,
    kind: ThreadNotificationKind,
  ) => {
    const { thread, status } = state;
    const ref = { environmentId, threadId: thread.id };
    const key = threadKey(ref);
    if (hiddenFilter()(key)) return;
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
          return;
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
    const title =
      kind === "completion"
        ? hasPlan(thread)
          ? m(msg("Plan ready"))
          : m(msg("Thread completed"))
        : status === "approval"
          ? m(msg("Approval needed"))
          : status === "limited"
            ? m(msg("Usage limit reached"))
            : status === "failed"
              ? m(msg("Thread failed"))
              : status === "request"
                ? m(msg("Guest request"))
                : m(msg("Input needed"));
    present(environmentId, state, kind, title, thread.title);
    if (kind === "completion") syncBadge();
  };

  let liveAncestorKeys = new Set<string>();
  let reviewedAncestors = new Map<string, "user_input" | null>();
  const observeThreads = (
    environmentId: EnvironmentId,
    entry: WatchedEnvironment,
    threads: ReadonlyArray<OrchestrationV2ThreadShell>,
  ) => {
    const next = new Map<ThreadId, NotificationState>();
    const nextSubagents = new Map<ThreadId, NotificationState>();
    // A parent here also hears of what its tasks on linked environments ask.
    const subagentRequests = registry.get(
      environmentThreadShells.pendingSubagentRequestsAtom(environmentId),
    );
    const delegatedUnderParent = registry.get(environmentThreadShells.delegatedUnderParentAtom);
    const active = focusedKey();
    const changed: Array<
      [NotificationState | undefined, NotificationState, WatchedEnvironment["gate"]]
    > = [];
    for (const rawThread of threads) {
      if (rawThread.deletedAt !== null) continue;
      const ref = { environmentId, threadId: rawThread.id };
      const subagent = isShownUnderParent(ref, rawThread.lineage, delegatedUnderParent);
      if (subagent && !isSubagent(rawThread)) continue;
      const target = subagent ? nextSubagents : next;
      const prior = (subagent ? entry.previousSubagents : entry.previous).get(rawThread.id);
      const key = threadKey(ref);
      let subagentRequest = subagent ? null : (subagentRequests.get(rawThread.id) ?? null);
      if (subagentRequest === "approval" && reviewedAncestors.has(key)) {
        subagentRequest = reviewedAncestors.get(key) ?? null;
      }
      const held = liveAncestorKeys.has(key) || backgroundHeld(rawThread);
      if (
        !entry.reconnecting &&
        prior?.raw === rawThread &&
        prior.held === held &&
        prior.subagentRequest === subagentRequest
      ) {
        target.set(rawThread.id, prior);
        continue;
      }
      const thread = presentThreadShell(environmentId, rawThread, subagentRequest);
      let status = resolveSidebarThreadStatus(thread);
      if (status === "ready" && thread.latestRun?.status === "failed") status = "failed";
      const needsAttention = subagent
        ? status === "failed"
        : status === "input" ||
          status === "request" ||
          status === "approval" ||
          status === "failed" ||
          status === "limited";
      const requestId =
        !subagent && needsAttention && thread.pendingApprovalParentReviewStatus !== "reviewing"
          ? resolveBackgroundThreadRequest(thread).requestId
          : null;
      // Queued messages become the latest run while a request stays pending, so a request
      // with an id is keyed by that id alone and announces once.
      const attention = !needsAttention
        ? null
        : requestId !== null
          ? `${status}:${requestId}`
          : `${thread.latestRun?.runId ?? ""}:${status}`;
      const completed = status === "ready" && thread.latestRun?.status === "completed";
      const settled = completed && !monitorHoldsWakeCompletion(rawThread) && !held;
      const parsedCompletedAt = Date.parse(thread.latestRun?.completedAt ?? "");
      const completedAt = Number.isFinite(parsedCompletedAt) ? parsedCompletedAt : null;
      const state = {
        held,
        latestRunId: rawThread.latestRunId,
        raw: rawThread,
        subagentRequest,
        thread,
        status,
        attention,
        requestId,
        settled,
        completedAt: settled ? completedAt : null,
        backgroundWake: rawThread.latestRunBackgroundWake === true,
      };
      if (!subagent) {
        const newRun = prior?.latestRunId !== state.latestRunId;
        if (thread.archivedAt !== null || isChildRunLive(rawThread) || newRun) {
          unopenedNotified.delete(key);
          locallySeenAt.delete(key);
          seenPendingRelease.delete(key);
        } else if (!settled || held) {
          seenPendingRelease.delete(key);
        }
        if (
          active === key &&
          thread.archivedAt === null &&
          ((settled && (!prior?.settled || prior.completedAt !== completedAt || newRun)) ||
            (status === "failed" && (prior?.status !== "failed" || newRun)))
        ) {
          markSeen(ref, thread);
        }
      }
      target.set(thread.id, state);
      changed.push([prior, state, subagent ? entry.subagentGate : entry.gate]);
    }
    for (const threadId of entry.previous.keys()) {
      if (next.has(threadId)) continue;
      const key = threadKey({ environmentId, threadId });
      unopenedNotified.delete(key);
      locallySeenAt.delete(key);
      seenPendingRelease.delete(key);
    }
    entry.reconnecting = false;
    entry.previous = next;
    entry.previousSubagents = nextSubagents;
    entry.subagentGate.retain(new Set(nextSubagents.keys()));
    entry.gate.retain(new Set(next.keys()));
    const now = Date.now();
    const subagentEnabled = getClientSettings().subagentCompletionNotificationsEnabled;
    for (const [prior, state, gate] of changed) {
      gate.observe(state.thread.id, prior, state, {
        archived: state.thread.archivedAt !== null,
        quiet:
          state.raw.latestRunStopRequested === true ||
          (gate === entry.subagentGate && !subagentEnabled),
        snoozed: isSnoozedForNotification(state.thread, state.completedAt, now),
      });
      if (
        gate === entry.gate &&
        active === threadKey({ environmentId, threadId: state.thread.id }) &&
        state.settled &&
        entry.gate.hasPendingRelease(state.thread.id)
      ) {
        seenPendingRelease.set(active, state.completedAt ?? runTime(state.thread));
      }
    }
  };

  let syncingEnvironments = false;
  const refresh = () => {
    if (syncingEnvironments) return;
    const live = new Set<string>();
    const reviewing = new Map<string, "user_input" | null>();
    const manual = new Map<string, PendingSubagentRequest>();
    for (const [environmentId, entry] of watched) {
      for (const child of entry.threads ?? []) {
        if (child.archivedAt !== null || child.deletedAt !== null) continue;
        const sideChat = child.lineage.sideChat === true;
        const subagent = isSubagent(child);
        if (!sideChat && !subagent) continue;
        const running = isChildRunLive(child);
        const held = subagent && (running || (child.status !== "failed" && backgroundHeld(child)));
        const request =
          sideChat || (running && !isProviderNativeSubagentThread(child))
            ? child.pendingRuntimeRequest
            : null;
        if (!held && !request) continue;
        for (const { key } of ancestors(watched, environmentId, child)) {
          if (held) live.add(key);
          if (!request || request.kind === "auth_refresh") continue;
          if (request.kind === "user_input") {
            if ((sideChat || request.userOnly) && !manual.has(key)) manual.set(key, "user_input");
          } else if (request.parentReviewStatus === "reviewing") reviewing.set(key, null);
          else manual.set(key, "approval");
        }
      }
    }
    // The roll-up only says "approval". Preserve siblings that still need a person.
    for (const key of reviewing.keys()) {
      if (manual.get(key) === "approval") reviewing.delete(key);
      else if (manual.has(key)) reviewing.set(key, "user_input");
    }
    for (const [key, request] of reviewedAncestors)
      if (reviewing.get(key) !== request) dirty.add(parseThreadKey(key).environmentId);
    for (const [key, request] of reviewing)
      if (reviewedAncestors.get(key) !== request) dirty.add(parseThreadKey(key).environmentId);
    reviewedAncestors = reviewing;
    for (const key of liveAncestorKeys)
      if (!live.has(key)) dirty.add(parseThreadKey(key).environmentId);
    for (const key of live)
      if (!liveAncestorKeys.has(key)) dirty.add(parseThreadKey(key).environmentId);
    liveAncestorKeys = live;
    for (const environmentId of dirty) {
      const entry = watched.get(environmentId);
      if (entry?.threads) observeThreads(environmentId, entry, entry.threads);
    }
    dirty.clear();
    syncBadge();
  };

  const watchEnvironment = (environmentId: EnvironmentId) => {
    const entry: WatchedEnvironment = {
      threads: null,
      threadsById: new Map(),
      previousSubagents: new Map(),
      subagentGate: createThreadNotificationGate<ThreadId>((threadId, kind) => {
        const state = entry.previousSubagents.get(threadId);
        if (state) presentSubagent(environmentId, state, kind);
      }),
      previous: new Map(),
      reconnecting: false,
      unsubscribe: () => {},
      gate: createThreadNotificationGate<ThreadId>((threadId, kind) => {
        const state = entry.previous.get(threadId);
        if (state) presentTopLevel(environmentId, state, kind);
      }),
    };
    watched.set(environmentId, entry);
    const reobserve = () => {
      dirty.add(environmentId);
      refresh();
    };
    const unsubscribeShell = registry.subscribe(
      environmentShell.stateValueAtom(environmentId),
      (shell) => {
        entry.threads =
          shell.status === "live" && Option.isSome(shell.snapshot)
            ? shell.snapshot.value.threads
            : null;
        entry.threadsById.clear();
        if (entry.threads !== null) {
          for (const thread of entry.threads) entry.threadsById.set(thread.id, thread);
        } else {
          entry.reconnecting = true;
          entry.gate.pause();
          entry.subagentGate.pause();
        }
        reobserve();
      },
      { immediate: true },
    );
    const unsubscribeRequests = registry.subscribe(
      environmentThreadShells.pendingSubagentRequestsAtom(environmentId),
      reobserve,
    );
    const unsubscribeDelegated = registry.subscribe(
      environmentThreadShells.delegatedUnderParentAtom,
      reobserve,
    );
    entry.unsubscribe = () => {
      unsubscribeShell();
      unsubscribeRequests();
      unsubscribeDelegated();
      entry.gate.clear();
      entry.subagentGate.clear();
    };
  };

  const syncEnvironments = () => {
    const { notificationMode, inAppNotificationsEnabled } = getClientSettings();
    const enabled = notificationMode !== "off" || inAppNotificationsEnabled;
    syncingEnvironments = true;
    const environmentIds = enabled ? registry.get(environmentSummaries.environmentIdsAtom) : [];
    const activeIds = new Set(environmentIds);
    for (const [environmentId, entry] of watched) {
      if (activeIds.has(environmentId)) continue;
      entry.unsubscribe();
      watched.delete(environmentId);
    }
    for (const environmentId of environmentIds) {
      if (!watched.has(environmentId)) watchEnvironment(environmentId);
    }
    const removed = (key: string) => !activeIds.has(parseThreadKey(key).environmentId);
    dismiss(removed);
    for (const key of locallySeenAt.keys()) if (removed(key)) locallySeenAt.delete(key);
    for (const key of seenPendingRelease.keys()) if (removed(key)) seenPendingRelease.delete(key);
    syncingEnvironments = false;
    refresh();
  };

  // Listeners that only exist for some notification modes, rebuilt when the mode changes.
  let appliedMode: ClientSettings["notificationMode"] | null = null;
  let stopModeListeners = () => {};
  const applyMode = () => {
    const nextMode = getClientSettings().notificationMode;
    if (nextMode === appliedMode) return;
    appliedMode = nextMode;
    stopModeListeners();
    const stops: Array<() => void> = [];
    if (hasDesktopNotifications(nextMode)) {
      const onFocus = () => {
        if (focusedKey() !== null) openThread();
        else syncBadge();
      };
      window.addEventListener("focus", onFocus);
      window.addEventListener("blur", syncBadge);
      document.addEventListener("visibilitychange", onFocus);
      stops.push(() => {
        window.removeEventListener("focus", onFocus);
        window.removeEventListener("blur", syncBadge);
        document.removeEventListener("visibilitychange", onFocus);
      });
    } else {
      closeNotifications(() => true);
    }
    if (hasNotificationSound(nextMode)) {
      document.addEventListener("pointerdown", unlockNotificationAudio);
      document.addEventListener("keydown", unlockNotificationAudio);
      stops.push(() => {
        document.removeEventListener("pointerdown", unlockNotificationAudio);
        document.removeEventListener("keydown", unlockNotificationAudio);
      });
    }
    stopModeListeners = () => {
      for (const stop of stops) stop();
    };
  };

  const onSettings = () => {
    applyMode();
    syncEnvironments();
  };
  const unsubscribeSettings = subscribeClientSettings(onSettings);
  const unsubscribeEnvironmentIds = registry.subscribe(
    environmentSummaries.environmentIdsAtom,
    syncEnvironments,
  );
  const unsubscribeHidden = [
    registry.subscribe(environmentThreadShells.hiddenThreadKeysAtom, closeHiddenPending),
    registry.subscribe(environmentThreadShells.anyEnvironmentHidingAtom, closeHiddenPending),
    registry.subscribe(environmentThreadShells.threadRefsAtom, closeHiddenPending),
  ];
  const unsubscribeRoute = router.subscribe("onResolved", openThread);
  const unsubscribeVisits = useUiStateStore.subscribe((state, previous) => {
    if (state.threadLastVisitedAtById !== previous.threadLastVisitedAtById) syncBadge();
  });
  onSettings();

  return () => {
    unsubscribeSettings();
    unsubscribeEnvironmentIds();
    for (const unsubscribe of unsubscribeHidden) unsubscribe();
    unsubscribeRoute();
    unsubscribeVisits();
    for (const entry of watched.values()) entry.unsubscribe();
    watched.clear();
    stopModeListeners();
    dismiss(() => true);
    syncBadge();
  };
}
