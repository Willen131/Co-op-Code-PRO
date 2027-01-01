import * as DateTime from "effect/DateTime";
import { expect, it } from "vite-plus/test";
import { deriveContextOutputGroups } from "./threadDetailsContext.logic";

const workspaceRoot = "/repo";
const checkpoint = (n: number, path: string, kind: string, oldPath?: string) => ({
  status: "ready" as const,
  runId: "r" + n,
  capturedAt: DateTime.makeUnsafe(n * 100),
  ordinalWithinScope: n,
  files: [{ path, kind, additions: 2, deletions: 1, ...(oldPath ? { oldPath } : {}) }],
});
const change = (n: number, fileName: string) => ({
  item: {
    type: "file_change" as const,
    runId: "r" + n,
    fileName,
    updatedAt: DateTime.makeUnsafe(n * 100 - 1),
  },
});

it("keeps identical paths, deletions and rename history local to each worktree", () => {
  const path = "中文 目录/a.ts";
  const renamed = "中文 目录/b.ts";
  const input = {
    workspaceRoot: "F:/B",
    repositoryRoot: "F:/B",
    checkpointScopes: [
      { id: "a", cwd: "F:\\A", runId: "r1" },
      { id: "b", cwd: "f:\\b\\", runId: "r2" },
    ],
    checkpoints: [
      { ...checkpoint(1, path, "added"), scopeId: "a" },
      { ...checkpoint(2, path, "modified"), scopeId: "b" },
      { ...checkpoint(3, path, "deleted"), scopeId: "a" },
    ],
    turnItems: [change(1, path), change(2, path), change(3, path)],
  };
  const deleted = {
    fullPath: "F:/A/" + path,
    relativePath: null,
    deleted: true,
    additions: 4,
    deletions: 2,
  };
  expect(deriveContextOutputGroups(input).changed).toMatchObject([
    deleted,
    { fullPath: "F:/B/" + path, relativePath: path, deleted: false, additions: 2, deletions: 1 },
  ]);
  const switching = deriveContextOutputGroups({ ...input, repositoryRoot: "F:/A" });
  expect(switching.changed.map((file) => file.fullPath)).toEqual(["F:/A/" + path, "F:/B/" + path]);
  const moved = deriveContextOutputGroups({
    ...input,
    checkpoints: [
      ...input.checkpoints,
      { ...checkpoint(4, renamed, "renamed", path), scopeId: "b" },
    ],
  });
  expect(moved.changed).toMatchObject([
    { fullPath: "F:/B/" + renamed, deleted: false, additions: 4, deletions: 2 },
    deleted,
  ]);
});

it("matches legacy moves, fallback writes and assistant links against the original run cwd", () => {
  const groups = deriveContextOutputGroups({
    workspaceRoot: "/B",
    checkpointScopes: [
      { id: "a", cwd: "/A", runId: "r1" },
      { id: "b", cwd: "/B" },
    ],
    checkpoints: [
      { ...checkpoint(1, "a.ts", "added"), scopeId: "a" },
      { ...checkpoint(2, "a.ts", "added"), scopeId: "b" },
      { ...checkpoint(3, "b.ts", "renamed"), scopeId: "a" },
      { ...checkpoint(4, "ignored.ts", "modified"), scopeId: "a", status: "error" },
    ],
    turnItems: [
      { item: { ...change(3, "b.ts").item, changes: [{ path: "b.ts", oldPath: "a.ts" }] } },
      change(4, "extra.ts"),
    ],
    messages: [
      { role: "assistant", streaming: false, runId: "r3", text: "[old](a.ts) [notes](notes.md)" },
      { role: "assistant", streaming: false, runId: "r2", text: "[notes](notes.md)" },
    ],
  });
  expect(groups.changed).toMatchObject([
    { fullPath: "/A/extra.ts", relativePath: null, source: "file_change" },
    { fullPath: "/A/b.ts", relativePath: null, additions: 4 },
    { fullPath: "/B/a.ts", relativePath: "a.ts", additions: 2 },
  ]);
  expect(groups.referenced.map((file) => file.fullPath)).toEqual(["/B/notes.md", "/A/notes.md"]);
});

it("never rebases unresolved scopes or escaping Git paths onto the active worktree", () => {
  const groups = deriveContextOutputGroups({
    workspaceRoot: "/B",
    checkpointScopes: [
      { id: "a", cwd: "/A" },
      { id: "bad", cwd: "relative" },
    ],
    checkpoints: [
      { ...checkpoint(1, "missing.ts", "modified"), scopeId: "missing" },
      { ...checkpoint(2, "invalid.ts", "modified"), scopeId: "bad" },
      { ...checkpoint(3, "../B/escape.ts", "added"), scopeId: "a" },
      { ...checkpoint(4, "valid.ts", "added"), scopeId: "a" },
    ],
    turnItems: [change(1, "missing.ts")],
    messages: [{ role: "assistant", streaming: false, runId: "r2", text: "[bad](invalid.ts)" }],
  });
  expect(groups.changed).toMatchObject([{ fullPath: "/A/valid.ts", relativePath: null }]);
  expect(groups.referenced).toEqual([]);
});

it("ignores assistant links from rolled-back runs but keeps unscoped links", () => {
  const message = { role: "assistant", streaming: false } as const;
  const groups = deriveContextOutputGroups({
    workspaceRoot,
    runs: [{ id: "r1", status: "rolled_back" }],
    messages: [
      { ...message, runId: "r1", text: "[old](old.ts)" },
      { ...message, runId: null, text: "[notes](notes.md)" },
      { ...message, runId: "r2", text: "[new](new.ts)" },
    ],
  });
  expect(groups.referenced.map((file) => file.name)).toEqual(["new.ts", "notes.md"]);
});

it("fills in a legacy checkpoint move before summing subsequent edits", () => {
  const groups = deriveContextOutputGroups({
    workspaceRoot: "/repo/app",
    repositoryRoot: "/repo",
    checkpoints: [
      checkpoint(1, "app/a.ts", "added"),
      checkpoint(2, "app/b.ts", "renamed"),
      checkpoint(3, "app/b.ts", "modified"),
    ],
    turnItems: [
      {
        item: {
          ...change(2, "a.ts").item,
          changes: [{ oldPath: "a.ts", path: "b.ts", operation: "update" }],
        },
      },
      change(1, "a.ts"),
      change(2, "a.ts"),
    ],
    messages: [{ role: "assistant", streaming: false, text: "[old](a.ts)" }],
  });
  expect(groups.changed).toMatchObject([
    { name: "b.ts", source: "checkpoint", kind: "modified", additions: 6, deletions: 3 },
  ]);
  expect(groups.referenced).toEqual([]);
});

it("retains exact legacy checkpoint counts and accepts a later recreation of the source", () => {
  const move = {
    item: {
      type: "dynamic_tool" as const,
      toolName: "mcp__filesystem__move_file",
      runId: "r2",
      input: { arguments: { source: "a.ts", destination: "b.ts" } },
    },
  };
  const input = {
    workspaceRoot,
    checkpoints: [checkpoint(2, "b.ts", "added")],
    turnItems: [change(1, "a.ts"), move],
  };
  const destination = { name: "b.ts", source: "checkpoint", additions: 2, deletions: 1 };
  expect(deriveContextOutputGroups(input).changed).toMatchObject([destination]);
  const restored = deriveContextOutputGroups({
    ...input,
    turnItems: [...input.turnItems, change(3, "a.ts")],
  });
  expect(restored.changed).toMatchObject([{ name: "a.ts", additions: null }, destination]);
});

it("prefers explicit checkpoint sources over conflicting tool moves", () => {
  const groups = deriveContextOutputGroups({
    workspaceRoot,
    checkpoints: [checkpoint(1, "a.ts", "added"), checkpoint(2, "b.ts", "renamed", "a.ts")],
    turnItems: [
      {
        item: {
          ...change(2, "c.ts").item,
          changes: [{ oldPath: "c.ts", path: "b.ts" }],
        },
      },
    ],
    messages: [{ role: "assistant", streaming: false, text: "[c](c.ts)" }],
  });
  expect(groups.changed).toMatchObject([{ name: "b.ts", additions: 4, deletions: 2 }]);
  expect(groups.referenced).toMatchObject([{ name: "c.ts" }]);
});

it("moves stats across a rename chain, suppressing old tools and stale references", () => {
  const groups = deriveContextOutputGroups({
    workspaceRoot,
    checkpoints: [
      checkpoint(3, "c.ts", "renamed", "b.ts"),
      checkpoint(1, "a.ts", "added"),
      checkpoint(2, "b.ts", "renamed", "a.ts"),
    ],
    turnItems: [change(1, "a.ts"), change(2, "b.ts")],
    messages: [{ role: "assistant", streaming: false, text: "[old](a.ts) [changed](c.ts)" }],
  });
  expect(groups.totalCount).toBe(1);
  expect(groups.changed[0]).toMatchObject({ fullPath: "/repo/c.ts", additions: 6, deletions: 3 });
});

it("allows a newer write to recreate a deletion, but not old, same-run or undated writes", () => {
  const checkpoints = [checkpoint(2, "x.ts", "deleted")];
  for (const tool of [
    change(1, "x.ts"),
    change(2, "x.ts"),
    { item: { type: "file_change" as const, fileName: "x.ts", runId: null } },
  ]) {
    expect(
      deriveContextOutputGroups({ workspaceRoot, checkpoints, turnItems: [tool] }).changed[0]
        ?.deleted,
    ).toBe(true);
  }
  const groups = deriveContextOutputGroups({
    workspaceRoot,
    checkpoints,
    turnItems: [change(3, "x.ts")],
  });
  expect(groups.changed[0]).toMatchObject({
    deleted: false,
    source: "file_change",
    kind: null,
    additions: null,
  });
});

it("handles tool-only moves, deletes and recreation with no checkpoint", () => {
  const move = {
    item: {
      ...change(2, "a.ts").item,
      changes: [{ path: "b.ts", operation: "update", oldPath: "a.ts" }],
    },
  };
  const remove = {
    item: { ...change(3, "b.ts").item, changes: [{ path: "b.ts", operation: "delete" }] },
  };
  const turnItems = [change(1, "a.ts"), move, remove];
  expect(deriveContextOutputGroups({ workspaceRoot, turnItems }).changed).toMatchObject([
    { name: "b.ts", deleted: true },
  ]);
  expect(
    deriveContextOutputGroups({ workspaceRoot, turnItems: [...turnItems, change(4, "b.ts")] })
      .changed,
  ).toMatchObject([{ name: "b.ts", deleted: false }]);
});

it("does not let delayed older tool rows undo a move or deletion", () => {
  const moved = {
    item: {
      ...change(3, "a.ts").item,
      changes: [{ path: "b.ts", oldPath: "a.ts", operation: "update" }],
    },
  };
  const deleted = {
    item: { ...change(4, "b.ts").item, changes: [{ path: "b.ts", operation: "delete" }] },
  };
  const groups = deriveContextOutputGroups({
    workspaceRoot,
    turnItems: [moved, deleted, change(1, "a.ts"), change(2, "b.ts")],
  });
  expect(groups.changed).toMatchObject([{ name: "b.ts", deleted: true }]);
});

it("uses run ordinals when tool timestamps are missing", () => {
  const groups = deriveContextOutputGroups({
    workspaceRoot,
    runs: [
      { id: "r3", status: "completed", ordinal: 3 },
      { id: "r2", status: "completed", ordinal: 2 },
    ],
    checkpoints: [checkpoint(2, "x.ts", "deleted")],
    turnItems: [{ item: { type: "file_change", runId: "r3", fileName: "x.ts" } }],
  });
  expect(groups.changed[0]?.deleted).toBe(false);
});
