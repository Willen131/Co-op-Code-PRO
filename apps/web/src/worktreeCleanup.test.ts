import { EnvironmentId, ProjectId, ProviderInstanceId, ThreadId } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import { DEFAULT_INTERACTION_MODE, DEFAULT_RUNTIME_MODE, type Thread } from "./types";
import { makeThreadFixture } from "./test-fixtures";
import {
  getOrphanedWorktreePathForThread,
  isExclusiveWorktreeOccupant,
  isManagedWorktreePath,
  resolveManagedWorktreeRoots,
} from "./worktreeCleanup";

const localEnvironmentId = EnvironmentId.make("environment-local");

function makeThread(overrides: Partial<Thread> = {}): Thread {
  return makeThreadFixture({
    id: ThreadId.make("thread-1"),
    environmentId: localEnvironmentId,
    projectId: ProjectId.make("project-1"),
    title: "Thread",
    modelSelection: {
      instanceId: ProviderInstanceId.make("codex"),
      model: "gpt-5.3-codex",
    },
    runtimeMode: DEFAULT_RUNTIME_MODE,
    interactionMode: DEFAULT_INTERACTION_MODE,
    runtime: null,
    messages: [],
    proposedPlans: [],
    createdAt: "2026-02-13T00:00:00.000Z",
    updatedAt: "2026-02-13T00:00:00.000Z",
    archivedAt: null,
    settledOverride: null,
    settledAt: null,
    deletedAt: null,
    latestRun: null,
    branch: null,
    worktreePath: null,
    ...overrides,
  });
}

describe("getOrphanedWorktreePathForThread", () => {
  it("returns null when another thread links to the same worktree", () => {
    const threads = [
      makeThread({
        id: ThreadId.make("thread-1"),
        worktreePath: "/tmp/repo/worktrees/feature-a",
      }),
      makeThread({
        id: ThreadId.make("thread-2"),
        worktreePath: "/tmp/repo/worktrees/feature-a",
      }),
    ];
    const result = getOrphanedWorktreePathForThread(threads, ThreadId.make("thread-1"));
    expect(result).toBeNull();
  });

  it.each([
    ["/tmp/repo/worktrees/feature-a", "/tmp/repo/worktrees/feature-a/"],
    ["/tmp/repo/worktrees/feature-a", "/tmp/repo/worktrees/feature-a//"],
    ["/tmp/repo//worktrees/feature-a", "/tmp/repo/worktrees/feature-a"],
    ["C:\\repo\\worktrees\\feature-a", "c:/repo/worktrees/feature-a/"],
    ["\\\\?\\C:\\repo\\worktrees\\feature-a", "C:/repo//worktrees/feature-a/"],
  ])("treats %s and %s as the same worktree", (targetPath, otherPath) => {
    const threads = [
      makeThread({ id: ThreadId.make("thread-1"), worktreePath: targetPath }),
      makeThread({ id: ThreadId.make("thread-2"), worktreePath: otherPath }),
    ];
    expect(getOrphanedWorktreePathForThread(threads, ThreadId.make("thread-1"))).toBeNull();
    expect(getOrphanedWorktreePathForThread(threads, ThreadId.make("thread-2"))).toBeNull();
  });

  it("keeps case-sensitive POSIX worktrees apart", () => {
    const threads = [
      makeThread({ id: ThreadId.make("thread-1"), worktreePath: "/tmp/repo/worktrees/Feature" }),
      makeThread({ id: ThreadId.make("thread-2"), worktreePath: "/tmp/repo/worktrees/feature" }),
    ];
    expect(getOrphanedWorktreePathForThread(threads, ThreadId.make("thread-1"))).toBe(
      "/tmp/repo/worktrees/Feature",
    );
  });

  it("ignores threads linked to different worktrees", () => {
    const threads = [
      makeThread({
        id: ThreadId.make("thread-1"),
        worktreePath: "/tmp/repo/worktrees/feature-a",
      }),
      makeThread({
        id: ThreadId.make("thread-2"),
        worktreePath: "/tmp/repo/worktrees/feature-b",
      }),
    ];
    const result = getOrphanedWorktreePathForThread(threads, ThreadId.make("thread-1"));
    expect(result).toBe("/tmp/repo/worktrees/feature-a");
  });
});

describe("resolveManagedWorktreeRoots", () => {
  it("derives sibling worktrees only when scratchWorkspaceRoot ends strictly with /scratch", () => {
    expect(
      resolveManagedWorktreeRoots({
        scratchWorkspaceRoot: "/tmp/coop-test-home/scratch",
      }),
    ).toEqual(["/tmp/coop-test-home/worktrees"]);
    expect(
      resolveManagedWorktreeRoots({
        scratchWorkspaceRoot: "/tmp/coop-test-home/scratch/",
      }),
    ).toEqual(["/tmp/coop-test-home/worktrees"]);
    expect(
      resolveManagedWorktreeRoots({
        scratchWorkspaceRoot: "C:\\Temp\\coop-test-home\\Scratch\\",
      }),
    ).toEqual(["c:/temp/coop-test-home/worktrees"]);
  });

  it.each([
    "/tmp/coop-test-home/my-scratch",
    "/tmp/coop-test-home/scratch2",
    "/tmp/coop-test-home/scratch/nested",
    "/tmp/coop-test-home/Scratch",
    "/tmp/project",
    "scratch",
    "./scratch",
    "~/scratch",
    "/tmp/coop-test-home/../scratch",
  ])("ignores non-matching or unsafe scratchWorkspaceRoot %s", (scratchWorkspaceRoot) => {
    expect(resolveManagedWorktreeRoots({ scratchWorkspaceRoot })).toEqual([]);
  });

  it("merges and deduplicates worktreesDirectory and previousWorktreesDirectories while filtering invalid roots", () => {
    const roots = resolveManagedWorktreeRoots({
      scratchWorkspaceRoot: "C:\\Temp\\coop-home\\scratch",
      settings: {
        worktreesDirectory: "D:\\Temp\\Active-WT\\",
        previousWorktreesDirectories: [
          "d:/temp/active-wt",
          "E:/Temp/Legacy-WT",
          "/",
          "C:\\",
          "D:/",
          "~/worktrees",
          "relative/wt",
          "\\\\server\\share\\wt",
          "//server/share/wt",
          "\\\\?\\UNC\\server\\share\\wt",
          "C:\\Temp\\bad\\..\\wt",
          "C:\\Temp\\bad\\.\\wt",
        ],
      },
    });
    expect(roots).toEqual([
      "c:/temp/coop-home/worktrees",
      "d:/temp/active-wt",
      "e:/temp/legacy-wt",
    ]);
  });

  it("returns empty roots when config is unknown", () => {
    expect(resolveManagedWorktreeRoots(undefined)).toEqual([]);
    expect(resolveManagedWorktreeRoots(null)).toEqual([]);
    expect(resolveManagedWorktreeRoots({})).toEqual([]);
  });
});

describe("isManagedWorktreePath", () => {
  const posixConfig = {
    scratchWorkspaceRoot: "/tmp/coop-home/scratch",
    settings: {
      worktreesDirectory: "/tmp/custom-wt",
      previousWorktreesDirectories: ["/tmp/legacy-wt"],
    },
    projectWorkspaceRoot: "/tmp/repos/app",
  };
  const winConfig = {
    scratchWorkspaceRoot: "C:\\Temp\\Coop-Home\\scratch",
    settings: {
      worktreesDirectory: "D:\\Temp\\Custom-WT",
      previousWorktreesDirectories: ["E:/Temp/Legacy-WT"],
    },
    projectWorkspaceRoot: "C:\\Temp\\Repos\\App",
  };

  it.each([
    "/tmp/coop-home/worktrees/flat-id",
    "/tmp/coop-home/worktrees/app/feat-1234",
    "/tmp/coop-home/worktrees/app/feat-1234/",
    "/tmp/custom-wt/flat-id",
    "/tmp/legacy-wt/app/old-branch",
  ])("accepts managed POSIX depth 1 or 2 checkout %s", (candidate) => {
    expect(isManagedWorktreePath(candidate, posixConfig)).toBe(true);
  });

  it.each([
    "C:\\Temp\\Coop-Home\\worktrees\\flat-id",
    "c:/temp/coop-home/WORKTREES/App/Feat-1/",
    "\\\\?\\C:\\Temp\\Coop-Home\\worktrees\\App\\Feat-1",
    "d:/temp/custom-wt/wt-1",
    "E:\\Temp\\Legacy-WT\\Repo\\Branch",
  ])("accepts managed Windows checkout across case and slash variants %s", (candidate) => {
    expect(isManagedWorktreePath(candidate, winConfig)).toBe(true);
  });

  it.each([
    "/tmp/coop-home/worktrees",
    "/tmp/coop-home/worktrees/app/feat-1/nested",
    "/tmp/coop-home/worktrees/./flat-id",
    "/tmp/coop-home/worktrees/app/../flat-id",
    "/tmp/coop-home/worktrees/..",
    "/tmp/coop-home/worktrees-other/flat-id",
    "/tmp/coop-home/Worktrees/flat-id",
    "/tmp/coop-home/scratch/2026-06-10-task",
    "/tmp/external/wt-1",
    "/",
    "relative/wt-1",
    "~/worktrees/flat-id",
    "/tmp/repos/app",
  ])("rejects unmanaged, traversal, depth-invalid, or external POSIX path %s", (candidate) => {
    expect(isManagedWorktreePath(candidate, posixConfig)).toBe(false);
  });

  it.each([
    "C:\\Temp\\Coop-Home\\worktrees",
    "C:\\Temp\\Coop-Home\\worktrees\\a\\b\\c",
    "C:\\Temp\\Coop-Home\\worktrees\\.\\wt-1",
    "C:\\Temp\\Coop-Home\\worktrees\\a\\..\\b",
    "F:\\Temp\\Coop-Home\\worktrees\\wt-1",
    "C:\\",
    "C:Temp\\Coop-Home\\worktrees\\wt-1",
    "\\\\server\\share\\worktrees\\wt-1",
    "\\\\?\\UNC\\server\\share\\worktrees\\wt-1",
  ])("rejects unmanaged or invalid Windows path %s", (candidate) => {
    expect(isManagedWorktreePath(candidate, winConfig)).toBe(false);
  });

  it("rejects unknown config, project root, and ancestors of project root", () => {
    expect(isManagedWorktreePath("/tmp/coop-home/worktrees/wt-1", undefined)).toBe(false);
    expect(isManagedWorktreePath("/tmp/coop-home/worktrees/wt-1", {})).toBe(false);
    expect(
      isManagedWorktreePath("/tmp/coop-home/worktrees/in-wt-project", {
        scratchWorkspaceRoot: "/tmp/coop-home/scratch",
        projectWorkspaceRoot: "/tmp/coop-home/worktrees/in-wt-project",
      }),
    ).toBe(false);
    expect(
      isManagedWorktreePath("/tmp/coop-home/worktrees/in-wt-project", {
        scratchWorkspaceRoot: "/tmp/coop-home/scratch",
        projectWorkspaceRoot: "/tmp/coop-home/worktrees/in-wt-project/sub",
      }),
    ).toBe(false);
    expect(
      isManagedWorktreePath("c:/temp/coop-home/worktrees/myrepo", {
        scratchWorkspaceRoot: "C:\\Temp\\Coop-Home\\scratch",
        projectWorkspaceRoot: "C:\\Temp\\Coop-Home\\worktrees\\MyRepo",
      }),
    ).toBe(false);
    expect(
      isManagedWorktreePath("/tmp/coop-home/worktrees/wt-1", {
        scratchWorkspaceRoot: "/tmp/coop-home/scratch",
        projectWorkspaceRoot: null,
      }),
    ).toBe(false);
  });
});

describe("isExclusiveWorktreeOccupant", () => {
  const thread1 = ThreadId.make("thread-1");
  const thread2 = ThreadId.make("thread-2");
  const sideChat = ThreadId.make("side-chat");

  it("allows exclusive ownership and ignores co-deleted threads", () => {
    expect(
      isExclusiveWorktreeOccupant({
        threadId: thread1,
        removedIds: new Set([sideChat]),
        serverOccupantIds: [thread1, sideChat],
      }),
    ).toBe(true);
  });

  it("rejects shared, unknown, or unconfirmed occupancy", () => {
    expect(
      isExclusiveWorktreeOccupant({
        threadId: thread1,
        removedIds: new Set(),
        serverOccupantIds: [thread1, thread2],
      }),
    ).toBe(false);
    expect(
      isExclusiveWorktreeOccupant({
        threadId: thread1,
        removedIds: new Set(),
        serverOccupantIds: null,
      }),
    ).toBe(false);
    expect(
      isExclusiveWorktreeOccupant({
        threadId: thread1,
        removedIds: new Set(),
        serverOccupantIds: [],
      }),
    ).toBe(false);
  });
});
