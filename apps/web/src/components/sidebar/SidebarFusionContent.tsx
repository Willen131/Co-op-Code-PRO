import type { ContextMenuSource } from "@coop-code/contracts";
import { useGT } from "gt-react";
import { memo, useState, type MouseEvent as ReactMouseEvent, type ReactNode } from "react";
import { useStableCallback } from "~/hooks/useStableCallback";
import { SidebarFolderSection } from "./SidebarFolderSection";
import { SidebarFusionThreadRow } from "./SidebarFusionThreadRow";
import { SidebarSpotlightSection } from "./SidebarSpotlightSection";
import type {
  SidebarFolderGroupViewModel,
  SidebarFusionViewModel,
  SidebarThreadViewModel,
} from "./threadSidebarFusion.types";

export interface SidebarFusionContentProps {
  readonly forkRowKeys: ReadonlySet<string>;
  readonly jumpLabels: ReadonlyMap<string, string> | null;
  readonly onStartRename: (event: ReactMouseEvent, thread: SidebarThreadViewModel) => void;
  readonly viewModel: SidebarFusionViewModel;
  readonly activeThreadId: string | null;
  readonly renamingThreadKey: string | null;
  readonly renamingTitle: string;
  readonly isFolderExpanded: (folder: SidebarFolderGroupViewModel, index: number) => boolean;
  readonly isFolderArchivedExpanded: (folder: SidebarFolderGroupViewModel) => boolean;
  readonly onToggleFolder: (folderId: string) => void;
  readonly onToggleFolderArchived: (folderId: string) => void;
  readonly onNewThreadInFolder: (folder: SidebarFolderGroupViewModel) => void;
  readonly onFolderContextMenu?:
    | ((
        folder: SidebarFolderGroupViewModel,
        position: { x: number; y: number },
        source: ContextMenuSource,
      ) => void)
    | undefined;
  readonly onSelectThread: (event: ReactMouseEvent, thread: SidebarThreadViewModel) => void;
  readonly onToggleArchive: (thread: SidebarThreadViewModel) => void;
  readonly onThreadContextMenu: (
    thread: SidebarThreadViewModel,
    position: { x: number; y: number },
    source: ContextMenuSource,
  ) => void;
  readonly onCommitRename: (thread: SidebarThreadViewModel, title: string) => void;
  readonly onCancelRename: () => void;
  readonly revealActiveRow?:
    | ((row: HTMLElement, threadKey: string) => (() => void) | undefined)
    | undefined;
  readonly draftBlock?: ReactNode;
  readonly attachTreeRef?: ((node: HTMLDivElement | null) => void) | undefined;
}

const FOLDER_WINDOW_INITIAL_COUNT = 60;
const FOLDER_WINDOW_PAGE_COUNT = 40;

function buildFolderIdByThreadId(
  folders: readonly SidebarFolderGroupViewModel[],
): ReadonlyMap<string, string> {
  const map = new Map<string, string>();
  for (const folder of folders) {
    for (const thread of folder.activeThreads) map.set(thread.id, folder.id);
    for (const thread of folder.archivedThreads) map.set(thread.id, folder.id);
  }
  return map;
}

export const SidebarFusionContent = memo(function SidebarFusionContent(
  props: SidebarFusionContentProps,
) {
  const {
    viewModel,
    activeThreadId,
    renamingThreadKey,
    renamingTitle,
    isFolderExpanded,
    isFolderArchivedExpanded,
    onToggleFolder,
    onToggleFolderArchived,
    onNewThreadInFolder,
    onFolderContextMenu,
    onSelectThread,
    onToggleArchive,
    onThreadContextMenu,
    onCommitRename,
    onCancelRename,
    revealActiveRow,
    draftBlock,
    attachTreeRef,
  } = props;
  const gt = useGT();

  const handleMoreClick = useStableCallback(
    (thread: SidebarThreadViewModel, event: ReactMouseEvent<HTMLButtonElement>) => {
      const rect = event.currentTarget.getBoundingClientRect();
      onThreadContextMenu(thread, { x: rect.right, y: rect.bottom }, "mouse");
    },
  );

  const renderEditingRow = (thread: SidebarThreadViewModel, navigationParent: string) => (
    <SidebarFusionThreadRow
      key={thread.id}
      thread={thread}
      isFork={props.forkRowKeys.has(thread.id)}
      layoutMode={viewModel.mode}
      jumpLabel={props.jumpLabels?.get(thread.id)}
      onStartRename={props.onStartRename}
      isActive={thread.id === activeThreadId}
      isRenaming={thread.id === renamingThreadKey}
      renamingTitle={thread.id === renamingThreadKey ? renamingTitle : ""}
      onSelect={onSelectThread}
      onToggleArchive={onToggleArchive}
      onContextMenu={onThreadContextMenu}
      onMoreClick={handleMoreClick}
      onCommitRename={onCommitRename}
      onCancelRename={onCancelRename}
      navigationParent={navigationParent}
      revealRef={thread.id === activeThreadId ? revealActiveRow : undefined}
    />
  );

  const folderIdByThreadId =
    viewModel.folderIdByThreadId ?? buildFolderIdByThreadId(viewModel.folders);
  const activeFolderId =
    activeThreadId !== null ? (folderIdByThreadId.get(activeThreadId) ?? null) : null;
  const renamingFolderId =
    renamingThreadKey !== null ? (folderIdByThreadId.get(renamingThreadKey) ?? null) : null;
  const [folderWindowCount, setFolderWindowCount] = useState(FOLDER_WINDOW_INITIAL_COUNT);
  const visibleFolders = (() => {
    if (viewModel.isSearching || viewModel.folders.length <= folderWindowCount) {
      return viewModel.folders;
    }
    const pinnedIndex = Math.max(
      activeFolderId !== null
        ? viewModel.folders.findIndex((folder) => folder.id === activeFolderId)
        : -1,
      renamingFolderId !== null
        ? viewModel.folders.findIndex((folder) => folder.id === renamingFolderId)
        : -1,
    );
    const limit = Math.max(folderWindowCount, pinnedIndex + 1);
    return limit >= viewModel.folders.length
      ? viewModel.folders
      : viewModel.folders.slice(0, limit);
  })();
  const remainingFolders = viewModel.folders.length - visibleFolders.length;
  const attachFolderSentinelRef = (node: HTMLDivElement | null) => {
    if (!node || remainingFolders <= 0 || typeof IntersectionObserver === "undefined") return;
    const root = node.closest<HTMLElement>('[data-slot="scroll-area-viewport"]');
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setFolderWindowCount((count) => count + FOLDER_WINDOW_PAGE_COUNT);
        }
      },
      { root, rootMargin: "200px 0px" },
    );
    observer.observe(node);
    return () => observer.disconnect();
  };
  const isEmpty = viewModel.spotlightThreads.length === 0 && viewModel.folders.length === 0;

  return (
    <div ref={attachTreeRef} className="flex flex-1 flex-col">
      {draftBlock ? <ul className="flex flex-col gap-px">{draftBlock}</ul> : null}
      <SidebarSpotlightSection
        threads={viewModel.spotlightThreads}
        forkRowKeys={props.forkRowKeys}
        jumpLabels={props.jumpLabels}
        onStartRename={props.onStartRename}
        renamingThreadKey={renamingThreadKey}
        renderEditingRow={renderEditingRow}
        activeThreadId={activeThreadId}
        onSelectThread={onSelectThread}
        onContextMenu={onThreadContextMenu}
        revealActiveRow={revealActiveRow}
      />
      {isEmpty ? (
        <p role="status" className="px-2 py-6 text-center text-xs text-sidebar-muted-foreground">
          {viewModel.isSearching ? gt("No threads found") : gt("No threads yet")}
        </p>
      ) : (
        <div className="flex flex-col">
          {visibleFolders.map((folder, index) => {
            const isRenamingFolder = folder.id === renamingFolderId;
            return (
              <SidebarFolderSection
                key={folder.id}
                folder={folder}
                expanded={isFolderExpanded(folder, index)}
                archivedExpanded={isFolderArchivedExpanded(folder)}
                layoutMode={viewModel.mode}
                forkRowKeys={props.forkRowKeys}
                jumpLabels={props.jumpLabels}
                activeThreadId={folder.id === activeFolderId ? activeThreadId : null}
                renamingThreadKey={isRenamingFolder ? renamingThreadKey : null}
                renamingTitle={isRenamingFolder ? renamingTitle : ""}
                onToggleFolder={onToggleFolder}
                onToggleArchived={onToggleFolderArchived}
                onNewThreadInFolder={onNewThreadInFolder}
                onFolderContextMenu={folder.isDraft ? undefined : onFolderContextMenu}
                onSelectThread={onSelectThread}
                onStartRename={props.onStartRename}
                onToggleArchive={onToggleArchive}
                onThreadContextMenu={onThreadContextMenu}
                onMoreClick={handleMoreClick}
                onCommitRename={onCommitRename}
                onCancelRename={onCancelRename}
                revealActiveRow={revealActiveRow}
              />
            );
          })}
          {remainingFolders > 0 ? (
            <div ref={attachFolderSentinelRef} className="mt-1">
              <button
                type="button"
                data-sidebar-folder-more=""
                onClick={() => setFolderWindowCount((count) => count + FOLDER_WINDOW_PAGE_COUNT)}
                className="mx-1 w-[calc(100%-0.5rem)] cursor-pointer rounded-xl px-2.5 py-1.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
              >
                {gt("Show {count} more", {
                  count: Math.min(FOLDER_WINDOW_PAGE_COUNT, remainingFolders),
                })}
              </button>
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
});
