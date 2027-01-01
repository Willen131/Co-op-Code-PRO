import type { OrchestrationV2RuntimeRequest, ScopedThreadRef } from "@coop-code/contracts";

export type SidebarLayoutMode = "project_tree" | "status_stream";

export type ThreadLiveAttention =
  | "approval"
  | "input"
  | "request"
  | "limited"
  | "error"
  | "running"
  | "idle";

export type PendingRuntimeRequestKind = OrchestrationV2RuntimeRequest["kind"] | "approval";

export const DRAFT_FOLDER_ID = "__drafts__";

export interface SidebarThreadViewModel {
  readonly id: string;
  readonly threadRef: ScopedThreadRef;
  readonly rawTitle: string;
  readonly cleanTitle: string;
  readonly folderId: string;
  readonly folderName: string;
  readonly folderPath?: string | undefined;
  readonly gitBranch?: string | undefined;
  readonly agentLabel?: string | undefined;
  readonly liveState: ThreadLiveAttention;
  readonly tags?: readonly string[] | undefined;
  readonly hasPendingRuntimeRequest?: boolean | undefined;
  readonly pendingRuntimeRequestKind?: PendingRuntimeRequestKind | null | undefined;
  readonly hasSubagentActivity?: boolean | undefined;
  readonly isUnread?: boolean | undefined;
  readonly isSnoozed?: boolean | undefined;
  readonly snoozeWakeLabel?: string | undefined;
  readonly isArchived: boolean;
  readonly isPinned: boolean;
  readonly updatedAt: number;
  readonly relativeTimeText: string;
}

export interface SidebarFolderGroupViewModel {
  readonly id: string;
  readonly name: string;
  readonly path?: string | undefined;
  readonly isDraft: boolean;
  readonly isPinned: boolean;
  readonly activeThreads: readonly SidebarThreadViewModel[];
  readonly archivedThreads: readonly SidebarThreadViewModel[];
  readonly spotlightCount: number;
  readonly lastActivityAt: number;
  readonly searchExpanded: boolean;
  readonly searchArchivedExpanded: boolean;
}

export interface SidebarFusionInputThread {
  readonly id: string;
  readonly threadRef: ScopedThreadRef;
  readonly rawTitle: string;
  readonly isUserRenamed?: boolean | undefined;
  readonly folderId?: string | null | undefined;
  readonly folderName?: string | null | undefined;
  readonly folderPath?: string | null | undefined;
  readonly isDraftFolder?: boolean | undefined;
  readonly gitBranch?: string | null | undefined;
  readonly agentLabel?: string | null | undefined;
  readonly liveState: ThreadLiveAttention;
  readonly tags?: readonly string[] | undefined;
  readonly hasPendingRuntimeRequest?: boolean | undefined;
  readonly pendingRuntimeRequestKind?: PendingRuntimeRequestKind | null | undefined;
  readonly hasSubagentActivity?: boolean | undefined;
  readonly isUnread?: boolean | undefined;
  readonly isSnoozed?: boolean | undefined;
  readonly snoozeWakeLabel?: string | undefined;
  readonly isArchived: boolean;
  readonly isPinned?: boolean | undefined;
  readonly updatedAt: number;
  readonly relativeTimeText?: string | undefined;
}

export interface SidebarFusionInputFolder {
  readonly id: string;
  readonly name: string;
  readonly path?: string | undefined;
  readonly isPinned?: boolean | undefined;
  readonly isDraft?: boolean | undefined;
  readonly keepEmpty?: boolean | undefined;
}

export interface SidebarFusionViewModel {
  readonly mode: SidebarLayoutMode;
  readonly spotlightThreads: readonly SidebarThreadViewModel[];
  readonly folders: readonly SidebarFolderGroupViewModel[];
  readonly folderIdByThreadId?: ReadonlyMap<string, string> | undefined;
  readonly streamActiveThreads: readonly SidebarThreadViewModel[];
  readonly streamArchivedThreads: readonly SidebarThreadViewModel[];
  readonly totalVisibleCount: number;
  readonly isSearching: boolean;
}
