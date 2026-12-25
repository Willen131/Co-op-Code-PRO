import { useAtomValue } from "@effect/atom-react";
import {
  parseScopedThreadKey,
  scopeThreadRef,
  scopedThreadKey,
} from "@coop-code/client-runtime/environment";
import { type EnvironmentId, type ScopedThreadRef, ThreadId } from "@coop-code/contracts";
import * as Schema from "effect/Schema";
import { AsyncResult, Atom } from "effect/reactivity";

import {
  applyPreviewServerEvent,
  previewStateAtom,
  readThreadPreviewState,
  reconcilePreviewServerSessions,
} from "~/previewStateStore";
import { isElectron } from "~/env";
import { previewEnvironment } from "~/state/preview";

class PreviewSessionThreadKeyParseError extends Schema.TaggedError<PreviewSessionThreadKeyParseError>()(
  "PreviewSessionThreadKeyParseError",
  { threadKey: Schema.String },
) {
  override get message(): string {
    return `Invalid scoped preview thread key: ${this.threadKey}`;
  }
}

const previewSessionSyncAtom = Atom.family((threadKey: string) => {
  const threadRef = parseScopedThreadKey(threadKey);
  if (threadRef === null) {
    throw new PreviewSessionThreadKeyParseError({ threadKey });
  }

  const sessionsAtom = previewEnvironment.list({
    environmentId: threadRef.environmentId,
    input: { threadId: threadRef.threadId },
  });
  const eventsAtom = previewEnvironment.events({
    environmentId: threadRef.environmentId,
    input: {},
  });

  return Atom.make((get) => {
    let disposed = false;
    let eventsVersion = 0;

    const reconcileSessions = (result: Atom.Type<typeof sessionsAtom>) => {
      if (result.waiting || !AsyncResult.isSuccess(result)) return;
      reconcilePreviewServerSessions(threadRef, result.value);
      if (!readThreadPreviewState(threadRef).listLoaded) {
        // An event overtook the initial list; retry before using the partial index for surface cleanup.
        queueMicrotask(() => {
          if (!disposed) get.refresh(sessionsAtom);
        });
      }
    };

    const applyLatestEvent = (result: Atom.Type<typeof eventsAtom>) => {
      if (!AsyncResult.isSuccess(result) || result.value.threadId !== threadRef.threadId) return;
      const currentEpoch = readThreadPreviewState(threadRef).serverEpoch;
      if (currentEpoch !== null && currentEpoch !== result.value.serverEpoch) {
        get.refresh(sessionsAtom);
        return;
      }
      applyPreviewServerEvent(threadRef, result.value);
    };

    get.addFinalizer(() => {
      disposed = true;
    });
    const initialEvent = get.once(eventsAtom);
    // Evaluate the lazy list, then reconcile only new responses because cached results can be stale.
    get.once(sessionsAtom);
    get.subscribe(sessionsAtom, (result) => {
      reconcileSessions(result);
    });
    get.subscribe(eventsAtom, (result) => {
      eventsVersion += 1;
      applyLatestEvent(result);
    });
    get.mount(sessionsAtom);
    get.mount(eventsAtom);
    queueMicrotask(() => {
      if (disposed) return;
      // Keep local tabs until authoritative refresh; stale cached emptiness could remove automation-created
      // tabs.
      const current = get.once(sessionsAtom);
      if (!AsyncResult.isInitial(current) && !current.waiting) get.refresh(sessionsAtom);
      if (eventsVersion === 0) applyLatestEvent(initialEvent);
    });
  }).pipe(Atom.setIdleTTL(1_000), Atom.withLabel(`preview:session-sync:${threadKey}`));
});

export function usePreviewSession(threadRef: ScopedThreadRef): void {
  useAtomValue(previewSessionSyncAtom(scopedThreadKey(threadRef)));
}

const inactiveAtom = Atom.make(() => undefined);

// Discover background tabs without listing every thread at startup. Keep each
// sync while the thread has tabs so later events still arrive while chat is
// absent, then release it so closed previews stop costing a list and a fan-out.
const desktopHostedPreviewSyncAtom = Atom.family((environmentId: EnvironmentId) => {
  const eventsAtom = previewEnvironment.events({ environmentId, input: {} });
  return Atom.make((get) => {
    type ThreadSync = {
      event: { serverEpoch: string; revision: number };
      retried: boolean;
      confirmingEpoch: string | null;
      release: () => void;
    };
    const threads = new Map<string, ThreadSync>();
    get.addFinalizer(() => {
      for (const thread of threads.values()) thread.release();
    });
    get.subscribe(
      eventsAtom,
      (result) => {
        if (!AsyncResult.isSuccess(result)) return;
        const { threadId, serverEpoch, revision } = result.value;
        const existing = threads.get(threadId);
        if (existing) {
          if (existing.event.serverEpoch !== serverEpoch || revision > existing.event.revision) {
            existing.event = { serverEpoch, revision };
            existing.retried = false;
            existing.confirmingEpoch = null;
          }
          return;
        }
        if (result.value.type === "closed") return;
        const ref = scopeThreadRef(environmentId, ThreadId.make(threadId));
        const threadKey = scopedThreadKey(ref);
        const unmount = get.registry.mount(previewSessionSyncAtom(threadKey));
        const thread: ThreadSync = {
          event: { serverEpoch, revision },
          retried: false,
          confirmingEpoch: null,
          release,
        };
        const stateAtom = previewStateAtom(threadKey);
        let hadSessions = Object.keys(get.registry.get(stateAtom).sessions).length > 0;
        let unwatchList: (() => void) | undefined;
        const unwatch = get.registry.subscribe(stateAtom, (state) => {
          if (Object.keys(state.sessions).length > 0) {
            hadSessions = true;
            unwatchList?.();
            unwatchList = undefined;
          } else if (hadSessions && state.suppressedTabIds.size === 0) release();
        });
        // A failure for an unknown tab never creates a session. Only a fresh
        // list covering the latest event can confirm this thread is empty.
        if (!hadSessions) {
          const list = previewEnvironment.list({
            environmentId,
            input: { threadId: ref.threadId },
          });
          const refresh = (
            answer: Atom.Type<typeof list>,
            reason: "cached" | "stale" | "restart",
          ) => {
            const event = thread.event;
            queueMicrotask(() => {
              if (
                threads.get(threadId) !== thread ||
                hadSessions ||
                get.registry.get(list) !== answer
              )
                return;
              if (thread.event === event && AsyncResult.isSuccess(answer)) {
                if (reason === "stale") thread.retried = true;
                if (reason === "restart") thread.confirmingEpoch = answer.value.serverEpoch;
              }
              get.refresh(list);
            });
          };
          // An already mounted or idle sync won't run its initial refresh again.
          // Let a new mount refresh first and never treat its cache as confirmation.
          const cached = get.registry.get(list);
          if (!cached.waiting && !AsyncResult.isInitial(cached)) refresh(cached, "cached");
          unwatchList = get.registry.subscribe(list, (answer) => {
            if (answer.waiting || !AsyncResult.isSuccess(answer)) return;
            const current = get.registry.get(stateAtom);
            const sameEpoch = answer.value.serverEpoch === thread.event.serverEpoch;
            if (sameEpoch && answer.value.revision < thread.event.revision) {
              // Initial lists already retry in previewSessionSyncAtom. For a loaded
              // thread, request at most one replacement per overtaking event.
              if (current.listLoaded && !thread.retried) refresh(answer, "stale");
              return;
            }
            if (
              answer.value.sessions.length !== 0 ||
              current.serverEpoch !== answer.value.serverEpoch ||
              current.serverRevision !== answer.value.revision ||
              current.suppressedTabIds.size !== 0
            )
              return;
            // Epochs cannot be ordered. Confirm a possible restart with a second request.
            if (sameEpoch || thread.confirmingEpoch === answer.value.serverEpoch) release();
            else refresh(answer, "restart");
          });
        }
        function release() {
          unwatchList?.();
          unwatch();
          unmount();
          threads.delete(threadId);
        }
        threads.set(threadId, thread);
      },
      { immediate: true },
    );
  }).pipe(Atom.withLabel(`preview:desktop-hosted-sync:${environmentId}`));
});

export function useDesktopHostedPreviewSessions(environmentId: EnvironmentId | null): void {
  useAtomValue(
    isElectron && environmentId !== null
      ? desktopHostedPreviewSyncAtom(environmentId)
      : inactiveAtom,
  );
}
