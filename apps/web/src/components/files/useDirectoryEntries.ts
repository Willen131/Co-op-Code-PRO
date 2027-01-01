import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import type { EnvironmentId, ProjectEntry } from "@coop-code/contracts";
import { isWindowsAbsolutePath } from "@coop-code/shared/path";
import { useAtomMount, useAtomSubscribe } from "@effect/atom-react";
import { executeAtomQuery } from "@coop-code/client-runtime/state/runtime";
import * as Cause from "effect/Cause";
import { msg } from "gt-react";
import { useEffect, useRef, useState } from "react";

import { environmentCatalog } from "~/connection/catalog";
import { m } from "~/i18n/messages";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import { projectEnvironment } from "~/state/projects";

import { breadcrumbPathOf } from "./filePath";

interface DirectoryEntriesState {
  readonly scope: string;
  readonly directories: Map<string, readonly ProjectEntry[]>;
  readonly errors: Map<string, string>;
  readonly pending: number;
  readonly loadingDirectories: ReadonlySet<string>;
}

const EMPTY_DIRECTORIES = new Map<string, readonly ProjectEntry[]>();
const EMPTY_ERRORS = new Map<string, string>();
const INITIAL_LOADING_DIRECTORIES: ReadonlySet<string> = new Set([""]);

function createInitialState(scope: string): DirectoryEntriesState {
  return {
    scope,
    directories: new Map(),
    errors: new Map(),
    pending: 1,
    loadingDirectories: new Set([""]),
  };
}

function normalizeEntry(entry: ProjectEntry, windowsRoot: boolean): ProjectEntry {
  const path = windowsRoot
    ? entry.path.replaceAll("\\", "/").replace(/\/+$/, "")
    : entry.path.replace(/\/+$/, "");
  return path === entry.path ? entry : { ...entry, path };
}

export function useDirectoryEntries(environmentId: EnvironmentId, cwd: string) {
  const windowsRoot = isWindowsAbsolutePath(cwd);
  const requestCwd = windowsRoot ? breadcrumbPathOf(cwd) : cwd;
  const scope = `${environmentId}\u0000${requestCwd}`;
  const [state, setState] = useState<DirectoryEntriesState>(() => createInitialState(scope));
  // Source of truth for `directories`, so a listing can purge folders it no longer holds.
  const listings = useRef(new Map<string, readonly ProjectEntry[]>());
  const requests = useRef(new Map<string, Promise<void>>());
  const detachedRequests = useRef(new Map<string, Promise<void>>());
  const followUpRefreshes = useRef(new Map<string, Promise<void>>());
  const loaded = useRef(new Set<string>());
  const requested = useRef(new Set<string>());
  const active = useRef(true);
  const running = useRef(0);
  const waiting = useRef<Array<() => void>>([]);
  const scopeRef = useRef(scope);
  const generationRef = useRef(0);

  const updateState = (
    requestScope: string,
    updater: (previous: DirectoryEntriesState) => DirectoryEntriesState,
  ) => {
    setState((previous) =>
      updater(previous.scope === requestScope ? previous : createInitialState(requestScope)),
    );
  };

  const startRequest = (directoryPath: string, refresh: boolean): Promise<void> => {
    const requestGeneration = generationRef.current;
    const requestScope = scope;
    loaded.current.add(directoryPath);
    requested.current.add(directoryPath);
    const atom = projectEnvironment.listEntries({
      environmentId,
      input: { cwd: requestCwd, directoryPath },
    });
    const detached = detachedRequests.current.get(directoryPath);
    const request = (async () => {
      // A shared query still waiting would join the removed folder's read.
      if (detached) await detached;
      if (generationRef.current !== requestGeneration) return undefined;
      if (running.current >= 4) await new Promise<void>((resolve) => waiting.current.push(resolve));
      else running.current++;
      const stillCurrent = active.current && generationRef.current === requestGeneration;
      const result = stillCurrent
        ? await executeAtomQuery(appAtomRegistry, atom, {
            refresh: true,
            reportFailure: false,
            reportDefect: false,
          })
        : undefined;
      if (generationRef.current === requestGeneration) {
        const next = waiting.current.shift();
        if (next) next();
        else running.current--;
      }
      return result;
    })()
      .then((result) => {
        // A request is dropped from `requests` when its folder disappears, so its read is stale.
        if (
          !active.current ||
          generationRef.current !== requestGeneration ||
          !result ||
          requests.current.get(directoryPath) !== request
        ) {
          return;
        }
        if (result._tag === "Success") {
          const children = result.value.entries
            .map((entry) => normalizeEntry(entry, windowsRoot))
            .filter(
              (entry) =>
                entry.path.slice(0, Math.max(0, entry.path.lastIndexOf("/"))) === directoryPath,
            );
          const next = new Map(listings.current).set(directoryPath, children);
          const childDirectories = new Set(
            children.filter((entry) => entry.kind === "directory").map((entry) => entry.path),
          );
          const prefix = directoryPath === "" ? "" : `${directoryPath}/`;
          const removed = [...requested.current].filter((path) => {
            if (path === directoryPath || !path.startsWith(prefix)) return false;
            const slash = path.indexOf("/", prefix.length);
            return !childDirectories.has(slash === -1 ? path : path.slice(0, slash));
          });
          for (const path of removed) {
            next.delete(path);
            loaded.current.delete(path);
            requested.current.delete(path);
            const detachedRequest = requests.current.get(path);
            if (detachedRequest) detachedRequests.current.set(path, detachedRequest);
            requests.current.delete(path);
            followUpRefreshes.current.delete(path);
          }
          listings.current = next;
          updateState(requestScope, (previous) => {
            const nextErrors = new Map(previous.errors);
            for (const path of [directoryPath, ...removed]) nextErrors.delete(path);
            let nextLoading = previous.loadingDirectories;
            if (removed.length > 0) {
              const remaining = new Set(previous.loadingDirectories);
              for (const path of removed) remaining.delete(path);
              nextLoading = remaining;
            }
            return {
              ...previous,
              directories: next,
              errors: nextErrors,
              loadingDirectories: nextLoading,
            };
          });
        } else {
          loaded.current.delete(directoryPath);
          const cause = Cause.squash(result.cause);
          const message = thrownErrorMessage(cause, m) ?? m(msg("Unable to load folder."));
          updateState(requestScope, (previous) => ({
            ...previous,
            errors: new Map(previous.errors).set(directoryPath, message),
          }));
        }
      })
      .finally(() => {
        if (generationRef.current !== requestGeneration) return;
        if (detachedRequests.current.get(directoryPath) === request)
          detachedRequests.current.delete(directoryPath);
        const current = requests.current.get(directoryPath) === request;
        if (current) requests.current.delete(directoryPath);
        if (!active.current) return;
        updateState(requestScope, (previous) => {
          let nextLoading = previous.loadingDirectories;
          if (!refresh && current) {
            const remaining = new Set(previous.loadingDirectories);
            remaining.delete(directoryPath);
            nextLoading = remaining;
          }
          return {
            ...previous,
            pending: previous.pending - 1,
            loadingDirectories: nextLoading,
          };
        });
      });
    requests.current.set(directoryPath, request);
    return request;
  };

  const load = function loadDirectory(directoryPath: string, refresh = false): Promise<void> {
    const requestGeneration = generationRef.current;
    const requestScope = scope;
    const existing = requests.current.get(directoryPath);
    if (existing) {
      if (!refresh) return existing;
      let followUp = followUpRefreshes.current.get(directoryPath);
      if (!followUp) {
        followUp = existing.then(() => {
          if (
            generationRef.current !== requestGeneration ||
            followUpRefreshes.current.get(directoryPath) !== followUp
          ) {
            return;
          }
          followUpRefreshes.current.delete(directoryPath);
          if (active.current && requested.current.has(directoryPath))
            return loadDirectory(directoryPath, true);
        });
        followUpRefreshes.current.set(directoryPath, followUp);
      }
      return followUp;
    }
    if (!refresh && loaded.current.has(directoryPath)) return Promise.resolve();
    updateState(requestScope, (previous) => ({
      ...previous,
      pending: previous.pending + 1,
      loadingDirectories: refresh
        ? previous.loadingDirectories
        : new Set(previous.loadingDirectories).add(directoryPath),
    }));
    return startRequest(directoryPath, refresh);
  };

  useEffect(() => {
    active.current = true;
    if (scopeRef.current !== scope) {
      generationRef.current += 1;
      scopeRef.current = scope;
      listings.current = new Map();
      requests.current = new Map();
      detachedRequests.current = new Map();
      followUpRefreshes.current = new Map();
      loaded.current = new Set();
      requested.current = new Set();
      running.current = 0;
      for (const wake of waiting.current.splice(0)) wake();
    }
    if (!requests.current.has("") && !loaded.current.has("")) void startRequest("", false);
    return () => {
      active.current = false;
    };
  }, [scope, startRequest]);

  const isCurrentScope = state.scope === scope;
  const directories = isCurrentScope ? state.directories : EMPTY_DIRECTORIES;
  const errors = isCurrentScope ? state.errors : EMPTY_ERRORS;
  const pending = isCurrentScope ? state.pending : 1;
  const loadingDirectories = isCurrentScope
    ? state.loadingDirectories
    : INITIAL_LOADING_DIRECTORIES;

  // A folder read fails at once while its environment is unreachable; read it again once a new
  // session is up rather than leaving the error until someone retries by hand.
  const sessionGeneration = environmentCatalog.sessionGenerationAtom(environmentId);
  // A listener alone does not compute the atom, so nothing would follow the connection.
  useAtomMount(sessionGeneration);
  useAtomSubscribe(sessionGeneration, () => {
    for (const path of errors.keys()) void load(path);
  });

  const entries: ProjectEntry[] = [];
  const visit = (path: string) => {
    for (const entry of directories.get(path) ?? []) {
      entries.push(entry);
      if (entry.kind === "directory") visit(entry.path);
    }
  };
  visit("");

  const reachableDirectories = new Set([
    "",
    ...entries.filter((entry) => entry.kind === "directory").map((entry) => entry.path),
  ]);

  const refresh = () => {
    const paths = [...requested.current].filter((path) => reachableDirectories.has(path));
    for (const path of paths) {
      if (!active.current) break;
      void load(path, true);
    }
  };

  return {
    entries,
    load,
    refresh,
    isPending: pending > 0,
    loadingDirectories,
    ready: directories.has(""),
    error: [...errors].find(([path]) => reachableDirectories.has(path))?.[1] ?? null,
  };
}
