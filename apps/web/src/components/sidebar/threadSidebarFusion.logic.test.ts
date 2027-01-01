import { scopeThreadRef } from "@coop-code/client-runtime/environment";
import { EnvironmentId, THREAD_TAG_SILENT_ON_PASS, ThreadId } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";
import {
  buildSidebarViewModel,
  cleanThreadDisplayTitle,
  isMeaningfulGitBranch,
  resolveEffectiveLiveAttention,
  resolveThreadLiveAttention,
  resolveVisibleFolderThreads,
} from "./threadSidebarFusion.logic";
import { DRAFT_FOLDER_ID, type SidebarFusionInputThread } from "./threadSidebarFusion.types";

const ENV_ID = EnvironmentId.make("env-local");

function makeThread(
  overrides: Partial<SidebarFusionInputThread> & { readonly id: string },
): SidebarFusionInputThread {
  return {
    threadRef: scopeThreadRef(ENV_ID, ThreadId.make(overrides.id)),
    rawTitle: `Thread ${overrides.id}`,
    liveState: "idle",
    isArchived: false,
    updatedAt: 100,
    ...overrides,
  };
}

describe("cleanThreadDisplayTitle", () => {
  it("strips Chinese role prompt boilerplate and markdown headings", () => {
    expect(cleanThreadDisplayTitle("# 你的角色 你是一位资深架构师，请帮我重构侧边栏")).toBe(
      "重构侧边栏",
    );
    expect(cleanThreadDisplayTitle("角色设定：你是一个后端专家，请优化慢查询")).toBe("优化慢查询");
    expect(cleanThreadDisplayTitle("系统提示：生成发布说明")).toBe("生成发布说明");
  });

  it("strips markdown wrappers and English prompt prefixes", () => {
    expect(cleanThreadDisplayTitle("**标题**")).toBe("标题");
    expect(cleanThreadDisplayTitle("System: Fix websocket reconnect")).toBe(
      "Fix websocket reconnect",
    );
    expect(cleanThreadDisplayTitle('Role: "Audit permissions"')).toBe("Audit permissions");
    expect(
      cleanThreadDisplayTitle("You are a senior engineer. Please refactor sidebar sorting"),
    ).toBe("refactor sidebar sorting");
    expect(cleanThreadDisplayTitle("1. Fix dark mode contrast")).toBe("Fix dark mode contrast");
  });

  it("falls back safely when stripping leaves an empty string", () => {
    expect(cleanThreadDisplayTitle("# System:")).toBe("System:");
    expect(cleanThreadDisplayTitle("###   ")).toBe("###   ");
  });

  it("preserves user-renamed titles verbatim after trimming", () => {
    expect(cleanThreadDisplayTitle("  # 你的角色 自定义标题  ", { isUserRenamed: true })).toBe(
      "# 你的角色 自定义标题",
    );
  });
});

describe("resolveThreadLiveAttention & isMeaningfulGitBranch", () => {
  it("maps all SidebarThreadStatus variants to four-way ThreadLiveAttention states", () => {
    expect(resolveThreadLiveAttention("approval")).toBe("approval");
    expect(resolveThreadLiveAttention("input")).toBe("input");
    expect(resolveThreadLiveAttention("request")).toBe("request");
    expect(resolveThreadLiveAttention("limited")).toBe("limited");
    expect(resolveThreadLiveAttention("failed")).toBe("error");
    expect(resolveThreadLiveAttention("preparing")).toBe("running");
    expect(resolveThreadLiveAttention("working")).toBe("running");
    expect(resolveThreadLiveAttention("waiting")).toBe("running");
    expect(resolveThreadLiveAttention("ready")).toBe("idle");
  });

  it("filters out empty, main, and master branch names", () => {
    expect(isMeaningfulGitBranch(null)).toBe(false);
    expect(isMeaningfulGitBranch(undefined)).toBe(false);
    expect(isMeaningfulGitBranch("   ")).toBe(false);
    expect(isMeaningfulGitBranch("main")).toBe(false);
    expect(isMeaningfulGitBranch("MAIN")).toBe(false);
    expect(isMeaningfulGitBranch("master")).toBe(false);
    expect(isMeaningfulGitBranch("feat/sidebar-fusion")).toBe(true);
  });

  it("resolves effective live attention by request kind without overwriting async user_input as approval", () => {
    expect(
      resolveEffectiveLiveAttention({
        liveState: "running",
        hasPendingRuntimeRequest: true,
        pendingRuntimeRequestKind: "command",
      }),
    ).toBe("approval");
    expect(
      resolveEffectiveLiveAttention({
        liveState: "running",
        hasPendingRuntimeRequest: true,
        pendingRuntimeRequestKind: "user_input",
      }),
    ).toBe("input");
    expect(
      resolveEffectiveLiveAttention({
        liveState: "idle",
        hasPendingRuntimeRequest: true,
        pendingRuntimeRequestKind: "user_input",
      }),
    ).toBe("input");
    expect(
      resolveEffectiveLiveAttention({
        liveState: "idle",
        hasPendingRuntimeRequest: true,
      }),
    ).toBe("approval");
    expect(
      resolveEffectiveLiveAttention({
        liveState: "running",
        hasPendingRuntimeRequest: true,
        pendingRuntimeRequestKind: "auth_refresh",
      }),
    ).toBe("running");
    expect(
      resolveEffectiveLiveAttention({
        liveState: "idle",
        hasPendingRuntimeRequest: true,
        pendingRuntimeRequestKind: "dynamic_tool_call",
        hasSubagentActivity: true,
      }),
    ).toBe("running");
    expect(
      resolveEffectiveLiveAttention({
        liveState: "input",
        hasPendingRuntimeRequest: true,
        pendingRuntimeRequestKind: "command",
      }),
    ).toBe("input");
    expect(
      resolveEffectiveLiveAttention({
        liveState: "request",
        hasPendingRuntimeRequest: false,
      }),
    ).toBe("request");
  });
});

describe("buildSidebarViewModel", () => {
  it("sorts spotlight strictly by approval > input > request > limited > error > running, then updatedAt desc", () => {
    const vm = buildSidebarViewModel({
      mode: "project_tree",
      threads: [
        makeThread({ id: "run-new", folderId: "p1", liveState: "running", updatedAt: 500 }),
        makeThread({ id: "err-old", folderId: "p1", liveState: "error", updatedAt: 200 }),
        makeThread({ id: "lim-new", folderId: "p1", liveState: "limited", updatedAt: 700 }),
        makeThread({ id: "req-new", folderId: "p1", liveState: "request", updatedAt: 650 }),
        makeThread({ id: "inp-new", folderId: "p1", liveState: "input", updatedAt: 620 }),
        makeThread({ id: "app-old", folderId: "p1", liveState: "approval", updatedAt: 100 }),
        makeThread({ id: "app-new", folderId: "p1", liveState: "approval", updatedAt: 400 }),
        makeThread({ id: "err-new", folderId: "p1", liveState: "error", updatedAt: 600 }),
        makeThread({ id: "idle-top", folderId: "p1", liveState: "idle", updatedAt: 900 }),
        makeThread({
          id: "archived-err",
          folderId: "p1",
          liveState: "error",
          isArchived: true,
          updatedAt: 999,
        }),
      ],
    });

    expect(vm.spotlightThreads.map((t) => t.id)).toEqual([
      "app-new",
      "app-old",
      "inp-new",
      "req-new",
      "lim-new",
      "err-new",
      "err-old",
      "run-new",
    ]);
  });

  it("avoids duplicate rendering in project_tree and returns thread to folder top when idle", () => {
    const runningVm = buildSidebarViewModel({
      mode: "project_tree",
      threads: [
        makeThread({
          id: "t-live",
          folderId: "p1",
          folderName: "Alpha",
          liveState: "running",
          updatedAt: 300,
        }),
        makeThread({
          id: "t-idle",
          folderId: "p1",
          folderName: "Alpha",
          liveState: "idle",
          updatedAt: 200,
        }),
      ],
    });

    expect(runningVm.spotlightThreads.map((t) => t.id)).toEqual(["t-live"]);
    expect(runningVm.folders).toHaveLength(1);
    expect(runningVm.folders[0]?.spotlightCount).toBe(1);
    expect(runningVm.folders[0]?.activeThreads.map((t) => t.id)).toEqual(["t-idle"]);
    expect(runningVm.folders[0]?.lastActivityAt).toBe(300);

    const idleVm = buildSidebarViewModel({
      mode: "project_tree",
      threads: [
        makeThread({
          id: "t-live",
          folderId: "p1",
          folderName: "Alpha",
          liveState: "idle",
          updatedAt: 300,
        }),
        makeThread({
          id: "t-idle",
          folderId: "p1",
          folderName: "Alpha",
          liveState: "idle",
          updatedAt: 200,
        }),
      ],
    });

    expect(idleVm.spotlightThreads).toEqual([]);
    expect(idleVm.folders[0]?.spotlightCount).toBe(0);
    expect(idleVm.folders[0]?.activeThreads.map((t) => t.id)).toEqual(["t-live", "t-idle"]);
  });

  it("splits archived threads per folder without cross-project mixing", () => {
    const vm = buildSidebarViewModel({
      mode: "project_tree",
      threads: [
        makeThread({ id: "a-act", folderId: "a", folderName: "Alpha", updatedAt: 300 }),
        makeThread({
          id: "a-arc",
          folderId: "a",
          folderName: "Alpha",
          isArchived: true,
          updatedAt: 100,
        }),
        makeThread({
          id: "b-arc",
          folderId: "b",
          folderName: "Beta",
          isArchived: true,
          updatedAt: 250,
        }),
      ],
    });

    const alpha = vm.folders.find((f) => f.id === "a");
    const beta = vm.folders.find((f) => f.id === "b");
    expect(alpha?.activeThreads.map((t) => t.id)).toEqual(["a-act"]);
    expect(alpha?.archivedThreads.map((t) => t.id)).toEqual(["a-arc"]);
    expect(beta?.activeThreads).toEqual([]);
    expect(beta?.archivedThreads.map((t) => t.id)).toEqual(["b-arc"]);
    expect(vm.streamArchivedThreads.map((t) => t.id)).toEqual(["b-arc", "a-arc"]);
  });
});

describe("buildSidebarViewModel folders & search", () => {
  it("groups folderless and draft threads into one Drafts folder after regular projects, pinned first", () => {
    const vm = buildSidebarViewModel({
      mode: "project_tree",
      draftFolderName: "Scratch",
      folders: [
        { id: "p-pinned", name: "Pinned", isPinned: true, keepEmpty: true },
        { id: "p-recent", name: "Recent" },
        { id: "p-empty", name: "HiddenEmpty", keepEmpty: false },
      ],
      threads: [
        makeThread({ id: "t-draft-1", folderId: null, updatedAt: 999 }),
        makeThread({
          id: "t-draft-2",
          folderId: "scratch-old",
          isDraftFolder: true,
          updatedAt: 500,
        }),
        makeThread({ id: "t-recent", folderId: "p-recent", folderName: "Recent", updatedAt: 400 }),
        makeThread({ id: "t-pinned", folderId: "p-pinned", folderName: "Pinned", updatedAt: 100 }),
      ],
    });

    expect(vm.folders.map((f) => f.id)).toEqual(["p-pinned", "p-recent", DRAFT_FOLDER_ID]);
    const drafts = vm.folders[2];
    expect(drafts?.isDraft).toBe(true);
    expect(drafts?.name).toBe("Scratch");
    expect(drafts?.activeThreads.map((t) => t.id)).toEqual(["t-draft-1", "t-draft-2"]);
  });

  it("penetrates cleanTitle, rawTitle, folderName, gitBranch, and extraMatchedThreadIds in search", () => {
    const threads: SidebarFusionInputThread[] = [
      makeThread({
        id: "t-clean",
        folderId: "p1",
        folderName: "Core",
        rawTitle: "System: Refactor telemetry",
        updatedAt: 400,
      }),
      makeThread({
        id: "t-raw",
        folderId: "p1",
        folderName: "Core",
        rawTitle: "# 你的角色 你是一位DBA，请帮我修复索引",
        updatedAt: 300,
      }),
      makeThread({
        id: "t-branch",
        folderId: "p2",
        folderName: "Payments",
        rawTitle: "Stripe webhook",
        gitBranch: "feat/invoice-retry",
        isArchived: true,
        updatedAt: 200,
      }),
      makeThread({
        id: "t-extra",
        folderId: "p3",
        folderName: "Mobile",
        rawTitle: "Build pipeline",
        updatedAt: 100,
      }),
    ];

    const byBranch = buildSidebarViewModel({
      mode: "project_tree",
      threads,
      searchQuery: "INVOICE-RETRY",
    });
    expect(byBranch.isSearching).toBe(true);
    expect(byBranch.totalVisibleCount).toBe(1);
    expect(byBranch.folders).toHaveLength(1);
    expect(byBranch.folders[0]?.id).toBe("p2");
    expect(byBranch.folders[0]?.searchExpanded).toBe(true);
    expect(byBranch.folders[0]?.searchArchivedExpanded).toBe(true);
    expect(byBranch.folders[0]?.archivedThreads.map((t) => t.id)).toEqual(["t-branch"]);

    const byRaw = buildSidebarViewModel({
      mode: "project_tree",
      threads,
      searchQuery: "dba",
    });
    expect(byRaw.folders[0]?.activeThreads.map((t) => t.id)).toEqual(["t-raw"]);
    expect(byRaw.folders[0]?.searchExpanded).toBe(true);
    expect(byRaw.folders[0]?.searchArchivedExpanded).toBe(false);

    const byFolder = buildSidebarViewModel({
      mode: "project_tree",
      threads,
      searchQuery: "core",
    });
    expect(byFolder.totalVisibleCount).toBe(2);

    const byExtra = buildSidebarViewModel({
      mode: "project_tree",
      threads,
      searchQuery: "unmatched-keyword",
      extraMatchedThreadIds: new Set(["t-extra"]),
    });
    expect(byExtra.folders.map((f) => f.id)).toEqual(["p3"]);
    expect(byExtra.folders[0]?.activeThreads.map((t) => t.id)).toEqual(["t-extra"]);
  });

  it("keeps silent-on-pass threads out of spotlight while running or settled, unmuting only on error or pendingRuntimeRequest", () => {
    const threads = [
      makeThread({
        id: "silent-running",
        folderId: "p1",
        liveState: "running",
        tags: [THREAD_TAG_SILENT_ON_PASS],
        hasPendingRuntimeRequest: false,
        updatedAt: 500,
      }),
      makeThread({
        id: "silent-settled-pass",
        folderId: "p1",
        liveState: "idle",
        tags: [THREAD_TAG_SILENT_ON_PASS],
        isArchived: true,
        hasPendingRuntimeRequest: false,
        updatedAt: 450,
      }),
      makeThread({
        id: "silent-guest-only",
        folderId: "p1",
        liveState: "request",
        tags: [THREAD_TAG_SILENT_ON_PASS],
        hasPendingRuntimeRequest: false,
        updatedAt: 420,
      }),
      makeThread({
        id: "silent-limited",
        folderId: "p1",
        liveState: "limited",
        tags: [THREAD_TAG_SILENT_ON_PASS],
        hasPendingRuntimeRequest: false,
        updatedAt: 410,
      }),
      makeThread({
        id: "silent-failed",
        folderId: "p1",
        liveState: "error",
        tags: [THREAD_TAG_SILENT_ON_PASS],
        hasPendingRuntimeRequest: false,
        updatedAt: 400,
      }),
      makeThread({
        id: "silent-request",
        folderId: "p1",
        liveState: "running",
        tags: [THREAD_TAG_SILENT_ON_PASS],
        hasPendingRuntimeRequest: true,
        updatedAt: 350,
      }),
    ];
    const vm = buildSidebarViewModel({ mode: "project_tree", threads });
    expect(vm.spotlightThreads.map((t) => t.id)).toEqual([
      "silent-limited",
      "silent-failed",
      "silent-request",
    ]);
    expect(vm.folders[0]?.activeThreads.map((t) => t.id)).toEqual([
      "silent-running",
      "silent-guest-only",
    ]);
    expect(vm.folders[0]?.archivedThreads.map((t) => t.id)).toEqual(["silent-settled-pass"]);
    const stream = buildSidebarViewModel({ mode: "status_stream", threads });
    expect(stream.spotlightThreads.map((t) => t.id)).toEqual([
      "silent-limited",
      "silent-failed",
      "silent-request",
    ]);
    expect(stream.streamActiveThreads.map((t) => t.id)).toEqual([
      "silent-running",
      "silent-guest-only",
    ]);
    expect(stream.streamArchivedThreads.map((t) => t.id)).toEqual(["silent-settled-pass"]);
  });

  it("includes idle threads with actionable pending requests in spotlight and ignores non-actionable kinds", () => {
    const vm = buildSidebarViewModel({
      mode: "project_tree",
      threads: [
        makeThread({
          id: "idle-async-input",
          folderId: "p1",
          liveState: "idle",
          hasPendingRuntimeRequest: true,
          pendingRuntimeRequestKind: "user_input",
          updatedAt: 500,
        }),
        makeThread({
          id: "silent-ignored-auth",
          folderId: "p1",
          liveState: "running",
          tags: [THREAD_TAG_SILENT_ON_PASS],
          hasPendingRuntimeRequest: true,
          pendingRuntimeRequestKind: "auth_refresh",
          updatedAt: 400,
        }),
        makeThread({
          id: "silent-input-state",
          folderId: "p1",
          liveState: "input",
          tags: [THREAD_TAG_SILENT_ON_PASS],
          updatedAt: 300,
        }),
      ],
    });
    expect(vm.spotlightThreads.map((t) => t.id)).toEqual([
      "silent-input-state",
      "idle-async-input",
    ]);
    expect(vm.folders[0]?.activeThreads.map((t) => t.id)).toEqual(["silent-ignored-auth"]);
  });
});

describe("resolveVisibleFolderThreads", () => {
  it("bypasses slicing during search and expands slice floors to include deep active threads", () => {
    const activeInputs = Array.from({ length: 12 }, (_, index) =>
      makeThread({
        id: `act-${index}`,
        folderId: "p1",
        folderName: "Core",
        updatedAt: 1000 - index,
      }),
    );
    const archivedInputs = Array.from({ length: 35 }, (_, index) =>
      makeThread({
        id: `arc-${index}`,
        folderId: "p1",
        folderName: "Core",
        isArchived: true,
        updatedAt: 500 - index,
      }),
    );

    const vm = buildSidebarViewModel({
      mode: "project_tree",
      threads: [...activeInputs, ...archivedInputs],
    });
    const folder = vm.folders[0]!;

    const defaultSlice = resolveVisibleFolderThreads({
      folder,
      activeThreadId: null,
      showAllActive: false,
      activeLimit: 8,
      archivedPages: 1,
      archivedPageSize: 12,
    });
    expect(defaultSlice.visibleActiveThreads.map((t) => t.id)).toHaveLength(8);
    expect(defaultSlice.remainingActiveCount).toBe(4);
    expect(defaultSlice.visibleArchivedThreads).toHaveLength(12);
    expect(defaultSlice.remainingArchivedCount).toBe(23);
    expect(defaultSlice.nextArchivedPages).toBe(2);

    const deepActiveSlice = resolveVisibleFolderThreads({
      folder,
      activeThreadId: "act-10",
      showAllActive: false,
      activeLimit: 8,
      archivedPages: 1,
      archivedPageSize: 12,
    });
    expect(deepActiveSlice.visibleActiveThreads.map((t) => t.id)).toContain("act-10");
    expect(deepActiveSlice.visibleActiveThreads).toHaveLength(11);
    expect(deepActiveSlice.remainingActiveCount).toBe(1);

    const deepArchivedSlice = resolveVisibleFolderThreads({
      folder,
      activeThreadId: "arc-29",
      showAllActive: false,
      activeLimit: 8,
      archivedPages: 1,
      archivedPageSize: 12,
    });
    expect(deepArchivedSlice.visibleArchivedThreads.map((t) => t.id)).toContain("arc-29");
    expect(deepArchivedSlice.visibleArchivedThreads).toHaveLength(30);
    expect(deepArchivedSlice.remainingArchivedCount).toBe(5);
    expect(deepArchivedSlice.nextArchivedPages).toBe(3);

    const searchVm = buildSidebarViewModel({
      mode: "project_tree",
      threads: [...activeInputs, ...archivedInputs],
      searchQuery: "Core",
    });
    const searchFolder = searchVm.folders[0]!;
    const searchSlice = resolveVisibleFolderThreads({
      folder: searchFolder,
      activeThreadId: null,
      showAllActive: false,
      activeLimit: 8,
      archivedPages: 1,
      archivedPageSize: 12,
    });
    expect(searchSlice.visibleActiveThreads).toHaveLength(12);
    expect(searchSlice.remainingActiveCount).toBe(0);
    expect(searchSlice.visibleArchivedThreads).toHaveLength(35);
    expect(searchSlice.remainingArchivedCount).toBe(0);
  });

  it("populates folderIdByThreadId and bounds massive search result slices", () => {
    const manyArchived = Array.from({ length: 150 }, (_, index) =>
      makeThread({
        id: `arc-mass-${index}`,
        folderId: "p-mass",
        folderName: "Massive",
        isArchived: true,
        updatedAt: 1000 - index,
      }),
    );
    const vm = buildSidebarViewModel({
      mode: "project_tree",
      threads: manyArchived,
      searchQuery: "Massive",
    });
    expect(vm.folderIdByThreadId?.get("arc-mass-0")).toBe("p-mass");
    expect(vm.folderIdByThreadId?.get("arc-mass-149")).toBe("p-mass");
    const slice = resolveVisibleFolderThreads({
      folder: vm.folders[0]!,
      activeThreadId: null,
      showAllActive: false,
      activeLimit: 8,
      archivedPages: 1,
      archivedPageSize: 12,
    });
    expect(slice.visibleArchivedThreads).toHaveLength(100);
    expect(slice.remainingArchivedCount).toBe(50);
  });
});
