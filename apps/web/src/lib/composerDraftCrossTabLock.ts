export const COMPOSER_DRAFT_STORAGE_LOCK_NAME = "coop:composer-drafts:v1:lock";

interface WebLockManagerLike {
  request<T>(
    name: string,
    options: { readonly mode: "exclusive" | "shared" },
    callback: () => Promise<T> | T,
  ): Promise<T>;
}

function getWebLocks(): WebLockManagerLike | null {
  if (typeof navigator === "undefined") {
    return null;
  }
  const candidate = navigator.locks as WebLockManagerLike | undefined;
  if (!candidate || typeof candidate.request !== "function") {
    return null;
  }
  return candidate;
}

interface CrossTabDraftLock {
  readonly lockName: string;
  readonly isWebLocksSupported: () => boolean;
  /** Serializes draft persistence within the tab and via Web Locks across same-origin tabs. */
  readonly runExclusive: <T>(task: () => T | Promise<T>) => Promise<T>;
}

export function createCrossTabDraftLock(
  lockName: string = COMPOSER_DRAFT_STORAGE_LOCK_NAME,
): CrossTabDraftLock {
  let inTabQueueDepth = 0;
  let inTabTail: Promise<void> = Promise.resolve();

  const runExclusive = <T>(task: () => T | Promise<T>): Promise<T> => {
    const webLocks = getWebLocks();
    if (!webLocks && inTabQueueDepth === 0) {
      try {
        const result = task();
        if (result instanceof Promise) {
          inTabQueueDepth += 1;
          const settled = result.finally(() => {
            inTabQueueDepth -= 1;
          });
          inTabTail = settled.then(
            () => undefined,
            () => undefined,
          );
          return settled;
        }
        return Promise.resolve(result);
      } catch (error) {
        return Promise.reject(error);
      }
    }

    inTabQueueDepth += 1;
    const run = inTabTail
      .then(() => {
        const locks = getWebLocks();
        if (locks) {
          return locks.request(lockName, { mode: "exclusive" }, async () => await task());
        }
        return task();
      })
      .finally(() => {
        inTabQueueDepth -= 1;
      });
    inTabTail = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  };

  return {
    lockName,
    isWebLocksSupported: () => getWebLocks() !== null,
    runExclusive,
  };
}
