import type { ContextMenuSource } from "@coop-code/contracts";
import { ChevronDownIcon, ChevronRightIcon, PlusIcon } from "lucide-react";
import { useGT } from "gt-react";
import { memo, useState, type MouseEvent as ReactMouseEvent } from "react";

import { cn } from "~/lib/utils";
import { contextMenuSourceOf } from "../../contextMenuSource";
import { SidebarFusionThreadRow } from "./SidebarFusionThreadRow";
import { resolveVisibleFolderThreads } from "./threadSidebarFusion.logic";
import type {
  SidebarFolderGroupViewModel,
  SidebarLayoutMode,
  SidebarThreadViewModel,
} from "./threadSidebarFusion.types";

const DEFAULT_ACTIVE_LIMIT = 8;
const DEFAULT_ARCHIVED_PAGE_SIZE = 12;

export interface SidebarFolderSectionProps {
  readonly folder: SidebarFolderGroupViewModel;
  readonly expanded: boolean;
  readonly archivedExpanded: boolean;
  readonly layoutMode: SidebarLayoutMode;
  readonly forkRowKeys: ReadonlySet<string>;
  readonly jumpLabels: ReadonlyMap<string, string> | null;
  readonly activeThreadId?: string | null | undefined;
  readonly renamingThreadKey?: string | null | undefined;
  readonly renamingTitle?: string | undefined;
  readonly onToggleFolder: (folderId: string) => void;
  readonly onToggleArchived: (folderId: string) => void;
  readonly onNewThreadInFolder: (folder: SidebarFolderGroupViewModel) => void;
  readonly onFolderContextMenu?:
    | ((
        folder: SidebarFolderGroupViewModel,
        position: { x: number; y: number },
        source: ContextMenuSource,
      ) => void)
    | undefined;
  readonly onSelectThread: (event: ReactMouseEvent, thread: SidebarThreadViewModel) => void;
  readonly onStartRename: (event: ReactMouseEvent, thread: SidebarThreadViewModel) => void;
  readonly onToggleArchive: (thread: SidebarThreadViewModel) => void;
  readonly onThreadContextMenu: (
    thread: SidebarThreadViewModel,
    position: { x: number; y: number },
    source: ContextMenuSource,
  ) => void;
  readonly onMoreClick: (
    thread: SidebarThreadViewModel,
    event: ReactMouseEvent<HTMLButtonElement>,
  ) => void;
  readonly onCommitRename: (thread: SidebarThreadViewModel, title: string) => void;
  readonly onCancelRename: () => void;
  readonly revealActiveRow?:
    | ((row: HTMLElement, threadKey: string) => (() => void) | undefined)
    | undefined;
  readonly activeLimit?: number | undefined;
  readonly archivedPageSize?: number | undefined;
}

function sidebarFusionFolderRowId(folderId: string): string {
  return `folder:${folderId}`;
}

export const SidebarFolderSection = memo(function SidebarFolderSection({
  folder,
  expanded,
  archivedExpanded,
  layoutMode,
  forkRowKeys,
  jumpLabels,
  activeThreadId = null,
  renamingThreadKey = null,
  renamingTitle = "",
  onToggleFolder,
  onToggleArchived,
  onNewThreadInFolder,
  onFolderContextMenu,
  onSelectThread,
  onStartRename,
  onToggleArchive,
  onThreadContextMenu,
  onMoreClick,
  onCommitRename,
  onCancelRename,
  revealActiveRow,
  activeLimit = DEFAULT_ACTIVE_LIMIT,
  archivedPageSize = DEFAULT_ARCHIVED_PAGE_SIZE,
}: SidebarFolderSectionProps) {
  const gt = useGT();
  const [additionalRows, setAdditionalRows] = useState(0);
  const [archivedPages, setArchivedPages] = useState(1);
  const rowId = sidebarFusionFolderRowId(folder.id);

  const {
    visibleActiveThreads,
    remainingActiveCount,
    visibleArchivedThreads,
    remainingArchivedCount,
    nextArchivedPages,
  } = resolveVisibleFolderThreads({
    folder,
    activeThreadId,
    showAllActive: false,
    activeLimit: activeLimit + additionalRows,
    archivedPages,
    archivedPageSize,
  });

  const renderThreadRow = (thread: SidebarThreadViewModel) => (
    <SidebarFusionThreadRow
      key={thread.id}
      thread={thread}
      isFork={forkRowKeys.has(thread.id)}
      layoutMode={layoutMode}
      jumpLabel={jumpLabels?.get(thread.id)}
      onStartRename={onStartRename}
      isActive={thread.id === activeThreadId}
      isRenaming={thread.id === renamingThreadKey}
      renamingTitle={thread.id === renamingThreadKey ? renamingTitle : ""}
      onSelect={onSelectThread}
      onToggleArchive={onToggleArchive}
      onContextMenu={onThreadContextMenu}
      onMoreClick={onMoreClick}
      onCommitRename={onCommitRename}
      onCancelRename={onCancelRename}
      navigationParent={rowId}
      revealRef={thread.id === activeThreadId ? revealActiveRow : undefined}
    />
  );

  return (
    <div data-sidebar-folder={folder.id} className="mt-3 first:mt-0">
      <div className="group/folder-header relative flex items-center pe-1">
        <button
          type="button"
          data-sidebar-row={rowId}
          data-sidebar-folder-trigger=""
          aria-expanded={expanded}
          onClick={() => onToggleFolder(folder.id)}
          onContextMenu={(event) => {
            if (!onFolderContextMenu) return;
            event.preventDefault();
            onFolderContextMenu(
              folder,
              { x: event.clientX, y: event.clientY },
              contextMenuSourceOf(event),
            );
          }}
          className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 rounded-xl px-2.5 py-1.5 text-left font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        >
          <span className="truncate">{folder.name}</span>
          <ChevronDownIcon
            aria-hidden="true"
            className={cn(
              "size-3.5 shrink-0 transition-transform duration-150",
              expanded ? "rotate-0" : "-rotate-90",
            )}
          />
          {!expanded && folder.spotlightCount > 0 ? (
            <span
              aria-hidden="true"
              data-sidebar-folder-dot=""
              className="size-1.5 shrink-0 rounded-full bg-emerald-accent"
            />
          ) : null}
        </button>
        <button
          type="button"
          data-sidebar-folder-add=""
          aria-label={gt("New thread in {project}", { project: folder.name })}
          onClick={() => onNewThreadInFolder(folder)}
          className="flex size-6 shrink-0 cursor-pointer items-center justify-center rounded-full opacity-0 transition-opacity duration-150 outline-none group-hover/folder-header:opacity-100 group-focus-within/folder-header:opacity-100 focus-visible:opacity-100 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        >
          <PlusIcon aria-hidden="true" className="size-3.5" />
        </button>
      </div>
      {expanded ? (
        <div className="mt-0.5 flex flex-col gap-0.5 ps-2">
          {visibleActiveThreads.map(renderThreadRow)}
          {remainingActiveCount > 0 ? (
            <button
              type="button"
              data-sidebar-folder-more=""
              onClick={() => setAdditionalRows(visibleActiveThreads.length - activeLimit + 50)}
              className="mx-1 mt-0.5 cursor-pointer rounded-xl px-2.5 py-1.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
            >
              {gt("Show {count} more", { count: Math.min(50, remainingActiveCount) })}
            </button>
          ) : null}
          {folder.archivedThreads.length > 0 ? (
            <div className="mt-1.5 flex flex-col">
              <button
                type="button"
                data-sidebar-folder-archived-trigger=""
                aria-expanded={archivedExpanded}
                onClick={() => onToggleArchived(folder.id)}
                className="mx-1 flex cursor-pointer items-center gap-1.5 rounded-xl px-2 py-1.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
              >
                <ChevronRightIcon
                  aria-hidden="true"
                  className={cn(
                    "size-3 shrink-0 transition-transform duration-150",
                    archivedExpanded ? "rotate-90" : "rotate-0",
                  )}
                />
                <span>{gt("Settled · {count}", { count: folder.archivedThreads.length })}</span>
              </button>
              {archivedExpanded ? (
                <div
                  data-sidebar-folder-archived-list=""
                  className="mt-0.5 flex flex-col gap-0.5 ps-2"
                >
                  {visibleArchivedThreads.map(renderThreadRow)}
                  {remainingArchivedCount > 0 ? (
                    <button
                      type="button"
                      data-sidebar-folder-more=""
                      onClick={() => setArchivedPages(nextArchivedPages)}
                      className="mx-1 mt-0.5 cursor-pointer rounded-xl px-2.5 py-1.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                    >
                      {gt("Show {count} more", { count: remainingArchivedCount })}
                    </button>
                  ) : null}
                </div>
              ) : null}
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
});
