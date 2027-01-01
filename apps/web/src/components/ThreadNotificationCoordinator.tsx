import { msg } from "gt-react";
import { m } from "../i18n/messages";
import {
  type EnvironmentThreadShell,
  type PendingSubagentRequest,
  presentThreadShell,
} from "@coop-code/client-runtime/state/models";
import { isShownUnderParent } from "@coop-code/client-runtime/state/threads";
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

import { getClientSettings, subscribeClientSettings } from "../hooks/useSettings";
import { environmentSummaries } from "../state/presentation";
import { environmentShell } from "../state/shell";
import { environmentThreadShells } from "../state/threads";
import {
  hasDesktopNotifications,
  hasNotificationSound,
  unlockNotificationAudio,
} from "../threadNotifications";
import { resolveBackgroundThreadRequest } from "./backgroundThreadAnnouncement";
import { useUiStateStore } from "../uiStateStore";
import { resolveSidebarThreadStatus, type SidebarThreadStatus } from "./Sidebar.logic";
import {
  createThreadNotificationGate,
  isSnoozedForNotification,
  type ThreadNotificationKind,
  type ThreadNotificationObservation,
} from "./ThreadNotificationCoordinator.logic";
import { createThreadNotificationBadge, hasPlan } from "./threadNotificationBadge";
import { createThreadNotificationPresentation } from "./threadNotificationPresentation";

interface NotificationState extends ThreadNotificationObservation {
  readonly held: boolean;
  readonly raw: OrchestrationV2ThreadShell;
  readonly subagentRequest: PendingSubagentRequest | null;
  readonly thread: EnvironmentThreadShell;
  readonly status: SidebarThreadStatus;
}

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
  const watched = new Map<EnvironmentId, WatchedEnvironment>();
  const dirty = new Set<EnvironmentId>();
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
  const hiddenFilter = () => {
    const hidden = registry.get(environmentThreadShells.hiddenThreadKeysAtom);
    const live = registry.get(environmentThreadShells.anyEnvironmentHidingAtom)
      ? new Set(registry.get(environmentThreadShells.threadRefsAtom).map(threadKey))
      : null;
    return (key: string) => hidden.has(key) || (live !== null && !live.has(key));
  };
  const badge = createThreadNotificationBadge({
    watched,
    dirty,
    focusedKey,
    routeKey,
    hiddenFilter,
  });
  const { syncBadge } = badge;
  const { present, dismiss, dismissThread, closeNotifications, dispose } =
    createThreadNotificationPresentation(registry, router, focusedKey, badge.dismiss);
  const openThread = () => {
    const { environmentId, threadId } = activeThread();
    if (environmentId && threadId) {
      const ref = { environmentId, threadId };
      dismissThread(ref);
      badge.markOpened(ref);
    }
    syncBadge();
  };
  const closeHiddenPending = () => {
    dismiss(hiddenFilter());
    syncBadge();
  };

  const presentSubagent = (
    environmentId: EnvironmentId,
    state: NotificationState,
    kind: ThreadNotificationKind,
  ) => {
    if (!getClientSettings().subagentCompletionNotificationsEnabled) return;
    const ref = { environmentId, threadId: state.thread.id };
    if (hiddenFilter()(threadKey(ref))) return;
    let parentTitle = "";
    for (const { parent } of ancestors(watched, environmentId, state.raw)) {
      parentTitle = parent?.title.trim() || parentTitle;
    }
    const title = kind === "completion" ? m(msg("Subagent completed")) : m(msg("Subagent failed"));
    const body = parentTitle ? `${parentTitle} · ${state.thread.title}` : state.thread.title;
    present({ ref, kind, title, body, status: state.status, plan: hasPlan(state.thread) });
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
    if (!badge.recordNotification(ref, state, kind)) return;
    const plan = hasPlan(thread);
    const title =
      kind === "completion"
        ? plan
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
    present({ ref, kind, title, body: thread.title, status, plan });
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
        badge.observe(ref, state, prior, {
          key,
          focused: active === key,
          running: isChildRunLive(rawThread),
        });
      }
      target.set(thread.id, state);
      changed.push([prior, state, subagent ? entry.subagentGate : entry.gate]);
    }
    // Only a live snapshot can retire notifications. A reconnect temporarily has no threads.
    const retired = new Set<string>();
    for (const previous of [entry.previous, entry.previousSubagents]) {
      for (const [threadId, prior] of previous) {
        const current = next.get(threadId) ?? nextSubagents.get(threadId);
        const retiredNow =
          !current || (prior.thread.archivedAt === null && current.thread.archivedAt !== null);
        const leftTopLevel = previous === entry.previous && !next.has(threadId);
        if (!retiredNow && !leftTopLevel) continue;
        const key = threadKey({ environmentId, threadId });
        if (previous === entry.previous) badge.forget(key);
        if (retiredNow) retired.add(key);
      }
    }
    if (retired.size > 0) dismiss((key) => retired.has(key));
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
        badge.rememberPending(active, state);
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
    badge.removeEnvironments(removed);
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
    dispose();
    dismiss(() => true);
    syncBadge();
  };
}
