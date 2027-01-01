import type { ThreadStructureVisibleTurnItem } from "@coop-code/client-runtime/state/shell";
import type {
  OrchestrationV2Checkpoint,
  OrchestrationV2RunStatus,
  OrchestrationV2TurnItemStatus,
} from "@coop-code/contracts";
import { workspaceRelativeFilePath } from "@coop-code/shared/path";
import * as DateTime from "effect/DateTime";
import { outputFileChanges, unsuccessfulChange, type OutputTool } from "./outputFileChanges";
import {
  getMessageLinks,
  isInOutputRepository,
  normalizeWorkspaceRoot,
  outputPath,
  resolveOutputLocation,
  type Message,
} from "./outputPaths";

type ContextOutputSource = "checkpoint" | "file_change" | "referenced";

export interface ContextOutputFile {
  readonly key: string;
  readonly name: string;
  readonly fullPath: string;
  readonly relativePath: string | null;
  readonly displayPath: string;
  readonly directoryLabel: string;
  readonly kind: string | null;
  readonly additions: number | null;
  readonly deletions: number | null;
  readonly deleted: boolean;
  readonly source: ContextOutputSource;
}

export interface ContextOutputGroups {
  readonly changed: readonly ContextOutputFile[];
  readonly referenced: readonly ContextOutputFile[];
  readonly totalCount: number;
  readonly hasTruncatedCheckpoints: boolean;
  readonly truncatedFilesCount: number;
}

type ContextOutputCheckpoint = Pick<
  OrchestrationV2Checkpoint,
  "status" | "capturedAt" | "ordinalWithinScope" | "files" | "filesTotal"
> & {
  readonly scopeId?: string | undefined;
  readonly runId: string | null;
};

interface ContextOutputScope {
  readonly id: string;
  readonly cwd: string;
  readonly runId?: string | null | undefined;
}

interface ContextOutputRun {
  readonly id: string;
  readonly status: OrchestrationV2RunStatus;
  readonly ordinal?: number | undefined;
  readonly startedAt?: DateTime.Utc | null | undefined;
}

type ContextOutputTurnItem =
  | ThreadStructureVisibleTurnItem
  | {
      readonly item: OutputTool & {
        readonly runId: string | null;
        readonly status?: OrchestrationV2TurnItemStatus | undefined;
        readonly updatedAt?: DateTime.Utc | undefined;
        readonly completedAt?: DateTime.Utc | null | undefined;
      };
    };

export interface DeriveContextOutputGroupsInput {
  readonly checkpointScopes?: readonly ContextOutputScope[] | null | undefined;
  readonly checkpoints?: readonly ContextOutputCheckpoint[] | null | undefined;
  readonly runs?: readonly ContextOutputRun[] | null | undefined;
  readonly turnItems?: readonly ContextOutputTurnItem[] | null | undefined;
  readonly messages?: readonly Message[] | null | undefined;
  /** Active cwd for relative display and unscoped tool paths and references. */
  readonly workspaceRoot?: string | null | undefined;
  /** Git reports paths relative to this root, including in nested projects. */
  readonly repositoryRoot?: string | null | undefined;
}

type Location = NonNullable<ReturnType<typeof resolveOutputLocation>>;

interface OutputRoots {
  readonly cwd: string | null;
  readonly repo: string | null;
  readonly displayCwd: string | null;
}

function resolveRunPath(path: string, roots: OutputRoots) {
  const loc = resolveOutputLocation(path, roots.cwd);
  if (!loc || roots.cwd === roots.displayCwd) return loc;
  // Relative keys and preview targets are valid only against the active cwd.
  return resolveOutputLocation(loc.fullPath, roots.displayCwd);
}

function unmeasured(
  loc: Location,
  source: "file_change" | "referenced",
  deleted = false,
): ContextOutputFile {
  return {
    ...loc,
    source,
    kind: deleted ? "deleted" : null,
    deleted,
    additions: null,
    deletions: null,
  };
}

export function deriveContextOutputGroups(
  input: DeriveContextOutputGroupsInput = {},
): ContextOutputGroups {
  const cwd = normalizeWorkspaceRoot(input.workspaceRoot);
  const repo = normalizeWorkspaceRoot(input.repositoryRoot) ?? cwd;
  const active = { cwd, repo, displayCwd: cwd };
  const unresolved = { cwd: null, repo: null, displayCwd: null };
  const scopes = new Map<string, OutputRoots>();
  const runRoots = new Map<string, OutputRoots>();
  function scopeRoots(scope: ContextOutputScope): OutputRoots {
    const root = normalizeWorkspaceRoot(scope.cwd);
    if (!root) return unresolved;
    if (cwd && workspaceRelativeFilePath(root, cwd) === ".") {
      // A nested project may have a Git root above cwd, never in a sibling worktree.
      return repo && isInOutputRepository(cwd, repo) ? active : { cwd, repo: cwd, displayCwd: cwd };
    }
    return {
      cwd: root,
      repo: root,
      displayCwd: workspaceRelativeFilePath(root, repo) === "." ? cwd : null,
    };
  }
  for (const scope of input.checkpointScopes ?? []) {
    const roots = scopeRoots(scope);
    scopes.set(scope.id, roots);
    if (scope.runId != null) runRoots.set(scope.runId, roots);
  }
  // A scope is reused across runs. Even a failed capture identifies its run's cwd.
  function checkpointRoots(cp: ContextOutputCheckpoint) {
    return cp.scopeId === undefined ? active : (scopes.get(cp.scopeId) ?? unresolved);
  }
  for (const cp of input.checkpoints ?? []) {
    if (cp.runId !== null && cp.scopeId !== undefined) runRoots.set(cp.runId, checkpointRoots(cp));
  }
  function rootsForRun(id: string | null | undefined) {
    return id == null ? active : (runRoots.get(id) ?? active);
  }
  const runs = new Map(input.runs?.map((run, index) => [run.id, { ...run, index }]));
  const rolledBack = (id: string | null) => id !== null && runs.get(id)?.status === "rolled_back";
  const changed = new Map<string, ContextOutputFile>();
  const retired = new Set<string>();
  const toolTimes = new Map<string, number>();
  const latest = new Map<string, ContextOutputCheckpoint>();
  const checkpointed = new Map<string, ContextOutputCheckpoint>();
  let truncatedFilesCount = 0;

  function put(file: ContextOutputFile) {
    retired.delete(file.key);
    changed.delete(file.key);
    changed.set(file.key, file);
  }

  function moveFrom(old: Location | null, loc: Location) {
    if (!old || old.key === loc.key) return;
    const prior = changed.get(old.key);
    retired.add(old.key);
    changed.delete(old.key);
    return prior;
  }

  // Legacy checkpoints only carry the destination. Match tool moves in the same worktree.
  const moves = new Map<string, Map<string, Location>>();
  const tools = [];
  for (const { item } of input.turnItems ?? []) {
    if (item.type !== "file_change" && item.type !== "dynamic_tool") continue;
    if (unsuccessfulChange(item.status) || rolledBack(item.runId)) continue;
    const changes = outputFileChanges(item);
    if (!changes?.length) continue;
    const roots = rootsForRun(item.runId);
    tools.push({ item, changes, roots });
    if (item.runId === null || !roots.repo) continue;
    for (const change of changes) {
      if (!change.oldPath) continue;
      const loc = resolveRunPath(change.path, roots);
      const old = resolveRunPath(change.oldPath, roots);
      if (!loc || !old || !isInOutputRepository(old.fullPath, roots.repo)) continue;
      let runMoves = moves.get(item.runId);
      if (!runMoves) {
        runMoves = new Map<string, Location>();
        moves.set(item.runId, runMoves);
      }
      runMoves.set(loc.key, old);
    }
  }

  const checkpoints = (input.checkpoints ?? [])
    .filter((cp) => cp.status === "ready" && !rolledBack(cp.runId))
    .sort(
      (a, b) =>
        DateTime.toEpochMillis(a.capturedAt) - DateTime.toEpochMillis(b.capturedAt) ||
        a.ordinalWithinScope - b.ordinalWithinScope,
    );
  for (const cp of checkpoints) {
    if (cp.runId !== null) checkpointed.set(cp.runId, cp);
    const runMoves = cp.runId === null ? undefined : moves.get(cp.runId);
    if (cp.filesTotal) truncatedFilesCount += Math.max(0, cp.filesTotal.count - cp.files.length);
    const roots = checkpointRoots(cp);
    if (roots === unresolved) continue;
    for (const file of cp.files) {
      const loc = resolveOutputLocation(file.path, roots.displayCwd, roots.repo);
      if (!loc) continue;
      const old = file.oldPath
        ? resolveOutputLocation(file.oldPath, roots.displayCwd, roots.repo)
        : (runMoves?.get(loc.key) ?? null);
      runMoves?.delete(loc.key);
      if (old) latest.set(old.key, cp);
      latest.set(loc.key, cp);
      const prior = moveFrom(old, loc) ?? changed.get(loc.key);
      put({
        ...loc,
        source: "checkpoint",
        kind: file.kind,
        deleted: file.kind === "deleted",
        additions: (prior?.additions ?? 0) + file.additions,
        deletions: (prior?.deletions ?? 0) + file.deletions,
      });
    }
  }

  // Fallback tool history can predate a rename or deletion. Only a demonstrably
  // later run may recreate a path retired by an authoritative checkpoint.
  for (const { item, changes, roots } of tools) {
    const run = item.runId === null ? undefined : runs.get(item.runId);
    const own = item.runId === null ? undefined : checkpointed.get(item.runId);
    const at = item.completedAt ?? item.updatedAt ?? run?.startedAt ?? own?.capturedAt;
    const toolTime = at && DateTime.toEpochMillis(at);
    const isLater = (cp: ContextOutputCheckpoint) => {
      if (cp.runId !== null && cp.runId === item.runId) return false;
      if (toolTime !== undefined) return toolTime > DateTime.toEpochMillis(cp.capturedAt);
      const previous = cp.runId === null ? undefined : runs.get(cp.runId);
      if (!run || !previous) return false;
      return run.ordinal !== undefined && previous.ordinal !== undefined
        ? run.ordinal > previous.ordinal
        : run.index > previous.index;
    };
    for (const change of changes) {
      const loc = resolveRunPath(change.path, roots);
      if (!loc) continue;
      if (toolTime !== undefined && (toolTimes.get(loc.key) ?? -Infinity) > toolTime) continue;
      const cp = latest.get(loc.key);
      const existing = changed.get(loc.key);
      if (cp && !isLater(cp)) {
        if (!at && !own && existing && !existing.deleted) put(existing);
        continue;
      }
      const old = change.oldPath ? resolveRunPath(change.oldPath, roots) : null;
      const oldCp = old && latest.get(old.key);
      const canMove =
        old &&
        (!oldCp || isLater(oldCp)) &&
        (toolTime === undefined || (toolTimes.get(old.key) ?? -Infinity) <= toolTime);
      const moved = canMove ? moveFrom(old, loc) : undefined;
      if (toolTime !== undefined) {
        toolTimes.set(loc.key, toolTime);
        if (canMove) toolTimes.set(old.key, toolTime);
      }
      const deleted = /^(?:delete|deleted|remove|removed)$/i.test(change.operation ?? "");
      const prior = moved ?? existing;
      if (prior && !prior.deleted && !deleted) put({ ...prior, ...loc });
      else put(unmeasured(loc, "file_change", deleted));
    }
  }

  const referenced = new Map<string, ContextOutputFile>();
  for (const message of input.messages ?? []) {
    if (message.role !== "assistant" || message.streaming || rolledBack(message.runId ?? null))
      continue;
    const roots = rootsForRun(message.runId);
    for (const link of getMessageLinks(message)) {
      const path = outputPath(link);
      const loc = path && resolveRunPath(path, roots);
      if (!loc || changed.has(loc.key) || retired.has(loc.key)) continue;
      const file = referenced.get(loc.key) ?? unmeasured(loc, "referenced");
      referenced.delete(loc.key);
      referenced.set(loc.key, file);
    }
  }
  return {
    changed: [...changed.values()].reverse(),
    referenced: [...referenced.values()].reverse(),
    totalCount: changed.size + referenced.size,
    hasTruncatedCheckpoints: truncatedFilesCount > 0,
    truncatedFilesCount,
  };
}
