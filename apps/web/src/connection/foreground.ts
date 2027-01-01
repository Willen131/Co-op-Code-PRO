import { Wakeups } from "@coop-code/client-runtime/connection";
import type { DesktopBridge } from "@coop-code/contracts";
import * as Effect from "effect/Effect";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";

import { invalidateDesktopPrimaryBearerToken } from "../environments/primary/desktopAuth";

interface NetworkInformationLike extends EventTarget {
  readonly type?: string;
}

// change also fires for same-network bandwidth and latency estimates; count only type changes.
const networkPathChanges = Stream.callback<"network-changed">((queue) =>
  Effect.acquireRelease(
    Effect.sync(() => {
      const connection =
        typeof navigator === "undefined"
          ? undefined
          : (navigator as Navigator & { readonly connection?: NetworkInformationLike }).connection;
      if (connection?.type === undefined) return undefined;
      let previous = connection.type;
      const listener = () => {
        const type = connection.type;
        if (type === undefined || type === previous) return;
        previous = type;
        Queue.offerUnsafe(queue, "network-changed");
      };
      connection.addEventListener("change", listener);
      return { connection, listener };
    }),
    (subscription) =>
      Effect.sync(() =>
        subscription?.connection.removeEventListener("change", subscription.listener),
      ),
  ).pipe(Effect.asVoid),
);

const COALESCE_WINDOW_MS = 1_000;
const SLEEP_JUMP_MS = 15_000;

interface ForegroundSources {
  readonly now?: () => number;
  readonly monotonicNow?: () => number;
  readonly resolveBridge?: () =>
    | Pick<DesktopBridge, "onNativeResume" | "onLocalEnvironmentBootstrapsChanged">
    | undefined;
  readonly resolveDocument?: () =>
    | {
        readonly visibilityState: DocumentVisibilityState;
        readonly addEventListener: (type: "visibilitychange", listener: () => void) => void;
        readonly removeEventListener: (type: "visibilitychange", listener: () => void) => void;
      }
    | undefined;
  readonly resolveWindow?: () =>
    | {
        readonly addEventListener: (
          type: "focus" | "pageshow",
          listener: (event?: Event) => void,
        ) => void;
        readonly removeEventListener: (
          type: "focus" | "pageshow",
          listener: (event?: Event) => void,
        ) => void;
      }
    | undefined;
}

type ForegroundChange =
  | "hidden"
  | "application-active"
  | "application-active-long"
  | "application-focused";

/** Observe lifecycle edges only. A sleeping OS may pause performance.now() while Date.now() advances. */
export function observeForeground(
  notify: (change: ForegroundChange) => void,
  sources: ForegroundSources = {},
) {
  const doc = sources.resolveDocument ? sources.resolveDocument() : globalThis.document;
  const win = sources.resolveWindow ? sources.resolveWindow() : globalThis.window;
  const bridge = sources.resolveBridge ? sources.resolveBridge() : globalThis.window?.desktopBridge;
  const sample = () => ({
    wall: sources.now?.() ?? Date.now(),
    mono: sources.monotonicNow?.() ?? performance.now(),
  });
  let previous = sample();
  let hidden = doc?.visibilityState === "hidden" ? previous : null;
  let lastLong: typeof previous | null = null;
  let pendingResume = false;

  function activate(source: "visible" | "focus" | "native" | "bfcache") {
    // Native notification can precede visibilitychange. A hidden renderer
    // cannot consume a foreground grace period or make a meaningful probe.
    if (doc?.visibilityState === "hidden") {
      pendingResume = true;
      return;
    }
    const current = sample();
    const start = hidden ?? previous;
    const wall = current.wall - start.wall;
    const elapsed = current.mono - start.mono;
    const slept = wall - elapsed > SLEEP_JUMP_MS;
    const long =
      pendingResume ||
      source === "native" ||
      source === "bfcache" ||
      slept ||
      (hidden !== null && Math.max(wall, elapsed) >= Wakeups.LONG_RESUME_HIDDEN_THRESHOLD_MS);
    previous = current;
    hidden = null;
    pendingResume = false;
    if (
      lastLong &&
      !slept &&
      current.mono - lastLong.mono < COALESCE_WINDOW_MS &&
      current.wall - lastLong.wall < COALESCE_WINDOW_MS
    )
      return;
    if (long) {
      lastLong = current;
      notify("application-active-long");
    } else {
      notify(source === "focus" ? "application-focused" : "application-active");
    }
  }

  function visibility() {
    if (doc?.visibilityState === "hidden") {
      // Coalesce a native event and its trailing visibility/pageshow only within
      // this activation. Even a rapid second hide starts a separate cycle.
      lastLong = null;
      hidden ??= sample();
      notify("hidden");
    } else if (doc?.visibilityState === "visible") {
      activate("visible");
    }
  }

  function focus() {
    if (!doc || doc.visibilityState === "visible") activate("focus");
  }
  function pageShow(event?: Event) {
    if (event && "persisted" in event && event.persisted === true) activate("bfcache");
  }
  doc?.addEventListener("visibilitychange", visibility);
  win?.addEventListener?.("focus", focus);
  win?.addEventListener?.("pageshow", pageShow);
  // A bridge can synchronously replay a pending native resume on subscription.
  const unsubscribe = bridge?.onNativeResume?.(() => activate("native"));
  return () => {
    unsubscribe?.();
    doc?.removeEventListener("visibilitychange", visibility);
    win?.removeEventListener?.("focus", focus);
    win?.removeEventListener?.("pageshow", pageShow);
  };
}

interface ConnectionWakeupsStreamOptions extends ForegroundSources {
  readonly networkChanges?: Stream.Stream<"network-changed">;
  readonly onInvalidateDesktopPrimaryBearerToken?: () => void;
}

export function createConnectionWakeupsStream(
  options: ConnectionWakeupsStreamOptions = {},
): Stream.Stream<Wakeups.ConnectionWakeup> {
  const invalidateBearer =
    options.onInvalidateDesktopPrimaryBearerToken ?? invalidateDesktopPrimaryBearerToken;
  const lifecycle = Stream.callback<Wakeups.ConnectionWakeup>((queue) =>
    Effect.acquireRelease(
      Effect.sync(() => {
        const bridge = options.resolveBridge
          ? options.resolveBridge()
          : globalThis.window?.desktopBridge;
        const stop = observeForeground(
          (change) => {
            if (change === "hidden") return;
            if (bridge && change === "application-active-long") invalidateBearer();
            Queue.offerUnsafe(queue, change);
          },
          { ...options, resolveBridge: () => bridge },
        );
        const unsubscribe = bridge?.onLocalEnvironmentBootstrapsChanged?.(() => {
          invalidateBearer();
          Queue.offerUnsafe(queue, "credentials-changed");
        });
        return () => {
          stop();
          unsubscribe?.();
        };
      }),
      (cleanup) => Effect.sync(cleanup),
    ).pipe(Effect.asVoid),
  );
  return Stream.mergeAll([lifecycle, options.networkChanges ?? networkPathChanges], {
    concurrency: "unbounded",
  });
}
