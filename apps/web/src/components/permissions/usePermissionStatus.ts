import { msg } from "gt-react";
import { useState, useSyncExternalStore } from "react";

import { useStableCallback } from "~/hooks/useStableCallback";
import { m } from "~/i18n/messages";
import { getDocumentActivity, subscribeDocumentReturn } from "~/lib/documentActivity";

const CHECK_FAILED_MESSAGE = msg("Could not check permissions. We'll try again automatically.");

interface PermissionSnapshot<Id extends string> {
  readonly status: Record<Id, boolean>;
  readonly error: string | null;
}

export function createPermissionStore<Id extends string>(
  check: () => Promise<Record<Id, boolean>>,
  initialStatus: Record<Id, boolean>,
) {
  let snapshot: PermissionSnapshot<Id> = { status: initialStatus, error: null };
  return {
    getSnapshot: () => snapshot,
    subscribe(onChange: () => void): () => void {
      let disposed = false;
      let checking = false;
      let requested = false;
      const publish = (next: PermissionSnapshot<Id>) => {
        if (disposed) return;
        snapshot = next;
        onChange();
      };
      const refresh = async () => {
        if (disposed || !getDocumentActivity().visible) return;
        if (checking) {
          requested = true;
          return;
        }
        checking = true;
        try {
          publish({ status: await check(), error: null });
        } catch {
          publish({ status: snapshot.status, error: m(CHECK_FAILED_MESSAGE) });
        }
        checking = false;
        if (requested) {
          requested = false;
          void refresh();
        }
      };
      const stopActivity = subscribeDocumentReturn(() => void refresh());
      void refresh();
      return () => {
        disposed = true;
        stopActivity();
      };
    },
  };
}

const noopSubscribe = () => () => {};

/**
 * Each check calls the latest `check`, since callers close over props. `initialStatus` is
 * read once, when the component mounts, and the subscription only restarts when `enabled` flips.
 */
export function usePermissionStatus<Id extends string>(
  check: () => Promise<Record<Id, boolean>>,
  initialStatus: Record<Id, boolean>,
  enabled = true,
) {
  const checkLatest = useStableCallback(check);
  const [store] = useState(() => createPermissionStore(checkLatest, initialStatus));
  const { status, error } = useSyncExternalStore(
    enabled ? store.subscribe : noopSubscribe,
    store.getSnapshot,
  );
  return {
    status,
    error,
    isReady: (required: readonly Id[]) => error === null && required.every((id) => status[id]),
  };
}
