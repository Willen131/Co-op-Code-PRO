import { telemetryScope } from "../composerTelemetry.logic";
import type { OutputChange } from "../outputFileChanges";
import { normalizeWorkspaceRoot, resolveOutputLocation } from "../outputPaths";
import type {
  ComposerTelemetryDialogLogicInput,
  DialogTurn,
  TelemetryChangedFileRow,
  TelemetryDialogTurnItem,
  ToolItem,
} from "./telemetryDialogTypes";
import { fileKey } from "./telemetryTime";

export type FileCheckpoint = NonNullable<ComposerTelemetryDialogLogicInput["checkpoints"]>[number];
export type FileEdit = { readonly item: ToolItem; readonly changes: readonly OutputChange[] };

export function collectCheckpoints(
  input: ComposerTelemetryDialogLogicInput,
  items: TelemetryDialogTurnItem[],
  turns: DialogTurn[],
  incomplete: boolean,
): Map<string, FileCheckpoint> {
  const retained = telemetryScope(input.runs, input.providerTurns);
  const loaded = new Set(turns.map((turn) => turn.runId));
  for (const item of items) if (item.providerTurnId) loaded.add(item.runId);
  const preferred = new Map<string, string>();
  const checkpointRuns = new Map<string, string>();
  for (const run of input.runs ?? []) {
    if (run.checkpointId && run.status !== "rolled_back") {
      preferred.set(run.id, run.checkpointId);
      checkpointRuns.set(run.checkpointId, run.id);
    }
  }
  const byId = new Map(input.checkpoints?.map((cp) => [cp.id, cp]));
  for (const item of items) {
    if (item.type !== "checkpoint" || item.status !== "completed" || byId.has(item.checkpointId)) {
      continue;
    }
    byId.set(item.checkpointId, {
      id: item.checkpointId,
      runId: item.runId,
      status: "ready",
      files: item.files,
      ...(item.filesTotal ? { filesTotal: item.filesTotal } : {}),
    });
  }
  const byRun = new Map<string, FileCheckpoint>();
  for (const cp of byId.values()) {
    const runId = cp.runId ?? checkpointRuns.get(cp.id);
    if (!runId || cp.status !== "ready" || !retained(cp) || (incomplete && !loaded.has(runId))) {
      continue;
    }
    const wanted = preferred.get(runId);
    if (wanted && wanted !== cp.id) continue;
    if (cp.files.length || cp.filesTotal?.count) byRun.set(runId, cp);
  }
  return byRun;
}

function addLines(current: number | null | undefined, next: number | undefined): number | null {
  return next === undefined ? (current ?? null) : (current ?? 0) + next;
}

export function changedFileStats(
  edits: FileEdit[],
  checkpoints: Map<string, FileCheckpoint>,
  input: ComposerTelemetryDialogLogicInput,
) {
  const { runs } = input;
  const cwd = normalizeWorkspaceRoot(input.workspaceRoot);
  const repo = normalizeWorkspaceRoot(input.repositoryRoot) ?? cwd;
  const keyFor = (path: string, root?: string | null) =>
    resolveOutputLocation(path, cwd, root)?.key ?? (cwd || root ? null : "raw:" + fileKey(path));
  const files = new Map<string, TelemetryChangedFileRow>();
  function move(old: string | null, key: string) {
    if (!old || old === key) return;
    const prior = files.get(old);
    if (!prior) return;
    files.delete(old);
    files.set(key, prior);
  }
  const byRun = new Map<string | null, FileEdit[]>();
  for (const edit of edits) {
    const key = edit.item.runId;
    const group = byRun.get(key);
    if (group) group.push(edit);
    else byRun.set(key, [edit]);
  }
  let additions: number | null = null;
  let deletions: number | null = null;
  let partial = false;
  const runIds = new Set([
    ...(runs ?? []).filter((run) => run.status !== "rolled_back").map((run) => run.id),
    ...byRun.keys(),
    ...checkpoints.keys(),
  ]);
  for (const runId of runIds) {
    const checkpoint = runId ? checkpoints.get(runId) : undefined;
    const stats = new Map<string, FileCheckpoint["files"][number]>();
    const renamed = new Map<string, string>();
    for (const file of checkpoint?.files ?? []) {
      const key = keyFor(file.path, repo);
      if (!key) continue;
      stats.set(key, file);
      const old = file.oldPath && keyFor(file.oldPath, repo);
      if (old && old !== key) {
        renamed.set(old, key);
        move(old, key);
      }
    }
    if (checkpoint?.filesTotal) {
      additions = addLines(additions, checkpoint.filesTotal.additions);
      deletions = addLines(deletions, checkpoint.filesTotal.deletions);
      if (checkpoint.filesTotal.count > stats.size) partial = true;
    } else {
      for (const file of stats.values()) {
        additions = addLines(additions, file.additions);
        deletions = addLines(deletions, file.deletions);
      }
    }
    const covered = new Set<string>();
    for (const { item, changes } of byRun.get(runId) ?? []) {
      const paths = new Map<string, string>();
      for (const change of changes) {
        const raw = keyFor(change.path);
        if (!raw) continue;
        const key = stats.has(raw) ? raw : (renamed.get(raw) ?? raw);
        if (change.oldPath) move(keyFor(change.oldPath), key);
        paths.set(key, change.path);
      }
      const fallback = !checkpoint && item.type === "file_change" ? item : undefined;
      if (fallback && paths.size) {
        additions = addLines(additions, fallback.additions);
        deletions = addLines(deletions, fallback.deletions);
      }
      for (const [key, rawPath] of paths) {
        const cpFile = checkpoint ? stats.get(key) : undefined;
        const lines = cpFile ?? (paths.size === 1 ? fallback : undefined);
        const path = cpFile?.path ?? rawPath;
        const prev = files.get(key);
        if (lines?.additions === undefined || lines.deletions === undefined) partial = true;
        const apply = !checkpoint || !covered.has(key);
        covered.add(key);
        files.delete(key);
        files.set(key, {
          path,
          editCount: (prev?.editCount ?? 0) + 1,
          additions: addLines(prev?.additions, apply ? lines?.additions : undefined),
          deletions: addLines(prev?.deletions, apply ? lines?.deletions : undefined),
          latestRunId: runId,
          latestTurnItemId: item.id,
        });
      }
    }
    for (const [key, file] of stats) {
      if (covered.has(key)) continue;
      const prev = files.get(key);
      files.delete(key);
      files.set(key, {
        path: file.path,
        editCount: (prev?.editCount ?? 0) + 1,
        additions: addLines(prev?.additions, file.additions),
        deletions: addLines(prev?.deletions, file.deletions),
        latestRunId: runId,
        latestTurnItemId: prev?.latestTurnItemId ?? null,
      });
    }
  }
  const hasLineStats = additions !== null || deletions !== null;
  return {
    changedFilesSummary: {
      totalFiles: files.size,
      additions,
      deletions,
      hasLineStats,
      isPartial: hasLineStats && partial,
    },
    changedFiles: {
      totalFiles: files.size,
      totalAdditions: additions ?? 0,
      totalDeletions: deletions ?? 0,
      files: Array.from(files.values()).reverse(),
    },
  };
}
