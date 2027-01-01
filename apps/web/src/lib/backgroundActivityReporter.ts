import { type ConnectionTarget, EnvironmentRegistry } from "@coop-code/client-runtime/connection";
import { isLoopbackHostname } from "@coop-code/shared/hostClassification";
import {
  EnvironmentRpcSubscriptionObserver,
  request,
  type EnvironmentRpcSubscriptionObservation,
} from "@coop-code/client-runtime/rpc";
import {
  type BackgroundScope,
  type ClientActivityReportInput,
  type EnvironmentId,
  WS_METHODS,
} from "@coop-code/contracts";
import * as Clock from "effect/Clock";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";

import { randomUUID } from "./utils";

const CLIENT_ID_STORAGE_KEY = "coop.backgroundActivity.clientId";
const REPORT_INTERVAL_MS = 25_000;
// Shorter than the interval, so a report that never settles cannot hold up the next one.
const REPORT_TIMEOUT_MS = 15_000;
const LEASE_TTL_MS = 45_000;
const RECENT_INTERACTION_WINDOW_MS = LEASE_TTL_MS;
const BASELINE_SCOPES: ReadonlyArray<BackgroundScope> = [{ type: "provider-status" }];

interface RetainedScope {
  readonly environmentId: EnvironmentId;
  readonly scope: BackgroundScope;
  refCount: number;
}

const retainedScopes = new Map<string, RetainedScope>();
const retainedScopeListeners = new Set<() => void>();

function notifyRetainedScopesChanged(): void {
  for (const listener of retainedScopeListeners) {
    try {
      listener();
    } catch {}
  }
}

function stableScopeKey(environmentId: EnvironmentId, scope: BackgroundScope): string {
  switch (scope.type) {
    case "server-config":
    case "diagnostics":
      return JSON.stringify([environmentId, scope.type]);
    case "provider-status":
      return JSON.stringify([environmentId, scope.type, scope.instanceId ?? null]);
    case "vcs-status":
    case "git-refs":
      return JSON.stringify([environmentId, scope.type, scope.cwd]);
    case "thread":
      return JSON.stringify([environmentId, scope.type, scope.threadId]);
  }
}

function getClientId(): string {
  try {
    const existing = window.localStorage.getItem(CLIENT_ID_STORAGE_KEY);
    if (existing) return existing;
    const next = randomUUID();
    window.localStorage.setItem(CLIENT_ID_STORAGE_KEY, next);
    return next;
  } catch {
    return "ephemeral-browser-client";
  }
}

function isWindowVisible(): boolean {
  return (
    document.visibilityState === "visible" &&
    window.desktopBridge?.getWindowHiddenState?.() !== true
  );
}

function resolveClientKind(): ClientActivityReportInput["clientKind"] {
  return window.desktopBridge ? "desktop-renderer" : "web";
}

function wasRecentlyInteracted(lastInteractionAtMs: number, observedAtMs: number): boolean {
  return (
    lastInteractionAtMs <= observedAtMs &&
    observedAtMs - lastInteractionAtMs <= RECENT_INTERACTION_WINDOW_MS
  );
}

function createActivityReport(
  environmentId: EnvironmentId,
  lastInteractionAtMs: number,
  observedAtMs: number,
): ClientActivityReportInput {
  const scopes = [...BASELINE_SCOPES];
  for (const entry of retainedScopes.values()) {
    if (entry.environmentId === environmentId) {
      scopes.push(entry.scope);
    }
  }
  return {
    environmentId,
    clientId: getClientId(),
    clientKind: resolveClientKind(),
    visible: isWindowVisible(),
    focused: document.hasFocus(),
    recentlyInteracted: wasRecentlyInteracted(lastInteractionAtMs, observedAtMs),
    appState: isWindowVisible() ? "active" : "background",
    scopes,
    ttlMs: LEASE_TTL_MS,
    observedAt: DateTime.makeUnsafe(observedAtMs),
  };
}

function scopeForSubscription(
  observation: EnvironmentRpcSubscriptionObservation,
): BackgroundScope | null {
  if (observation.method !== WS_METHODS.subscribeVcsStatus) {
    return null;
  }
  const input = observation.input as { readonly cwd?: unknown; readonly includeRemote?: unknown };
  if (input.includeRemote === false) return null;
  return typeof input.cwd === "string" ? { type: "vcs-status", cwd: input.cwd } : null;
}

function retainBackgroundScope(environmentId: EnvironmentId, scope: BackgroundScope): () => void {
  const key = stableScopeKey(environmentId, scope);
  const existing = retainedScopes.get(key);
  if (existing) {
    existing.refCount += 1;
  } else {
    retainedScopes.set(key, { environmentId, scope, refCount: 1 });
    notifyRetainedScopesChanged();
  }

  return () => {
    const current = retainedScopes.get(key);
    if (!current) return;
    current.refCount -= 1;
    if (current.refCount <= 0) {
      retainedScopes.delete(key);
      notifyRetainedScopesChanged();
    }
  };
}

export function observeBackgroundActivitySubscription(
  observation: EnvironmentRpcSubscriptionObservation,
): Effect.Effect<Effect.Effect<void>> {
  const scope = scopeForSubscription(observation);
  if (scope === null) {
    return Effect.succeed(Effect.void);
  }
  return Effect.sync(() => {
    const release = retainBackgroundScope(observation.environmentId as EnvironmentId, scope);
    return Effect.sync(release);
  });
}

export function retainedBackgroundScopes(
  environmentId: EnvironmentId,
): ReadonlyArray<BackgroundScope> {
  return Array.from(retainedScopes.values(), (entry) =>
    entry.environmentId === environmentId ? entry.scope : null,
  ).filter((scope): scope is BackgroundScope => scope !== null);
}

export interface ActivityRegistryEntry {
  readonly target?: ConnectionTarget | undefined;
  readonly enabled?: boolean | undefined;
}

function isEntryEnabled(entry: ActivityRegistryEntry | undefined): boolean {
  return entry?.enabled !== false;
}

export function isLoopbackPrimaryTarget(target: ConnectionTarget | undefined): boolean {
  if (target?._tag !== "PrimaryConnectionTarget") {
    return false;
  }
  const wsHost = URL.parse(target.wsBaseUrl)?.hostname ?? "";
  const httpHost = URL.parse(target.httpBaseUrl)?.hostname ?? "";
  return isLoopbackHostname(wsHost) && isLoopbackHostname(httpHost);
}

export function entryRequiresForcedLeaseRenewal(entry: ActivityRegistryEntry | undefined): boolean {
  if (!isEntryEnabled(entry)) {
    return false;
  }
  return !isLoopbackPrimaryTarget(entry?.target);
}

function shouldReportEnvironmentOnActivity(input: {
  readonly entry: ActivityRegistryEntry | undefined;
  readonly renew: boolean;
  readonly lastInteractionAtMs: number;
  readonly observedAtMs: number;
  readonly visible: boolean;
}): boolean {
  if (!isEntryEnabled(input.entry)) {
    return false;
  }
  if (!input.renew) {
    return true;
  }
  if (entryRequiresForcedLeaseRenewal(input.entry)) {
    return true;
  }
  return input.visible && wasRecentlyInteracted(input.lastInteractionAtMs, input.observedAtMs);
}

export function nextActivityRenewalDelayMs(input: {
  readonly entries: ReadonlyMap<EnvironmentId, ActivityRegistryEntry>;
  readonly lastInteractionAtMs: number;
  readonly nowMs: number;
  readonly lastRenewalAtMs: number;
  readonly visible: boolean;
}): number | null {
  let hasEnabledLocal = false;
  let needsForcedRenewal = false;
  for (const entry of input.entries.values()) {
    if (!isEntryEnabled(entry)) {
      continue;
    }
    if (entryRequiresForcedLeaseRenewal(entry)) {
      needsForcedRenewal = true;
      break;
    }
    hasEnabledLocal = true;
  }

  const nextDueAtMs = input.lastRenewalAtMs + REPORT_INTERVAL_MS;
  const delayMs = Math.max(1, nextDueAtMs - input.nowMs);

  if (needsForcedRenewal) {
    return delayMs;
  }
  if (!hasEnabledLocal || !input.visible) {
    return null;
  }
  const scheduledFireAtMs = input.nowMs + delayMs;
  return wasRecentlyInteracted(input.lastInteractionAtMs, scheduledFireAtMs) ? delayMs : null;
}

export const layerObserver = Layer.succeed(
  EnvironmentRpcSubscriptionObserver,
  EnvironmentRpcSubscriptionObserver.of({
    observe: observeBackgroundActivitySubscription,
  }),
);

export const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    if (typeof window === "undefined" || typeof document === "undefined") {
      return;
    }

    const registry = yield* EnvironmentRegistry.EnvironmentRegistry;
    const clock = yield* Clock.Clock;
    const reportRequests = yield* Queue.sliding<void>(1);
    const renewalWakeups = yield* Queue.sliding<void>(1);
    let pendingImmediateReport = false;
    let renewalParked = false;
    let lastInteractionAtMs = clock.currentTimeMillisUnsafe();
    let lastRenewalAtMs = lastInteractionAtMs;
    const wakeRenewal = () => Queue.offerUnsafe(renewalWakeups, undefined);
    const requestReport = () => {
      pendingImmediateReport = true;
      lastRenewalAtMs = clock.currentTimeMillisUnsafe();
      Queue.offerUnsafe(reportRequests, undefined);
    };
    const requestRenewal = () => Queue.offerUnsafe(reportRequests, undefined);
    const onVisibilityChange = () => {
      requestReport();
      wakeRenewal();
    };
    const recordInteraction = () => {
      const observedAtMs = clock.currentTimeMillisUnsafe();
      const wasRecent = wasRecentlyInteracted(lastInteractionAtMs, observedAtMs);
      lastInteractionAtMs = observedAtMs;
      if (!wasRecent) {
        requestReport();
        wakeRenewal();
      } else if (renewalParked) {
        wakeRenewal();
      }
    };
    const passiveListenerOptions = { passive: true } as const;

    const report = Effect.fn("web.backgroundActivity.report")(function* (renew: boolean) {
      const observedAtMs = yield* Clock.currentTimeMillis;
      const entries = yield* SubscriptionRef.get(registry.entries);
      const visible = isWindowVisible();
      const targetIds = Array.from(entries.entries())
        .filter(([, entry]) =>
          shouldReportEnvironmentOnActivity({
            entry,
            renew,
            lastInteractionAtMs,
            observedAtMs,
            visible,
          }),
        )
        .map(([id]) => id);
      if (targetIds.length === 0) {
        return;
      }
      yield* Effect.forEach(
        targetIds,
        (environmentId) =>
          registry
            .run(
              environmentId,
              request(
                WS_METHODS.serverReportClientActivity,
                createActivityReport(environmentId, lastInteractionAtMs, observedAtMs),
              ),
            )
            // Not `ignore`: tearing down an environment mid-request interrupts its report,
            // and an interrupt leaking out here would end the reporting loop for good.
            // The timeout covers a live connection that never answers, which would stall it.
            .pipe(Effect.timeout(`${REPORT_TIMEOUT_MS} millis`), Effect.ignoreCause),
        { concurrency: "unbounded", discard: true },
      );
    });

    yield* Effect.acquireRelease(
      Effect.sync(() => {
        retainedScopeListeners.add(requestReport);
        document.addEventListener("visibilitychange", onVisibilityChange);
        window.addEventListener("focus", requestReport);
        window.addEventListener("blur", requestReport);
        window.addEventListener("online", requestReport);
        window.addEventListener("pointermove", recordInteraction);
        window.addEventListener("keydown", recordInteraction);
        window.addEventListener("wheel", recordInteraction, passiveListenerOptions);
        window.addEventListener("touchstart", recordInteraction, passiveListenerOptions);
        return window.desktopBridge?.onWindowHiddenStateChange?.(onVisibilityChange);
      }),
      (stopWindowObserver) =>
        Effect.sync(() => {
          stopWindowObserver?.();
          retainedScopeListeners.delete(requestReport);
          document.removeEventListener("visibilitychange", onVisibilityChange);
          window.removeEventListener("focus", requestReport);
          window.removeEventListener("blur", requestReport);
          window.removeEventListener("online", requestReport);
          window.removeEventListener("pointermove", recordInteraction);
          window.removeEventListener("keydown", recordInteraction);
          window.removeEventListener("wheel", recordInteraction);
          window.removeEventListener("touchstart", recordInteraction);
        }),
    );

    yield* SubscriptionRef.changes(registry.entries).pipe(
      Stream.runForEach(() =>
        Effect.sync(() => {
          requestReport();
          wakeRenewal();
        }),
      ),
      Effect.forkScoped,
    );
    yield* Stream.fromQueue(reportRequests).pipe(
      Stream.debounce("250 millis"),
      Stream.runForEach(() => {
        const renew = !pendingImmediateReport;
        pendingImmediateReport = false;
        return report(renew);
      }),
      Effect.forkScoped,
    );
    yield* Effect.sync(requestReport);
    yield* Effect.gen(function* () {
      for (;;) {
        const nowMs = yield* Clock.currentTimeMillis;
        const entries = yield* SubscriptionRef.get(registry.entries);
        const delayMs = nextActivityRenewalDelayMs({
          entries,
          lastInteractionAtMs,
          nowMs,
          lastRenewalAtMs,
          visible: isWindowVisible(),
        });
        if (delayMs === null) {
          renewalParked = true;
          yield* Queue.take(renewalWakeups);
          renewalParked = false;
          continue;
        }
        renewalParked = false;
        const woke = yield* Queue.take(renewalWakeups).pipe(Effect.timeoutOption(delayMs));
        if (Option.isSome(woke)) {
          continue;
        }
        const firedAtMs = yield* Clock.currentTimeMillis;
        const currentEntries = yield* SubscriptionRef.get(registry.entries);
        const currentVisible = isWindowVisible();
        const hasCandidate = Array.from(currentEntries.values()).some((entry) =>
          shouldReportEnvironmentOnActivity({
            entry,
            renew: true,
            lastInteractionAtMs,
            observedAtMs: firedAtMs,
            visible: currentVisible,
          }),
        );
        lastRenewalAtMs = firedAtMs;
        if (hasCandidate) {
          requestRenewal();
        }
      }
    }).pipe(Effect.forkScoped);
  }),
);
