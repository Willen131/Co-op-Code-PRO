import type { ContextMenuSource } from "@coop-code/contracts";
import { useGT } from "gt-react";
import {
  AlarmClockIcon,
  CheckIcon,
  MoreHorizontalIcon,
  PinIcon,
  RotateCcwIcon,
} from "lucide-react";
import {
  memo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import { contextMenuSourceOf } from "../../contextMenuSource";
import { useThreadSelectionStore } from "../../threadSelectionStore";
import { useUiStateStore } from "../../uiStateStore";
import { Kbd } from "../ui/kbd";
import "./sidebarFusion.css";
import { resolveAttentionPillLabel, SpotlightStatusIcon } from "./SidebarSpotlightSection";
import { isMeaningfulGitBranch, resolveEffectiveLiveAttention } from "./threadSidebarFusion.logic";
import type { SidebarLayoutMode, SidebarThreadViewModel } from "./threadSidebarFusion.types";
import { useThreadIntentPrefetch } from "./useThreadIntentPrefetch";

export interface SidebarFusionThreadRowProps {
  thread: SidebarThreadViewModel;
  isFork: boolean;
  layoutMode: SidebarLayoutMode;
  jumpLabel: string | undefined;
  onStartRename: (event: ReactMouseEvent, thread: SidebarThreadViewModel) => void;
  isActive: boolean;
  isRenaming: boolean;
  renamingTitle: string;
  onSelect: (event: ReactMouseEvent, thread: SidebarThreadViewModel) => void;
  onToggleArchive: (thread: SidebarThreadViewModel) => void;
  onContextMenu: (
    thread: SidebarThreadViewModel,
    position: { x: number; y: number },
    source: ContextMenuSource,
  ) => void;
  onMoreClick: (thread: SidebarThreadViewModel, event: ReactMouseEvent<HTMLButtonElement>) => void;
  onCommitRename: (thread: SidebarThreadViewModel, title: string) => void;
  onCancelRename: () => void;
  navigationParent?: string | undefined;
  revealRef?: ((row: HTMLElement, threadKey: string) => (() => void) | undefined) | undefined;
}

function buildThreadRowTooltip(thread: SidebarThreadViewModel): string {
  return [
    thread.rawTitle,
    thread.folderPath ?? thread.folderName,
    thread.agentLabel,
    thread.relativeTimeText,
  ]
    .map((part) => part?.trim())
    .filter((part): part is string => Boolean(part))
    .join(" · ");
}

function resolveBranchPill(gitBranch: string | undefined): string | null {
  const trimmed = gitBranch?.trim();
  return trimmed && isMeaningfulGitBranch(trimmed) ? trimmed : null;
}

function FusionThreadRenameInput(props: {
  title: string;
  onCommit: (title: string) => void;
  onCancel: () => void;
}) {
  // Enter and Escape blur the input as it unmounts; that blur must not commit again.
  const [title, setTitle] = useState(props.title);
  const settledRef = useRef(false);
  const gt = useGT();

  const handleKeyDown = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    event.stopPropagation();
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter") {
      event.preventDefault();
      settledRef.current = true;
      props.onCommit(title);
    } else if (event.key === "Escape") {
      event.preventDefault();
      settledRef.current = true;
      props.onCancel();
    }
  };

  return (
    <input
      autoFocus
      value={title}
      dir="auto"
      aria-label={gt("Thread title")}
      onChange={(event) => setTitle(event.target.value)}
      onFocus={(event) => event.currentTarget.select()}
      onKeyDown={handleKeyDown}
      onBlur={() => {
        if (!settledRef.current) props.onCommit(title);
      }}
      onClick={(event) => event.stopPropagation()}
      onDoubleClick={(event) => event.stopPropagation()}
      data-sidebar-fusion-rename-input=""
      className="-mx-1 min-w-0 flex-1 rounded-lg px-1.5 outline-none"
    />
  );
}

export const SidebarFusionThreadRow = memo(function SidebarFusionThreadRow(
  props: SidebarFusionThreadRowProps,
) {
  const {
    thread,
    layoutMode,
    isActive,
    isRenaming,
    renamingTitle,
    onSelect,
    onToggleArchive,
    onContextMenu,
    onMoreClick,
    onCommitRename,
    onCancelRename,
    navigationParent,
    revealRef,
  } = props;
  const gt = useGT();
  const isSelected = useThreadSelectionStore((state) => state.selectedThreadKeys.has(thread.id));
  const localLastVisitedAt = useUiStateStore((state) => state.threadLastVisitedAtById[thread.id]);
  const intentPrefetch = useThreadIntentPrefetch(thread.threadRef);

  const rowRef =
    revealRef !== undefined
      ? (row: HTMLDivElement | null) => {
          if (row === null) return;
          return revealRef(row, thread.id);
        }
      : undefined;

  const handleContextMenu = (event: ReactMouseEvent<HTMLDivElement>) => {
    event.preventDefault();
    onContextMenu(thread, { x: event.clientX, y: event.clientY }, contextMenuSourceOf(event));
  };

  const tooltipTitle = buildThreadRowTooltip(thread);
  const branchPill = resolveBranchPill(thread.gitBranch);
  const archiveLabel = thread.isArchived ? gt("Move back to active") : gt("Mark settled");
  const moreLabel = gt("More thread actions");
  const effectiveLiveState = resolveEffectiveLiveAttention(thread);
  const attentionPillLabel = resolveAttentionPillLabel(effectiveLiveState, gt);
  const isUnread = (() => {
    if (isActive || !thread.isUnread) return false;
    if (!localLastVisitedAt) return true;
    const visitedMs = Date.parse(localLastVisitedAt);
    return Number.isNaN(visitedMs) || thread.updatedAt > visitedMs;
  })();

  return (
    <div
      ref={rowRef}
      onContextMenu={handleContextMenu}
      data-sidebar-fusion-row=""
      data-active={isActive ? "true" : undefined}
      data-selected={isSelected ? "true" : undefined}
      data-archived={thread.isArchived ? "true" : undefined}
      data-sidebar-row={isRenaming ? thread.id : undefined}
      data-sidebar-parent={isRenaming ? navigationParent : undefined}
      data-sidebar-fork={props.isFork || undefined}
      className="group/fusion-row relative flex items-center rounded-xl transition-colors"
    >
      {isRenaming ? (
        <div className="flex min-w-0 flex-1 items-center px-2.5 py-2">
          <FusionThreadRenameInput
            title={renamingTitle}
            onCommit={(title) => onCommitRename(thread, title)}
            onCancel={onCancelRename}
          />
        </div>
      ) : (
        <>
          <button
            type="button"
            data-sidebar-row={thread.id}
            data-sidebar-parent={navigationParent}
            aria-current={isActive ? "page" : undefined}
            aria-selected={isSelected || undefined}
            // oxlint-disable-next-line coop/no-native-title-tooltip -- Native title avoids per-row tooltip overhead.
            title={tooltipTitle}
            onPointerEnter={intentPrefetch.onPointerEnter}
            onPointerLeave={intentPrefetch.onPointerLeave}
            onPointerDown={intentPrefetch.onPointerDown}
            onClick={(event) => onSelect(event, thread)}
            onDoubleClick={(event) => props.onStartRename(event, thread)}
            className="flex min-w-0 flex-1 items-center gap-1.5 rounded-xl px-2.5 py-2 text-start outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-ring group-hover/fusion-row:pe-16 group-focus-within/fusion-row:pe-16"
          >
            {effectiveLiveState !== "idle" ? (
              <span
                data-sidebar-fusion-status={effectiveLiveState}
                className="inline-flex shrink-0 items-center"
              >
                <SpotlightStatusIcon liveState={effectiveLiveState} />
              </span>
            ) : isUnread ? (
              <span
                aria-hidden="true"
                data-sidebar-fusion-unread-dot=""
                className="size-1.5 shrink-0 rounded-full"
              />
            ) : null}
            {thread.isPinned ? (
              <PinIcon
                aria-hidden="true"
                data-sidebar-fusion-pin=""
                className="size-3 shrink-0 text-text-muted"
              />
            ) : null}
            <span data-sidebar-fusion-title="" className="min-w-0 truncate">
              {thread.cleanTitle || thread.rawTitle}
            </span>
            {attentionPillLabel !== null ? (
              <span
                data-sidebar-fusion-pill={effectiveLiveState}
                className="ms-1 shrink-0 rounded-full px-1.5 py-0.5 font-medium"
              >
                {attentionPillLabel}
              </span>
            ) : null}
            {thread.isSnoozed ? (
              <span
                data-sidebar-fusion-snooze=""
                className="inline-flex shrink-0 items-center gap-1 text-xs"
              >
                <AlarmClockIcon aria-hidden="true" className="size-3 shrink-0" />
                {thread.snoozeWakeLabel ? (
                  <span className="truncate">{thread.snoozeWakeLabel}</span>
                ) : null}
              </span>
            ) : null}
            {layoutMode === "status_stream" && thread.folderName ? (
              <span data-sidebar-fusion-folder-tag="" className="ml-1 shrink-0 truncate">
                {thread.folderName}
              </span>
            ) : null}
            {branchPill ? (
              <span
                data-sidebar-fusion-branch-pill=""
                className="ms-1 shrink-0 truncate rounded-full px-1.5 py-0.5 font-mono text-xs"
              >
                {branchPill}
              </span>
            ) : null}
            {props.jumpLabel && (
              <Kbd aria-hidden data-jump-hint className="ms-auto shrink-0">
                {props.jumpLabel}
              </Kbd>
            )}
          </button>

          <div className="pointer-events-none absolute end-1.5 top-1/2 flex -translate-y-1/2 items-center gap-0.5 opacity-0 motion-safe:transition-opacity group-hover/fusion-row:pointer-events-auto group-hover/fusion-row:opacity-100 group-focus-within/fusion-row:pointer-events-auto group-focus-within/fusion-row:opacity-100">
            <button
              type="button"
              data-sidebar-fusion-action=""
              aria-label={archiveLabel}
              onClick={(event) => {
                event.stopPropagation();
                onToggleArchive(thread);
              }}
              className="flex size-6 cursor-pointer items-center justify-center rounded-full text-text-secondary transition-colors hover:text-text-primary focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-ring"
            >
              {thread.isArchived ? (
                <RotateCcwIcon className="size-3.5" />
              ) : (
                <CheckIcon className="size-3.5" />
              )}
            </button>
            <button
              type="button"
              data-sidebar-fusion-action=""
              aria-label={moreLabel}
              onClick={(event) => {
                event.stopPropagation();
                onMoreClick(thread, event);
              }}
              className="flex size-6 cursor-pointer items-center justify-center rounded-full text-text-secondary transition-colors hover:text-text-primary focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-ring"
            >
              <MoreHorizontalIcon className="size-3.5" />
            </button>
          </div>
        </>
      )}
    </div>
  );
});
