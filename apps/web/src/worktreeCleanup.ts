import { normalizeProjectPathForComparison } from "@coop-code/shared/path";

import type { ThreadShell } from "./types";

interface ParsedManagedPath {
  readonly kind: "posix" | "windows";
  readonly prefix: string;
  readonly segments: ReadonlyArray<string>;
  readonly key: string;
}

export interface ManagedWorktreeRootsInput {
  readonly scratchWorkspaceRoot?: string | null | undefined;
  readonly settings?:
    | {
        readonly worktreesDirectory?: string | null | undefined;
        readonly previousWorktreesDirectories?: ReadonlyArray<string> | null | undefined;
      }
    | null
    | undefined;
}

export interface ManagedWorktreeCheckInput extends ManagedWorktreeRootsInput {
  readonly projectWorkspaceRoot?: string | null | undefined;
}

const WINDOWS_DRIVE_ABSOLUTE_PATTERN = /^[A-Za-z]:[\\/]/;
const WINDOWS_VERBATIM_PREFIX = "\\\\?\\";

// Aligns with server workspace_roots::is_managed_worktree without filesystem access.
function parseManagedPath(raw: string | null | undefined): ParsedManagedPath | null {
  if (typeof raw !== "string") return null;
  let value = raw.trim();
  if (value.length === 0 || value.includes("\0")) return null;

  if (value.startsWith(WINDOWS_VERBATIM_PREFIX)) {
    const stripped = value.slice(WINDOWS_VERBATIM_PREFIX.length);
    if (!WINDOWS_DRIVE_ABSOLUTE_PATTERN.test(stripped)) return null;
    value = stripped;
  }

  if (WINDOWS_DRIVE_ABSOLUTE_PATTERN.test(value)) {
    const prefix = value.slice(0, 2).toLowerCase();
    const segments: string[] = [];
    for (const part of value.slice(3).split(/[\\/]/)) {
      if (part.length === 0) continue;
      if (part === "." || part === "..") return null;
      segments.push(part.toLowerCase());
    }
    if (segments.length === 0) return null;
    return { kind: "windows", prefix, segments, key: `${prefix}/${segments.join("/")}` };
  }

  if (value.startsWith("/") && !value.startsWith("//")) {
    const segments: string[] = [];
    for (const part of value.slice(1).split("/")) {
      if (part.length === 0) continue;
      if (part === "." || part === "..") return null;
      segments.push(part);
    }
    if (segments.length === 0) return null;
    return { kind: "posix", prefix: "", segments, key: `/${segments.join("/")}` };
  }

  return null;
}

function deriveDefaultWorktreesRoot(
  scratchWorkspaceRoot: string | null | undefined,
): ParsedManagedPath | null {
  const parsed = parseManagedPath(scratchWorkspaceRoot);
  if (parsed === null || parsed.segments.at(-1) !== "scratch") return null;
  const segments = [...parsed.segments.slice(0, -1), "worktrees"];
  const key =
    parsed.kind === "windows" ? `${parsed.prefix}/${segments.join("/")}` : `/${segments.join("/")}`;
  return { kind: parsed.kind, prefix: parsed.prefix, segments, key };
}

function resolveParsedManagedRoots(
  input: ManagedWorktreeRootsInput | null | undefined,
): ReadonlyArray<ParsedManagedPath> {
  if (!input) return [];
  const seen = new Set<string>();
  const roots: ParsedManagedPath[] = [];
  const push = (parsed: ParsedManagedPath | null) => {
    if (parsed !== null && !seen.has(parsed.key)) {
      seen.add(parsed.key);
      roots.push(parsed);
    }
  };
  push(deriveDefaultWorktreesRoot(input.scratchWorkspaceRoot));
  push(parseManagedPath(input.settings?.worktreesDirectory));
  for (const directory of input.settings?.previousWorktreesDirectories ?? []) {
    push(parseManagedPath(directory));
  }
  return roots;
}

export function resolveManagedWorktreeRoots(
  input: ManagedWorktreeRootsInput | null | undefined,
): ReadonlyArray<string> {
  return resolveParsedManagedRoots(input).map((root) => root.key);
}

function isSameOrAncestorPath(candidate: ParsedManagedPath, target: ParsedManagedPath): boolean {
  if (
    candidate.kind !== target.kind ||
    candidate.prefix !== target.prefix ||
    candidate.segments.length > target.segments.length
  ) {
    return false;
  }
  for (let i = 0; i < candidate.segments.length; i += 1) {
    if (candidate.segments[i] !== target.segments[i]) return false;
  }
  return true;
}

function isDirectOrNestedManagedChild(
  candidate: ParsedManagedPath,
  root: ParsedManagedPath,
): boolean {
  if (candidate.kind !== root.kind || candidate.prefix !== root.prefix) return false;
  const depth = candidate.segments.length - root.segments.length;
  if (depth !== 1 && depth !== 2) return false;
  for (let i = 0; i < root.segments.length; i += 1) {
    if (candidate.segments[i] !== root.segments[i]) return false;
  }
  return true;
}

export function isManagedWorktreePath(
  candidatePath: string | null | undefined,
  config: ManagedWorktreeCheckInput | null | undefined,
): boolean {
  const candidate = parseManagedPath(candidatePath);
  if (candidate === null || !config) return false;

  if (config.projectWorkspaceRoot !== undefined) {
    const project = parseManagedPath(config.projectWorkspaceRoot);
    if (project === null || isSameOrAncestorPath(candidate, project)) return false;
  }

  const roots = resolveParsedManagedRoots(config);
  if (roots.length === 0) return false;
  return roots.some((root) => isDirectOrNestedManagedChild(candidate, root));
}

export function isExclusiveWorktreeOccupant(input: {
  readonly threadId: ThreadShell["id"];
  readonly removedIds: ReadonlySet<ThreadShell["id"]>;
  readonly serverOccupantIds: ReadonlyArray<ThreadShell["id"]> | null;
}): boolean {
  if (input.serverOccupantIds === null) return false;
  if (!input.serverOccupantIds.includes(input.threadId)) return false;
  return !input.serverOccupantIds.some(
    (threadId) => threadId !== input.threadId && !input.removedIds.has(threadId),
  );
}

function worktreeComparisonKey(worktreePath: string): string {
  return parseManagedPath(worktreePath)?.key ?? normalizeProjectPathForComparison(worktreePath);
}

export function getOrphanedWorktreePathForThread(
  threads: ReadonlyArray<Pick<ThreadShell, "id" | "worktreePath">>,
  threadId: ThreadShell["id"],
): string | null {
  const targetThread = threads.find((thread) => thread.id === threadId);
  if (!targetThread) {
    return null;
  }

  const targetWorktreePath = targetThread.worktreePath?.trim();
  if (!targetWorktreePath) {
    return null;
  }

  // Threads can store one worktree as `/repo/wt` and `/repo/wt/`, and
  // confirming deletion force-removes the checkout for every thread on it.
  const targetKey = worktreeComparisonKey(targetWorktreePath);
  const isShared = threads.some(
    (thread) =>
      thread.id !== threadId &&
      thread.worktreePath != null &&
      thread.worktreePath.trim().length > 0 &&
      worktreeComparisonKey(thread.worktreePath) === targetKey,
  );

  return isShared ? null : targetWorktreePath;
}

export function formatWorktreePathForDisplay(worktreePath: string): string {
  const trimmed = worktreePath.trim();
  if (!trimmed) {
    return worktreePath;
  }

  const normalized = trimmed.replace(/\\/g, "/").replace(/\/+$/, "");
  const parts = normalized.split("/");
  const lastPart = parts[parts.length - 1]?.trim() ?? "";
  return lastPart.length > 0 ? lastPart : trimmed;
}
