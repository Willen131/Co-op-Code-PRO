import { hasSilentOnPassThreadTag } from "@coop-code/contracts";
import type { SidebarThreadStatus } from "../Sidebar.logic";
import {
  DRAFT_FOLDER_ID,
  type SidebarFolderGroupViewModel,
  type SidebarFusionInputFolder,
  type SidebarFusionInputThread,
  type SidebarFusionViewModel,
  type SidebarLayoutMode,
  type SidebarThreadViewModel,
  type ThreadLiveAttention,
} from "./threadSidebarFusion.types";

export interface BuildSidebarViewModelInput {
  readonly mode: SidebarLayoutMode;
  readonly threads: readonly SidebarFusionInputThread[];
  readonly folders?: readonly SidebarFusionInputFolder[] | undefined;
  readonly searchQuery?: string | undefined;
  readonly extraMatchedThreadIds?: ReadonlySet<string> | undefined;
  readonly draftFolderName?: string | undefined;
}

const ATTENTION_PRIORITY: Record<ThreadLiveAttention, number> = {
  approval: 0,
  input: 1,
  request: 2,
  limited: 3,
  error: 4,
  running: 5,
  idle: 6,
};

const PAIRED_WRAPPER_PATTERNS: readonly RegExp[] = [
  /^\*\*(.+)\*\*$/s,
  /^__(.+)__$/s,
  /^\*(.+)\*$/s,
  /^`(.+)`$/s,
  /^"(.+)"$/s,
  /^'(.+)'$/s,
  /^“(.+)”$/s,
  /^‘(.+)’$/s,
];

const BOILERPLATE_PREFIX_PATTERNS: readonly RegExp[] = [
  /^(?:你的角色|角色设定|系统提示|系统指令|系统角色)\s*[：:\-—]?\s*/,
  /^你是(?:一位|一个|一名)?[^，。,.!?！？：:\n]{0,40}[，。,.!?！？：:\s]+(?:请帮我|麻烦你?|请你?|帮我)?\s*/,
  /^(?:system|role|prompt|instruction|persona)(?:\s+prompt)?\s*[:：\-—]\s*/i,
  /^you\s+are\s+(?:a|an)\s+[^.!?\n,;]{1,60}[.!?,;:]\s*(?:please\s+)?(?:help\s+me\s+)?/i,
];

const LEADING_MARKDOWN_PATTERN = /^(?:[#*>+\-`]+|\d+[.)、])\s*/;
const CLEAN_TITLE_CACHE_LIMIT = 4_096;
const cleanTitleCache = new Map<string, string>();
const SEARCH_VISIBLE_FLOOR = 100;

function stripPairedWrappers(value: string): string {
  let current = value.trim();
  let changed = true;
  while (changed && current.length >= 2) {
    changed = false;
    for (const pattern of PAIRED_WRAPPER_PATTERNS) {
      const match = pattern.exec(current);
      if (match?.[1] !== undefined) {
        current = match[1].trim();
        changed = true;
        break;
      }
    }
  }
  return current;
}

export function cleanThreadDisplayTitle(
  rawTitle: string,
  options?: { readonly isUserRenamed?: boolean | undefined },
): string {
  if (options?.isUserRenamed) {
    return rawTitle.trim() || rawTitle;
  }

  const cached = cleanTitleCache.get(rawTitle);
  if (cached !== undefined) {
    return cached;
  }

  let current = rawTitle.replace(/\s+/g, " ").trim();
  let previous = "";

  while (current !== previous && current.length > 0) {
    previous = current;
    current = stripPairedWrappers(current);
    current = current.replace(LEADING_MARKDOWN_PATTERN, "").trim();
    for (const pattern of BOILERPLATE_PREFIX_PATTERNS) {
      current = current.replace(pattern, "").trim();
    }
    current = stripPairedWrappers(current);
  }

  let result: string;
  if (current.length > 0) {
    result = current;
  } else {
    const fallback = rawTitle.replace(/^[#\s]+/, "").trim();
    result = fallback.length > 0 ? fallback : rawTitle;
  }
  if (cleanTitleCache.size >= CLEAN_TITLE_CACHE_LIMIT) {
    const oldest = cleanTitleCache.keys().next().value;
    if (oldest !== undefined) cleanTitleCache.delete(oldest);
  }
  cleanTitleCache.set(rawTitle, result);
  return result;
}

export function resolveThreadLiveAttention(status: SidebarThreadStatus): ThreadLiveAttention {
  switch (status) {
    case "approval":
      return "approval";
    case "input":
      return "input";
    case "request":
      return "request";
    case "limited":
      return "limited";
    case "failed":
      return "error";
    case "preparing":
    case "working":
    case "waiting":
      return "running";
    case "ready":
      return "idle";
  }
}

function resolvePendingRuntimeRequestAttention(
  thread: Pick<SidebarThreadViewModel, "hasPendingRuntimeRequest" | "pendingRuntimeRequestKind">,
): "approval" | "input" | null {
  if (thread.hasPendingRuntimeRequest === false) return null;
  const kind = thread.pendingRuntimeRequestKind;
  if (kind !== undefined && kind !== null) {
    if (kind === "auth_refresh" || kind === "dynamic_tool_call") {
      return null;
    }
    return kind === "user_input" ? "input" : "approval";
  }
  return thread.hasPendingRuntimeRequest === true ? "approval" : null;
}

export function resolveEffectiveLiveAttention(
  thread: Pick<
    SidebarThreadViewModel,
    "liveState" | "hasPendingRuntimeRequest" | "pendingRuntimeRequestKind" | "hasSubagentActivity"
  >,
): ThreadLiveAttention {
  if (thread.liveState !== "running" && thread.liveState !== "idle") {
    return thread.liveState;
  }
  const pendingAttention = resolvePendingRuntimeRequestAttention(thread);
  if (pendingAttention !== null) {
    return pendingAttention;
  }
  if (thread.liveState === "running") {
    return "running";
  }
  return thread.hasSubagentActivity === true ? "running" : "idle";
}

function shouldIncludeInSpotlight(
  thread: Pick<
    SidebarThreadViewModel,
    "isArchived" | "liveState" | "tags" | "hasPendingRuntimeRequest" | "pendingRuntimeRequestKind"
  >,
): boolean {
  if (thread.isArchived) return false;
  const pendingAttention = resolvePendingRuntimeRequestAttention(thread);
  if (!hasSilentOnPassThreadTag(thread.tags)) {
    return thread.liveState !== "idle" || pendingAttention !== null;
  }
  return (
    thread.liveState === "approval" ||
    thread.liveState === "input" ||
    thread.liveState === "limited" ||
    thread.liveState === "error" ||
    pendingAttention !== null
  );
}

export function isMeaningfulGitBranch(branch: string | null | undefined): boolean {
  if (!branch) return false;
  const normalized = branch.trim().toLowerCase();
  return normalized.length > 0 && normalized !== "main" && normalized !== "master";
}

interface MutableFolderBucket {
  readonly id: string;
  readonly name: string;
  readonly path?: string | undefined;
  readonly isDraft: boolean;
  readonly isPinned: boolean;
  readonly keepEmpty: boolean;
  readonly activeThreads: SidebarThreadViewModel[];
  readonly archivedThreads: SidebarThreadViewModel[];
  spotlightCount: number;
  lastActivityAt: number;
}

function compareThreadsByRecency(a: SidebarThreadViewModel, b: SidebarThreadViewModel): number {
  if (a.updatedAt !== b.updatedAt) return b.updatedAt - a.updatedAt;
  return a.id.localeCompare(b.id);
}

function compareSpotlightThreads(a: SidebarThreadViewModel, b: SidebarThreadViewModel): number {
  const priorityDiff = ATTENTION_PRIORITY[a.liveState] - ATTENTION_PRIORITY[b.liveState];
  if (priorityDiff !== 0) return priorityDiff;
  return compareThreadsByRecency(a, b);
}

function compareFolders(a: SidebarFolderGroupViewModel, b: SidebarFolderGroupViewModel): number {
  if (a.isDraft !== b.isDraft) return a.isDraft ? 1 : -1;
  if (a.isPinned !== b.isPinned) return a.isPinned ? -1 : 1;
  if (a.lastActivityAt !== b.lastActivityAt) return b.lastActivityAt - a.lastActivityAt;
  const nameDiff = a.name.localeCompare(b.name);
  return nameDiff !== 0 ? nameDiff : a.id.localeCompare(b.id);
}

export function buildSidebarViewModel(input: BuildSidebarViewModelInput): SidebarFusionViewModel {
  const draftName = input.draftFolderName?.trim() || "Drafts";
  const normalizedQuery = input.searchQuery?.trim().toLowerCase() ?? "";
  const isSearching = normalizedQuery.length > 0;
  const inputFoldersById = new Map<string, SidebarFusionInputFolder>();
  for (const folder of input.folders ?? []) {
    inputFoldersById.set(folder.id, folder);
  }

  const matchedThreads: SidebarThreadViewModel[] = [];
  for (const thread of input.threads) {
    const inputFolder = thread.folderId ? inputFoldersById.get(thread.folderId) : undefined;
    const isDraft =
      !thread.folderId ||
      thread.isDraftFolder === true ||
      thread.folderId === DRAFT_FOLDER_ID ||
      inputFolder?.isDraft === true;
    const folderId = isDraft ? DRAFT_FOLDER_ID : thread.folderId!;
    const folderName = isDraft
      ? draftName
      : thread.folderName?.trim() || inputFolder?.name || folderId;
    const cleanTitle = cleanThreadDisplayTitle(thread.rawTitle, {
      isUserRenamed: thread.isUserRenamed,
    });
    const gitBranch = isMeaningfulGitBranch(thread.gitBranch)
      ? thread.gitBranch!.trim()
      : undefined;

    if (isSearching) {
      const matches =
        cleanTitle.toLowerCase().includes(normalizedQuery) ||
        thread.rawTitle.toLowerCase().includes(normalizedQuery) ||
        folderName.toLowerCase().includes(normalizedQuery) ||
        (thread.gitBranch?.toLowerCase().includes(normalizedQuery) ?? false) ||
        (input.extraMatchedThreadIds?.has(thread.id) ?? false);
      if (!matches) continue;
    }

    matchedThreads.push({
      id: thread.id,
      threadRef: thread.threadRef,
      rawTitle: thread.rawTitle,
      cleanTitle,
      folderId,
      folderName,
      folderPath: isDraft ? undefined : (thread.folderPath ?? inputFolder?.path),
      gitBranch,
      agentLabel: thread.agentLabel?.trim() || undefined,
      liveState: thread.liveState,
      tags: thread.tags,
      hasPendingRuntimeRequest: thread.hasPendingRuntimeRequest,
      pendingRuntimeRequestKind: thread.pendingRuntimeRequestKind,
      hasSubagentActivity: thread.hasSubagentActivity === true,
      isUnread: thread.isUnread === true,
      isSnoozed: thread.isSnoozed === true,
      snoozeWakeLabel: thread.snoozeWakeLabel?.trim() || undefined,
      isArchived: thread.isArchived,
      isPinned: thread.isPinned === true,
      updatedAt: thread.updatedAt,
      relativeTimeText: thread.relativeTimeText ?? "",
    });
  }

  const spotlightThreads: SidebarThreadViewModel[] = [];
  const streamActiveThreads: SidebarThreadViewModel[] = [];
  const streamArchivedThreads: SidebarThreadViewModel[] = [];
  const folderIdByThreadId = new Map<string, string>();

  const buckets = new Map<string, MutableFolderBucket>();
  for (const folder of input.folders ?? []) {
    const isDraft = folder.isDraft === true || folder.id === DRAFT_FOLDER_ID;
    const id = isDraft ? DRAFT_FOLDER_ID : folder.id;
    if (buckets.has(id)) continue;
    buckets.set(id, {
      id,
      name: isDraft ? folder.name.trim() || draftName : folder.name,
      path: isDraft ? undefined : folder.path,
      isDraft,
      isPinned: isDraft ? false : folder.isPinned === true,
      keepEmpty: folder.keepEmpty === true,
      activeThreads: [],
      archivedThreads: [],
      spotlightCount: 0,
      lastActivityAt: 0,
    });
  }

  for (const thread of matchedThreads) {
    let bucket = buckets.get(thread.folderId);
    if (!bucket) {
      bucket = {
        id: thread.folderId,
        name: thread.folderName,
        path: thread.folderPath,
        isDraft: thread.folderId === DRAFT_FOLDER_ID,
        isPinned: false,
        keepEmpty: false,
        activeThreads: [],
        archivedThreads: [],
        spotlightCount: 0,
        lastActivityAt: 0,
      };
      buckets.set(thread.folderId, bucket);
    }

    if (thread.updatedAt > bucket.lastActivityAt) {
      bucket.lastActivityAt = thread.updatedAt;
    }

    if (thread.isArchived) {
      streamArchivedThreads.push(thread);
      bucket.archivedThreads.push(thread);
      folderIdByThreadId.set(thread.id, bucket.id);
    } else if (shouldIncludeInSpotlight(thread)) {
      spotlightThreads.push(thread);
      if (input.mode === "project_tree") {
        bucket.spotlightCount += 1;
      } else {
        bucket.activeThreads.push(thread);
        folderIdByThreadId.set(thread.id, bucket.id);
      }
    } else {
      streamActiveThreads.push(thread);
      bucket.activeThreads.push(thread);
      folderIdByThreadId.set(thread.id, bucket.id);
    }
  }

  spotlightThreads.sort(compareSpotlightThreads);

  let streamActiveSorted = false;
  let streamArchivedSorted = false;
  const ensureStreamActive = () => {
    if (!streamActiveSorted) {
      streamActiveThreads.sort(compareThreadsByRecency);
      streamActiveSorted = true;
    }
    return streamActiveThreads;
  };
  const ensureStreamArchived = () => {
    if (!streamArchivedSorted) {
      streamArchivedThreads.sort(compareThreadsByRecency);
      streamArchivedSorted = true;
    }
    return streamArchivedThreads;
  };

  let builtFolders: SidebarFolderGroupViewModel[] | null = null;
  const ensureFolders = () => {
    if (builtFolders !== null) return builtFolders;
    const folders: SidebarFolderGroupViewModel[] = [];
    for (const bucket of buckets.values()) {
      const hasAnyThreads =
        bucket.activeThreads.length > 0 ||
        bucket.archivedThreads.length > 0 ||
        bucket.spotlightCount > 0;
      const folderNameMatches = isSearching && bucket.name.toLowerCase().includes(normalizedQuery);
      const shouldKeep = hasAnyThreads || (bucket.keepEmpty && !isSearching) || folderNameMatches;
      if (!shouldKeep) continue;

      bucket.activeThreads.sort(compareThreadsByRecency);
      bucket.archivedThreads.sort(compareThreadsByRecency);
      folders.push({
        id: bucket.id,
        name: bucket.name,
        path: bucket.path,
        isDraft: bucket.isDraft,
        isPinned: bucket.isPinned,
        activeThreads: bucket.activeThreads,
        archivedThreads: bucket.archivedThreads,
        spotlightCount: bucket.spotlightCount,
        lastActivityAt: bucket.lastActivityAt,
        searchExpanded: isSearching && (hasAnyThreads || folderNameMatches),
        searchArchivedExpanded: isSearching && bucket.archivedThreads.length > 0,
      });
    }
    folders.sort(compareFolders);
    builtFolders = folders;
    return builtFolders;
  };

  if (input.mode === "project_tree") {
    ensureFolders();
  } else {
    ensureStreamActive();
    ensureStreamArchived();
  }

  return {
    mode: input.mode,
    spotlightThreads,
    get folders() {
      return ensureFolders();
    },
    folderIdByThreadId,
    get streamActiveThreads() {
      return ensureStreamActive();
    },
    get streamArchivedThreads() {
      return ensureStreamArchived();
    },
    totalVisibleCount: matchedThreads.length,
    isSearching,
  };
}

export function resolveVisibleFolderThreads(input: {
  readonly folder: Pick<
    SidebarFolderGroupViewModel,
    "activeThreads" | "archivedThreads" | "searchExpanded" | "searchArchivedExpanded"
  >;
  readonly activeThreadId: string | null;
  readonly showAllActive: boolean;
  readonly activeLimit: number;
  readonly archivedPages: number;
  readonly archivedPageSize: number;
}): {
  readonly visibleActiveThreads: readonly SidebarThreadViewModel[];
  readonly remainingActiveCount: number;
  readonly visibleArchivedThreads: readonly SidebarThreadViewModel[];
  readonly remainingArchivedCount: number;
  readonly nextArchivedPages: number;
} {
  const { folder, activeThreadId, showAllActive, activeLimit, archivedPages, archivedPageSize } =
    input;
  let visibleActiveThreads: readonly SidebarThreadViewModel[];
  if (showAllActive) {
    visibleActiveThreads = folder.activeThreads;
  } else {
    const effectiveActiveLimit = folder.searchExpanded
      ? Math.max(SEARCH_VISIBLE_FLOOR, activeLimit)
      : activeLimit;
    const activeIndex =
      activeThreadId !== null
        ? folder.activeThreads.findIndex((thread) => thread.id === activeThreadId)
        : -1;
    const activeSliceLimit = Math.max(effectiveActiveLimit, activeIndex + 1);
    visibleActiveThreads =
      activeSliceLimit >= folder.activeThreads.length
        ? folder.activeThreads
        : folder.activeThreads.slice(0, activeSliceLimit);
  }
  const remainingActiveCount = folder.activeThreads.length - visibleActiveThreads.length;

  let visibleArchivedThreads: readonly SidebarThreadViewModel[];
  let visibleArchivedCount: number;
  const effectiveArchivedLimit = folder.searchArchivedExpanded
    ? Math.max(SEARCH_VISIBLE_FLOOR, archivedPages * archivedPageSize)
    : archivedPages * archivedPageSize;
  const activeArchivedIndex =
    activeThreadId !== null
      ? folder.archivedThreads.findIndex((thread) => thread.id === activeThreadId)
      : -1;
  visibleArchivedCount = Math.min(
    folder.archivedThreads.length,
    Math.max(effectiveArchivedLimit, activeArchivedIndex + 1),
  );
  visibleArchivedThreads =
    visibleArchivedCount >= folder.archivedThreads.length
      ? folder.archivedThreads
      : folder.archivedThreads.slice(0, visibleArchivedCount);
  const remainingArchivedCount = folder.archivedThreads.length - visibleArchivedThreads.length;
  const safePageSize = Math.max(1, archivedPageSize);
  const nextArchivedPages = Math.floor(visibleArchivedCount / safePageSize) + 1;

  return {
    visibleActiveThreads,
    remainingActiveCount,
    visibleArchivedThreads,
    remainingArchivedCount,
    nextArchivedPages,
  };
}
