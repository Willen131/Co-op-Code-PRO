import type { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { parseThreadKey, threadKey } from "./entities.ts";
import type { EnvironmentThreadState } from "./threadState.ts";

export interface ThreadResumeSnapshot {
  readonly state: EnvironmentThreadState;
  readonly sequence: number;
  readonly eventLogId?: string;
  readonly persisted: boolean;
  readonly acceptsBoundedSnapshots?: boolean;
}

export interface ThreadResumeCache {
  snapshot: ThreadResumeSnapshot | undefined;
  owner: object | undefined;
  active?: boolean;
  deleted?: boolean;
  onDelete?: () => void;
  refresh?: () => void;
}

const DEFAULT_MAX_BACKGROUND_THREAD_RESUMES = 3;

export function createThreadResumeIndex(limit = DEFAULT_MAX_BACKGROUND_THREAD_RESUMES) {
  const maxBackgroundResumes = Math.max(0, limit);
  const resumeLru = new Map<string, ThreadResumeCache>();
  const evictBackgroundResumes = () => {
    let backgroundCount = 0;
    for (const cache of resumeLru.values()) {
      if (!cache.active && cache.snapshot !== undefined) backgroundCount += 1;
    }
    if (backgroundCount <= maxBackgroundResumes) return;
    for (const [entryKey, cache] of resumeLru) {
      if (backgroundCount <= maxBackgroundResumes) break;
      if (cache.active) continue;
      if (cache.snapshot !== undefined) {
        cache.snapshot = undefined;
        backgroundCount -= 1;
      }
      resumeLru.delete(entryKey);
    }
  };
  const touchResume = (key: string, cache: ThreadResumeCache) => {
    resumeLru.delete(key);
    resumeLru.set(key, cache);
    evictBackgroundResumes();
  };

  function release(key: string, cache: ThreadResumeCache) {
    cache.snapshot = undefined;
    cache.owner = undefined;
    if (resumeLru.get(key) === cache) resumeLru.delete(key);
  }

  function evictDeletedThreads(environmentId: EnvironmentId, ids: readonly ThreadId[]) {
    for (const threadId of ids) {
      const key = threadKey({ environmentId, threadId });
      const cache = resumeLru.get(key);
      if (!cache) continue;
      cache.deleted = true;
      // Invalidate the owner before closing its stream. Closing flushes pending saves.
      release(key, cache);
      cache.refresh?.();
    }
  }

  function clearEnvironment(environmentId: EnvironmentId) {
    for (const [key, cache] of resumeLru) {
      if (parseThreadKey(key).environmentId === environmentId) release(key, cache);
    }
  }

  return { touchResume, release, evictDeletedThreads, clearEnvironment };
}
