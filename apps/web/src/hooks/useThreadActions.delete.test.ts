import { scopeThreadRef, scopedThreadKey } from "@coop-code/client-runtime/environment";
import * as ThreadUndo from "@coop-code/client-runtime/state/thread-undo";
import {
  AuthOrchestrationOperateScope,
  EnvironmentId,
  ProjectId,
  ThreadId,
  type OrchestrationV2CreationSource,
  type ScopedThreadRef,
} from "@coop-code/contracts";
import { AsyncResult } from "effect/reactivity";
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

import type { ConfirmationChoice } from "../confirmDialog";
import { useDiffPanelStore } from "../diffPanelStore";
import { browserMiniPlayerSource, usePreviewMiniPlayerStore } from "../previewMiniPlayerStore";
import { useRightPanelStore } from "../rightPanelStore";

interface MockThread {
  environmentId: EnvironmentId;
  id: ThreadId;
  projectId: ProjectId;
  title: string;
  branch: string | null;
  worktreePath: string | null;
  lineage: {
    parentThreadId: ThreadId | null;
    relationshipToParent: "fork" | "subagent" | null;
    rootThreadId: ThreadId;
    sideChat?: boolean;
  };
  creationSource?: OrchestrationV2CreationSource;
  source?: { creationSource?: OrchestrationV2CreationSource };
  runtime: null;
  settledOverride: null;
  createdAt: string;
  updatedAt: string;
}

const state = vi.hoisted(() => ({
  confirmThreadDelete: true,
  hasLocalApi: true,
  serverConfig: {
    shellThreadFamilies: true,
    scratchWorkspaceRoot: "/scratch",
    environment: { capabilities: { deleteThreadWithScratchFolder: false } },
  },
  threads: [] as MockThread[],
  familyByThreadId: new Map<string, MockThread[]>(),
  familyQueries: [] as { environmentId: string; input: unknown }[],
  requests: [] as { action: string; environmentId: string; input: Record<string, unknown> }[],
  evictions: [] as { environmentId: EnvironmentId; threadIds: readonly ThreadId[] }[],
  effects: [] as string[],
  routeRef: null as ScopedThreadRef | null,
  navigations: [] as unknown[],
  confirm: vi.fn<(message: string, options?: unknown) => Promise<boolean>>(),
  confirmChoices:
    vi.fn<
      (message: string, options: { choices: readonly ConfirmationChoice[] }) => Promise<boolean>
    >(),
}));

vi.mock("../confirmDialog", () => ({ requestConfirmDialog: state.confirmChoices }));
vi.mock("react", () => ({
  useCallback: (cb: unknown) => cb,
  useMemo: (fn: () => unknown) => fn(),
  useRef: (current: unknown) => ({ current }),
}));
vi.mock("@tanstack/react-router", () => ({
  useRouter: () => ({
    state: { location: { href: "/" }, matches: [{ params: {} }] },
    history: { subscribe: () => () => {} },
    navigate: async (target: unknown) => {
      state.navigations.push(target);
    },
  }),
}));
vi.mock("../threadRoutes", () => ({
  resolveThreadRouteRef: () => state.routeRef,
  buildThreadRouteParams: (ref: ScopedThreadRef) => ref,
}));
vi.mock("../state/session", () => ({
  environmentSession: { sessionStateAtom: "session" },
  readEnvironmentScope: (_env: string, scope: string) => scope === AuthOrchestrationOperateScope,
}));
vi.mock("../state/use-atom-command", () => ({
  useAtomCommand:
    (command: string | { readonly tag: string }) =>
    async (request: { environmentId: string; input: Record<string, unknown> }) => {
      const action = typeof command === "string" ? command : command.tag;
      state.requests.push({ action, ...request });
      if (typeof request.input.worktreePath === "string") {
        return AsyncResult.success({ folderCleanupError: null });
      }
      return AsyncResult.success(undefined);
    },
}));
vi.mock("../state/use-atom-query-runner", () => ({
  useAtomQueryRunner:
    (family: unknown) => async (query: { environmentId: string; input: { threadId?: string } }) => {
      if (family === "threadFamily") {
        state.familyQueries.push(query);
        const threads = state.familyByThreadId.get(query.input.threadId ?? "") ?? [];
        return AsyncResult.success({ threads });
      }
      return AsyncResult.success({ authenticated: true, scopes: [AuthOrchestrationOperateScope] });
    },
}));
vi.mock("../state/orchestration", () => ({
  orchestrationEnvironment: { threadFamily: "threadFamily", worktreeThreadIds: "worktree" },
}));
vi.mock("../state/server", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../state/server")>();
  const { Atom } = await import("effect/reactivity");
  return {
    ...actual,
    environmentServerConfigsAtom: Atom.make(new Map([["env-1", state.serverConfig]])),
  };
});
vi.mock("../state/threads", () => ({
  evictDeletedThreads: (environmentId: EnvironmentId, threadIds: readonly ThreadId[]) =>
    state.evictions.push({ environmentId, threadIds }),
  threadEnvironment: Object.fromEntries(
    [
      "archive",
      "unarchive",
      "delete",
      "settle",
      "unsettle",
      "pin",
      "unpin",
      "reorderPin",
      "reorderActive",
      "snooze",
      "unsnooze",
      "stopSession",
    ].map((action) => [action, action]),
  ),
}));
vi.mock("../state/vcs", () => ({
  vcsEnvironment: { removeWorktree: "removeWorktree", refreshStatus: "refreshStatus" },
}));
vi.mock("../state/entities", () => ({
  readEnvironmentServerConfigLoaded: () => true,
  readThreadShell: (ref: ScopedThreadRef) =>
    state.threads.find((t) => t.environmentId === ref.environmentId && t.id === ref.threadId) ??
    null,
  readThreadShells: () => state.threads,
  readEnvironmentThreadRefs: (environmentId: EnvironmentId) =>
    state.threads
      .filter((t) => t.environmentId === environmentId)
      .map((t) => ({ environmentId, threadId: t.id })),
  readProject: () => ({ workspaceRoot: "/project" }),
  readDelegatedUnderParent: () => new Set<string>(),
}));
vi.mock("../composerDraftStore", () => ({
  useComposerDraftStore: (select: (store: unknown) => unknown) =>
    select({
      clearDraftThread: (ref: ScopedThreadRef) => state.effects.push(`clear-draft:${ref.threadId}`),
      clearProjectDraftThreadById: (_projectRef: unknown, ref: ScopedThreadRef) =>
        state.effects.push(`clear-project-draft:${ref.threadId}`),
    }),
}));
vi.mock("../terminalUiStateStore", () => ({
  useTerminalUiStateStore: (select: (store: unknown) => unknown) =>
    select({
      clearTerminalUiState: (ref: ScopedThreadRef) =>
        state.effects.push(`clear-terminal:${ref.threadId}`),
    }),
}));
vi.mock("../uiStateStore", () => ({
  useUiStateStore: (select: (store: unknown) => unknown) => select({ markThreadVisited: () => {} }),
}));
vi.mock("../lib/archivedThreadsState", () => ({
  refreshArchivedThreadsForEnvironment: () => state.effects.push("refresh-archive"),
}));
vi.mock("../lib/composerDraftUploads", () => ({
  releaseComposerDraftUploads: (ref: ScopedThreadRef) =>
    state.effects.push(`release-uploads:${ref.threadId}`),
}));
vi.mock("../localApi", () => ({
  readLocalApi: () => (state.hasLocalApi ? { dialogs: { confirm: state.confirm } } : undefined),
}));
vi.mock("../components/ui/toast", () => ({
  stackedThreadToast: (toast: unknown) => toast,
  toastManager: { add: () => {} },
}));
vi.mock("./useHandleNewThread", () => ({ useNewThreadHandler: () => async () => {} }));
vi.mock("./useSettings", () => ({
  useClientSettings: (select: (settings: unknown) => unknown) =>
    select({
      sidebarThreadSortOrder: "created_at",
      confirmThreadDelete: state.confirmThreadDelete,
      confirmThreadUnpin: true,
    }),
}));

import { useThreadActions } from "./useThreadActions";

const env1 = EnvironmentId.make("env-1");
const proj1 = ProjectId.make("proj-1");
const tid = (id: string) => ThreadId.make(id);
const refOf = (id: string) => scopeThreadRef(env1, tid(id));

function makeThread(
  id: string,
  opts: {
    parentId?: string | null;
    rel?: "fork" | "subagent" | null;
    sideChat?: boolean;
    creationSource?: OrchestrationV2CreationSource;
    createdAt?: string;
  } = {},
): MockThread {
  const threadId = tid(id);
  const createdAt = opts.createdAt ?? "2026-01-01T00:00:00.000Z";
  return {
    environmentId: env1,
    id: threadId,
    projectId: proj1,
    title: id,
    branch: null,
    worktreePath: null,
    lineage: {
      parentThreadId: opts.parentId ? tid(opts.parentId) : null,
      relationshipToParent: opts.rel ?? null,
      rootThreadId: tid("parent"),
      ...(opts.sideChat ? { sideChat: true } : {}),
    },
    creationSource: opts.creationSource ?? "web",
    source: { creationSource: opts.creationSource ?? "web" },
    runtime: null,
    settledOverride: null,
    createdAt,
    updatedAt: createdAt,
  };
}

function seedStateFor(id: string) {
  const ref = refOf(id);
  useRightPanelStore.getState().show(ref);
  useDiffPanelStore.getState().selectGitScope(ref, "branch");
  usePreviewMiniPlayerStore.getState().open(ref, browserMiniPlayerSource("tab"));
  return ThreadUndo.begin("settle", scopedThreadKey(ref));
}

function hasPanelState(id: string): boolean {
  const key = scopedThreadKey(refOf(id));
  return (
    key in useRightPanelStore.getState().byThreadKey ||
    key in useDiffPanelStore.getState().byThreadKey ||
    key in usePreviewMiniPlayerStore.getState().byThreadKey
  );
}

function buildRichFamily(): MockThread[] {
  return [
    makeThread("parent", { createdAt: "2026-01-01T00:00:00.000Z" }),
    makeThread("app-child", { parentId: "parent", rel: "subagent", creationSource: "mcp" }),
    makeThread("app-grandchild", {
      parentId: "app-child",
      rel: "subagent",
      creationSource: "server",
    }),
    makeThread("provider-child", {
      parentId: "parent",
      rel: "subagent",
      creationSource: "provider",
    }),
    makeThread("child-provider", {
      parentId: "app-child",
      rel: "subagent",
      creationSource: "provider",
    }),
    makeThread("parent-side", { parentId: "parent", rel: "fork", sideChat: true }),
    makeThread("child-side", { parentId: "app-child", rel: "fork", sideChat: true }),
    makeThread("fork", { parentId: "parent", rel: "fork", createdAt: "2026-01-02T00:00:00.000Z" }),
    makeThread("sibling", { createdAt: "2026-01-03T00:00:00.000Z" }),
  ];
}

beforeEach(() => {
  state.confirmThreadDelete = true;
  state.hasLocalApi = true;
  state.serverConfig.shellThreadFamilies = true;
  state.threads = buildRichFamily();
  state.familyByThreadId = new Map([["parent", state.threads]]);
  state.familyQueries = [];
  state.requests = [];
  state.evictions = [];
  state.effects = [];
  state.routeRef = null;
  state.navigations = [];
  state.confirm.mockReset().mockResolvedValue(true);
  state.confirmChoices.mockReset().mockResolvedValue(true);
  useRightPanelStore.setState(useRightPanelStore.getInitialState(), true);
  useDiffPanelStore.setState(useDiffPanelStore.getInitialState(), true);
  usePreviewMiniPlayerStore.setState(usePreviewMiniPlayerStore.getInitialState(), true);
});

describe("confirmAndDeleteThread family and cleanup regressions", () => {
  it("defaults delegated children checked, excludes provider subagents, cleans all deleted members, and keeps forks", async () => {
    const claims = {
      parent: seedStateFor("parent"),
      appChild: seedStateFor("app-child"),
      providerChild: seedStateFor("provider-child"),
      childSide: seedStateFor("child-side"),
      fork: seedStateFor("fork"),
    };
    state.confirmChoices.mockImplementation(async (_message, { choices }) => {
      expect(choices).toHaveLength(1);
      expect(choices[0]?.defaultChecked).toBe(true);
      expect(choices[0]?.items?.map((item) => item.id)).toEqual([
        tid("app-child"),
        tid("app-grandchild"),
      ]);
      // Confirm without clicking the checkbox: pre-populated IDs must still be sent.
      return true;
    });

    const result = await useThreadActions().confirmAndDeleteThread(refOf("parent"));
    expect(result._tag).toBe("Success");
    expect(state.requests).toEqual([
      {
        action: "delete",
        environmentId: env1,
        input: {
          threadId: tid("parent"),
          delegatedThreadIds: [tid("app-child"), tid("app-grandchild")],
        },
      },
    ]);
    const expectedDeleted = [
      tid("parent"),
      tid("app-child"),
      tid("app-grandchild"),
      tid("provider-child"),
      tid("parent-side"),
      tid("child-provider"),
      tid("child-side"),
    ];
    expect(state.evictions).toEqual([{ environmentId: env1, threadIds: expectedDeleted }]);
    for (const id of expectedDeleted) {
      expect(state.effects).toContain(`release-uploads:${id}`);
      expect(state.effects).toContain(`clear-draft:${id}`);
      expect(state.effects).toContain(`clear-terminal:${id}`);
      expect(hasPanelState(id)).toBe(false);
    }
    expect(claims.parent.isCurrent()).toBe(false);
    expect(claims.appChild.isCurrent()).toBe(false);
    expect(claims.providerChild.isCurrent()).toBe(false);
    expect(claims.childSide.isCurrent()).toBe(false);
    expect(claims.fork.isCurrent()).toBe(true);
    expect(hasPanelState("fork")).toBe(true);
    expect(state.effects).not.toContain("clear-draft:fork");
  });

  it("sends an explicit empty selection to keep children on the folder-delete RPC", async () => {
    const result = await useThreadActions().deleteThread(refOf("parent"), {
      scratchPath: "/scratch/parent",
    });
    expect(result._tag).toBe("Success");
    expect(state.requests[0]?.input).toEqual({
      threadId: tid("parent"),
      worktreePath: "/scratch/parent",
      delegatedThreadIds: [],
    });
    expect(state.evictions[0]?.threadIds).toContain(tid("parent-side"));
    expect(state.evictions[0]?.threadIds).not.toContain(tid("app-child"));
    expect(state.evictions[0]?.threadIds).not.toContain(tid("child-side"));
  });

  it("preserves the delegated subtree and its implicit children when unchecked", async () => {
    const childClaim = seedStateFor("app-child");
    const childSideClaim = seedStateFor("child-side");
    const providerClaim = seedStateFor("provider-child");
    state.routeRef = refOf("app-child");
    state.confirmChoices.mockImplementation(async (_message, { choices }) => {
      choices[0]?.onChange(false);
      return true;
    });

    const result = await useThreadActions().confirmAndDeleteThread(refOf("parent"));
    expect(result._tag).toBe("Success");
    expect(state.requests[0]?.input).toEqual({ threadId: tid("parent") });
    expect(state.evictions).toEqual([
      {
        environmentId: env1,
        threadIds: [tid("parent"), tid("provider-child"), tid("parent-side")],
      },
    ]);
    expect(childClaim.isCurrent()).toBe(true);
    expect(childSideClaim.isCurrent()).toBe(true);
    expect(providerClaim.isCurrent()).toBe(false);
    expect(hasPanelState("app-child")).toBe(true);
    expect(hasPanelState("child-side")).toBe(true);
    expect(state.navigations).toEqual([]);
  });

  it.each([
    { label: "confirmThreadDelete disabled", confirmThreadDelete: false, hasLocalApi: true },
    { label: "localApi unavailable", confirmThreadDelete: true, hasLocalApi: false },
  ])(
    "still deletes app-delegated children when $label",
    async ({ confirmThreadDelete, hasLocalApi }) => {
      state.confirmThreadDelete = confirmThreadDelete;
      state.hasLocalApi = hasLocalApi;
      const result = await useThreadActions().confirmAndDeleteThread(refOf("parent"));
      expect(result._tag).toBe("Success");
      expect(state.confirm).not.toHaveBeenCalled();
      expect(state.confirmChoices).not.toHaveBeenCalled();
      expect(state.requests[0]?.input).toEqual({
        threadId: tid("parent"),
        delegatedThreadIds: [tid("app-child"), tid("app-grandchild")],
      });
    },
  );
});

describe("capability off, archived delete, route fallback, and bulk delete", () => {
  it("falls back to local shells when shellThreadFamilies capability is off", async () => {
    state.serverConfig.shellThreadFamilies = false;
    const result = await useThreadActions().confirmAndDeleteThread(refOf("parent"));
    expect(result._tag).toBe("Success");
    expect(state.familyQueries).toEqual([]);
    expect(state.requests[0]?.input).toEqual({
      threadId: tid("parent"),
      delegatedThreadIds: [tid("app-child"), tid("app-grandchild")],
    });
  });

  it("handles archived thread deletion with includeArchived, knownFamilyMembers, and route fallback", async () => {
    const archivedFamily = buildRichFamily();
    state.threads = [makeThread("sibling")];
    state.familyByThreadId = new Map([["parent", archivedFamily]]);
    state.routeRef = refOf("app-child");

    const res1 = await useThreadActions().confirmAndDeleteThread(
      refOf("parent"),
      "Archived parent",
    );
    expect(res1._tag).toBe("Success");
    expect(state.familyQueries).toEqual([
      { environmentId: env1, input: { threadId: tid("parent"), includeArchived: true } },
    ]);
    expect(state.requests[0]?.input).toEqual({
      threadId: tid("parent"),
      delegatedThreadIds: [tid("app-child"), tid("app-grandchild")],
    });
    expect(state.navigations).toEqual([{ to: "/", replace: true }]);

    // Also works when shellThreadFamilies is off by passing archived snapshot members.
    state.serverConfig.shellThreadFamilies = false;
    state.requests = [];
    state.evictions = [];
    const res2 = await useThreadActions().confirmAndDeleteThread(
      refOf("parent"),
      "Archived parent",
      {
        knownFamilyMembers: archivedFamily,
      },
    );
    expect(res2._tag).toBe("Success");
    expect(state.requests[0]?.input).toEqual({
      threadId: tid("parent"),
      delegatedThreadIds: [tid("app-child"), tid("app-grandchild")],
    });
    expect(state.evictions[0]?.threadIds).toContain(tid("app-child"));
    expect(state.evictions[0]?.threadIds).toContain(tid("provider-child"));
  });

  it.each(["app-child", "provider-child", "child-side"] as const)(
    "navigates to safe fallback when route is on deleted member %s",
    async (activeId) => {
      state.routeRef = refOf(activeId);
      await useThreadActions().confirmAndDeleteThread(refOf("parent"));
      expect(state.navigations).toEqual([
        {
          to: "/$environmentId/$threadId",
          params: refOf("sibling"),
          replace: true,
        },
      ]);
    },
  );

  it("does not navigate away when route is on a surviving fork", async () => {
    state.routeRef = refOf("fork");
    await useThreadActions().confirmAndDeleteThread(refOf("parent"));
    expect(state.navigations).toEqual([]);
  });

  it("deduplicates child+parent in bulk delete, defaults unselected delegated checked, and keeps forks", async () => {
    const family = buildRichFamily();
    state.familyByThreadId = new Map([
      ["parent", family],
      ["app-child", family],
      ["fork", family],
    ]);
    state.confirmChoices.mockImplementation(async (_message, { choices }) => {
      expect(choices).toHaveLength(1);
      expect(choices[0]?.defaultChecked).toBe(true);
      expect(choices[0]?.items?.map((item) => item.title)).toEqual(["app-grandchild"]);
      return true;
    });

    const outcome = await useThreadActions().confirmAndDeleteThreads([
      refOf("app-child"),
      refOf("parent"),
      refOf("fork"),
    ]);
    expect(outcome.firstFailure).toBeNull();
    expect(state.requests.map((req) => req.input)).toEqual([
      {
        threadId: tid("parent"),
        delegatedThreadIds: [tid("app-child"), tid("app-grandchild")],
      },
      { threadId: tid("fork") },
    ]);
    expect(outcome.deletedThreadKeys.has(scopedThreadKey(refOf("parent")))).toBe(true);
    expect(outcome.deletedThreadKeys.has(scopedThreadKey(refOf("app-child")))).toBe(true);
    expect(outcome.deletedThreadKeys.has(scopedThreadKey(refOf("fork")))).toBe(true);
  });

  it("preserves unselected delegated children in bulk delete when unchecked and works without confirm/capability", async () => {
    const family = buildRichFamily();
    state.familyByThreadId = new Map([
      ["parent", family],
      ["app-child", family],
    ]);
    state.confirmChoices.mockImplementation(async (_message, { choices }) => {
      choices[0]?.onChange(false);
      return true;
    });

    const unchecked = await useThreadActions().confirmAndDeleteThreads([
      refOf("app-child"),
      refOf("parent"),
    ]);
    expect(unchecked.firstFailure).toBeNull();
    expect(state.requests.map((req) => req.input)).toEqual([
      { threadId: tid("app-child") },
      { threadId: tid("parent") },
    ]);

    state.requests = [];
    state.confirmThreadDelete = false;
    state.serverConfig.shellThreadFamilies = false;
    const noConfirm = await useThreadActions().confirmAndDeleteThreads([
      refOf("app-child"),
      refOf("parent"),
    ]);
    expect(noConfirm.firstFailure).toBeNull();
    expect(state.requests.map((req) => req.input)).toEqual([
      {
        threadId: tid("parent"),
        delegatedThreadIds: [tid("app-child"), tid("app-grandchild")],
      },
    ]);
  });
});
