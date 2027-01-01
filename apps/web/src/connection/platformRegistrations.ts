import type {
  ConnectionAttemptError,
  PlatformConnectionRegistration,
} from "@coop-code/client-runtime/connection";
import {
  type DesktopBridge,
  type DesktopEnvironmentBootstrap,
  PRIMARY_LOCAL_ENVIRONMENT_ID,
} from "@coop-code/contracts";
import * as Clock from "effect/Clock";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Stream from "effect/Stream";
import {
  resolvePrimaryTarget,
  readPrimaryEnvironmentTarget,
  type PrimaryEnvironmentTarget,
} from "../environments/primary/target";
import { invalidateDesktopPrimaryBearerToken } from "../environments/primary/desktopAuth";
import { isLocalEnvironmentDisabled } from "../localEnvironment";

// Retry discovery when unresolved/failing; poll only when a desktop bridge lacks a topology event.
const PLATFORM_POLL_INTERVAL_MS = 3_000;
// Older bridges may leave a pending IPC call unresolved after a lost reply.
// Allow the native bridge to expire and remove its own request first.
const TOPOLOGY_READ_TIMEOUT_MS = 10_000;

type PlatformTopologyBridge = Pick<
  DesktopBridge,
  "readLocalEnvironmentBootstraps" | "onLocalEnvironmentBootstrapsChanged" | "onNativeResume"
>;

type BridgeBootstrapsRead =
  | {
      readonly _tag: "Success";
      readonly bootstraps: ReadonlyArray<DesktopEnvironmentBootstrap>;
    }
  | {
      readonly _tag: "Failure";
      readonly cause: unknown;
    };

async function readBridgeBootstrapsSafe(
  readBootstraps: () => Promise<readonly DesktopEnvironmentBootstrap[]>,
): Promise<BridgeBootstrapsRead> {
  try {
    return { _tag: "Success", bootstraps: await readBootstraps() };
  } catch (cause) {
    return { _tag: "Failure", cause };
  }
}

export function resolvePrimaryEnvironmentTargetFromBootstraps(
  bootstraps: ReadonlyArray<DesktopEnvironmentBootstrap>,
): PrimaryEnvironmentTargetRead {
  if (isLocalEnvironmentDisabled()) {
    return { _tag: "Success", target: null };
  }
  const primary = bootstraps.find((entry) => entry.id === PRIMARY_LOCAL_ENVIRONMENT_ID);
  return readPrimaryEnvironmentTargetResult(() => resolvePrimaryTarget(primary ?? null));
}

export function nextPlatformRegistrationDelayMs(input: {
  readonly primaryTopologyRead: PrimaryEnvironmentTargetRead;
  readonly cache: ReadonlyMap<string, CachedPlatformRegistration>;
  readonly nowEpochMs: number;
  readonly hasDesktopBridge: boolean;
  readonly hasTopologyChangeEvent: boolean;
}): number | null {
  if (input.primaryTopologyRead._tag === "Failure") {
    return PLATFORM_POLL_INTERVAL_MS;
  }
  if (input.primaryTopologyRead.target !== null && !input.cache.has(PRIMARY_LOCAL_ENVIRONMENT_ID)) {
    return PLATFORM_POLL_INTERVAL_MS;
  }
  if (input.primaryTopologyRead.target === null && input.hasDesktopBridge) {
    return PLATFORM_POLL_INTERVAL_MS;
  }
  if (input.hasDesktopBridge && !input.hasTopologyChangeEvent) {
    return PLATFORM_POLL_INTERVAL_MS;
  }
  let earliestRefreshAtEpochMs: number | undefined;
  for (const cached of input.cache.values()) {
    if (
      cached.refreshAtEpochMs !== undefined &&
      (earliestRefreshAtEpochMs === undefined || cached.refreshAtEpochMs < earliestRefreshAtEpochMs)
    ) {
      earliestRefreshAtEpochMs = cached.refreshAtEpochMs;
    }
  }
  if (earliestRefreshAtEpochMs !== undefined) {
    return earliestRefreshAtEpochMs > input.nowEpochMs
      ? earliestRefreshAtEpochMs - input.nowEpochMs
      : PLATFORM_POLL_INTERVAL_MS;
  }
  return null;
}

export interface CachedPlatformRegistration {
  readonly signature: string;
  readonly registration: PlatformConnectionRegistration;
  readonly expiresAtEpochMs?: number;
  readonly refreshAtEpochMs?: number;
  readonly bootstrapToken?: string;
}

export type PrimaryEnvironmentTargetRead =
  | {
      readonly _tag: "Success";
      readonly target: PrimaryEnvironmentTarget | null;
    }
  | {
      readonly _tag: "Failure";
      readonly cause: unknown;
    };

export function readPrimaryEnvironmentTargetResult(
  readTarget: () => PrimaryEnvironmentTarget | null = readPrimaryEnvironmentTarget,
): PrimaryEnvironmentTargetRead {
  try {
    return { _tag: "Success", target: readTarget() };
  } catch (cause) {
    return { _tag: "Failure", cause };
  }
}

export function primaryRegistrationToRetainAfterTopologyRead(
  previous: ReadonlyMap<string, CachedPlatformRegistration>,
  topologyRead: PrimaryEnvironmentTargetRead,
): CachedPlatformRegistration | undefined {
  return topologyRead._tag === "Failure" ? previous.get(PRIMARY_LOCAL_ENVIRONMENT_ID) : undefined;
}

export function canReuseCachedPlatformRegistration(
  cached: CachedPlatformRegistration,
  signature: string,
  nowEpochMs: number,
): boolean {
  return (
    cached.signature === signature &&
    (cached.refreshAtEpochMs === undefined || nowEpochMs < cached.refreshAtEpochMs)
  );
}

export interface PlatformRegistrationsStreamOptions {
  readonly readPrimaryTarget: () => PrimaryEnvironmentTargetRead;
  readonly loadPrimaryRegistration: (
    target: PrimaryEnvironmentTarget,
  ) => Effect.Effect<PlatformConnectionRegistration, ConnectionAttemptError>;
  readonly resolveBridge?: () => PlatformTopologyBridge | undefined;
}

const readPrimaryTopologyForPass = Effect.fnUntraced(function* (
  useAsyncBootstrapRead: boolean,
  bridge: PlatformTopologyBridge | undefined,
  readPrimaryTarget: () => PrimaryEnvironmentTargetRead,
): Effect.fn.Return<PrimaryEnvironmentTargetRead> {
  const readBootstraps = bridge?.readLocalEnvironmentBootstraps;
  if (useAsyncBootstrapRead && bridge !== undefined && typeof readBootstraps === "function") {
    const result = yield* Effect.promise(() =>
      readBridgeBootstrapsSafe(() => readBootstraps.call(bridge)),
    ).pipe(Effect.timeoutOption(TOPOLOGY_READ_TIMEOUT_MS));
    if (Option.isNone(result)) {
      return { _tag: "Failure", cause: new Error("Desktop topology read timed out.") };
    }
    const bootstrapRead = result.value;
    if (bootstrapRead._tag === "Failure") {
      return { _tag: "Failure", cause: bootstrapRead.cause };
    }
    return resolvePrimaryEnvironmentTargetFromBootstraps(bootstrapRead.bootstraps);
  }
  return readPrimaryTarget();
});

export function createPlatformRegistrationsStream(
  options: PlatformRegistrationsStreamOptions,
): Stream.Stream<ReadonlyArray<PlatformConnectionRegistration>> {
  const resolveBridge =
    options.resolveBridge ??
    (() => (typeof window !== "undefined" ? window.desktopBridge : undefined));

  return Stream.callback<ReadonlyArray<PlatformConnectionRegistration>>(
    (outputQueue) =>
      Effect.gen(function* () {
        const cacheRef = yield* Ref.make(new Map<string, CachedPlatformRegistration>());
        const wakeups = yield* Queue.sliding<void>(1);
        let pendingTopologyRefresh = false;
        let retryPending = false;

        const bridge = resolveBridge();
        const hasDesktopBridge = bridge !== undefined;
        const hasTopologyChangeEvent =
          typeof bridge?.onLocalEnvironmentBootstrapsChanged === "function";

        const wakeOnTopologyChange = () => {
          invalidateDesktopPrimaryBearerToken();
          pendingTopologyRefresh = true;
          Queue.offerUnsafe(wakeups, undefined);
        };
        const wakeIfRetrying = () => {
          if (retryPending) {
            Queue.offerUnsafe(wakeups, undefined);
          }
        };
        const wakeIfVisibleAndRetrying = () => {
          if (typeof document !== "undefined" && document.visibilityState === "visible") {
            wakeIfRetrying();
          }
        };

        yield* Effect.acquireRelease(
          Effect.sync(() => {
            const unsubscribeBootstraps =
              bridge?.onLocalEnvironmentBootstrapsChanged?.(wakeOnTopologyChange);
            const unsubscribeNativeResume = bridge?.onNativeResume?.(() => {
              wakeOnTopologyChange();
            });
            const hasWindowEvents =
              typeof window !== "undefined" && typeof window.addEventListener === "function";
            const hasDocumentEvents =
              typeof document !== "undefined" && typeof document.addEventListener === "function";
            if (hasWindowEvents) {
              window.addEventListener("online", wakeIfRetrying);
            }
            if (hasDocumentEvents) {
              document.addEventListener("visibilitychange", wakeIfVisibleAndRetrying);
            }
            return () => {
              unsubscribeBootstraps?.();
              unsubscribeNativeResume?.();
              if (hasWindowEvents) {
                window.removeEventListener("online", wakeIfRetrying);
              }
              if (hasDocumentEvents) {
                document.removeEventListener("visibilitychange", wakeIfVisibleAndRetrying);
              }
            };
          }),
          (cleanup) => Effect.sync(cleanup),
        );

        const runDiscoveryPass = Effect.fnUntraced(function* (useAsyncBootstrapRead: boolean) {
          const previous = yield* Ref.get(cacheRef);
          const nowEpochMs = yield* Clock.currentTimeMillis;
          const next = new Map<string, CachedPlatformRegistration>();
          const registrations: Array<PlatformConnectionRegistration> = [];

          const primaryTopologyRead = yield* readPrimaryTopologyForPass(
            useAsyncBootstrapRead,
            bridge,
            options.readPrimaryTarget,
          );
          const retainedPrimary = primaryRegistrationToRetainAfterTopologyRead(
            previous,
            primaryTopologyRead,
          );
          if (retainedPrimary !== undefined) {
            next.set(PRIMARY_LOCAL_ENVIRONMENT_ID, retainedPrimary);
            registrations.push(retainedPrimary.registration);
          }

          if (primaryTopologyRead._tag === "Failure") {
            yield* Effect.logWarning("Could not read the primary environment topology.", {
              cause: primaryTopologyRead.cause,
            });
          } else if (primaryTopologyRead.target !== null) {
            const primaryTarget = primaryTopologyRead.target;
            const signature = `primary|${primaryTarget.target.httpBaseUrl}|${primaryTarget.target.wsBaseUrl}`;
            const cached = previous.get(PRIMARY_LOCAL_ENVIRONMENT_ID);
            if (
              cached !== undefined &&
              canReuseCachedPlatformRegistration(cached, signature, nowEpochMs)
            ) {
              next.set(PRIMARY_LOCAL_ENVIRONMENT_ID, cached);
              registrations.push(cached.registration);
            } else {
              const built = yield* options.loadPrimaryRegistration(primaryTarget).pipe(
                Effect.tapError((error) =>
                  Effect.logWarning("Could not discover the primary environment.", { error }),
                ),
                Effect.option,
              );
              if (Option.isSome(built)) {
                const cacheEntry = { signature, registration: built.value };
                next.set(PRIMARY_LOCAL_ENVIRONMENT_ID, cacheEntry);
                registrations.push(built.value);
              }
            }
          }

          yield* Ref.set(cacheRef, next);
          const isRetrying =
            primaryTopologyRead._tag === "Failure" ||
            (primaryTopologyRead.target !== null && !next.has(PRIMARY_LOCAL_ENVIRONMENT_ID)) ||
            (primaryTopologyRead.target === null && hasDesktopBridge);
          const nextDelayMs = nextPlatformRegistrationDelayMs({
            primaryTopologyRead,
            cache: next,
            nowEpochMs,
            hasDesktopBridge,
            hasTopologyChangeEvent,
          });
          return {
            registrations: registrations as ReadonlyArray<PlatformConnectionRegistration>,
            isRetrying,
            nextDelayMs,
            // A navigation can miss the restart event and inherit a valid-looking
            // snapshot pointing to a port the previous process has since released.
            retryBootstrapRefresh:
              isRetrying && typeof bridge?.readLocalEnvironmentBootstraps === "function",
          };
        });

        yield* Effect.gen(function* () {
          let shouldRefreshBootstraps = false;
          for (;;) {
            if (pendingTopologyRefresh) {
              pendingTopologyRefresh = false;
              shouldRefreshBootstraps = true;
            }
            const outcome: Effect.Success<ReturnType<typeof runDiscoveryPass>> =
              yield* runDiscoveryPass(shouldRefreshBootstraps);
            shouldRefreshBootstraps = outcome.retryBootstrapRefresh;
            const offered = yield* Queue.offer(outputQueue, outcome.registrations);
            if (!offered) {
              break;
            }

            retryPending = outcome.isRetrying;
            if (outcome.nextDelayMs === null) {
              yield* Queue.take(wakeups);
            } else {
              yield* Queue.take(wakeups).pipe(Effect.timeoutOption(outcome.nextDelayMs));
            }
            retryPending = false;
          }
        }).pipe(Effect.forkScoped);
      }),
    { bufferSize: 1, strategy: "suspend" },
  );
}
