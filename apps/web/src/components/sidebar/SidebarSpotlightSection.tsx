import type { ContextMenuSource } from "@coop-code/contracts";
import { useGT } from "gt-react";
import { memo, type ReactNode, type MouseEvent as ReactMouseEvent } from "react";

import { Kbd } from "../ui/kbd";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";
import { contextMenuSourceOf } from "../../contextMenuSource";
import { isMeaningfulGitBranch, resolveEffectiveLiveAttention } from "./threadSidebarFusion.logic";
import type { SidebarThreadViewModel, ThreadLiveAttention } from "./threadSidebarFusion.types";
import { useThreadIntentPrefetch } from "./useThreadIntentPrefetch";

export interface SidebarSpotlightSectionProps {
  readonly forkRowKeys: ReadonlySet<string>;
  readonly jumpLabels: ReadonlyMap<string, string> | null;
  readonly onStartRename: (event: ReactMouseEvent, thread: SidebarThreadViewModel) => void;
  readonly renamingThreadKey: string | null;
  readonly renderEditingRow: (thread: SidebarThreadViewModel, parent: string) => ReactNode;
  readonly threads: readonly SidebarThreadViewModel[];
  readonly activeThreadId: string | null;
  readonly onSelectThread: (event: ReactMouseEvent, thread: SidebarThreadViewModel) => void;
  readonly onContextMenu: (
    thread: SidebarThreadViewModel,
    position: { x: number; y: number },
    source: ContextMenuSource,
  ) => void;
  readonly revealActiveRow?:
    | ((row: HTMLElement, threadKey: string) => (() => void) | undefined)
    | undefined;
}

function formatSubline(thread: SidebarThreadViewModel): string {
  const branch = thread.gitBranch?.trim();
  if (branch && isMeaningfulGitBranch(branch)) {
    return `${thread.folderName} · ${branch}`;
  }
  return thread.folderName;
}

export function resolveAttentionPillLabel(
  liveState: ThreadLiveAttention,
  gt: ReturnType<typeof useGT>,
): string | null {
  switch (liveState) {
    case "approval":
      return gt("Needs approval");
    case "input":
      return gt("Needs input");
    case "request":
      return gt("Guest request");
    case "limited":
      return gt("Usage limited");
    default:
      return null;
  }
}

export function SpotlightStatusIcon({
  liveState,
}: {
  readonly liveState: SidebarThreadViewModel["liveState"];
}) {
  if (liveState === "approval" || liveState === "input" || liveState === "request") {
    return (
      <span className="flex size-3.5 shrink-0 items-center justify-center" aria-hidden="true">
        <span
          ref={observeVisibleAnimation}
          data-sidebar-fusion-pulse=""
          data-sidebar-spotlight-dot={liveState}
          className="size-2 rounded-full"
        />
      </span>
    );
  }
  if (liveState === "limited" || liveState === "error") {
    return (
      <span className="flex size-3.5 shrink-0 items-center justify-center" aria-hidden="true">
        <span data-sidebar-spotlight-dot={liveState} className="size-2 rounded-full" />
      </span>
    );
  }
  return (
    <svg className="size-3.5 shrink-0" viewBox="0 0 16 16" aria-hidden="true">
      <circle
        cx="8"
        cy="8"
        r="6.3"
        fill="none"
        stroke="var(--sidebar-fusion-spinner-track)"
        strokeWidth="1.6"
      />
      <circle
        cx="8"
        cy="8"
        r="6.3"
        ref={observeVisibleAnimation}
        data-sidebar-fusion-spinner-arc=""
        fill="none"
        stroke="var(--sidebar-fusion-spinner-arc)"
        strokeDasharray="11 29"
        strokeLinecap="round"
        strokeWidth="1.6"
      />
    </svg>
  );
}

function SpotlightThreadCard(props: {
  readonly thread: SidebarThreadViewModel;
  readonly isActive: boolean;
  readonly isFork: boolean;
  readonly jumpLabel: string | undefined;
  readonly onSelectThread: (event: ReactMouseEvent, thread: SidebarThreadViewModel) => void;
  readonly onStartRename: (event: ReactMouseEvent, thread: SidebarThreadViewModel) => void;
  readonly onContextMenu: (
    thread: SidebarThreadViewModel,
    position: { x: number; y: number },
    source: ContextMenuSource,
  ) => void;
  readonly revealActiveRow?:
    | ((row: HTMLElement, threadKey: string) => (() => void) | undefined)
    | undefined;
}) {
  const {
    thread,
    isActive,
    isFork,
    jumpLabel,
    onSelectThread,
    onStartRename,
    onContextMenu,
    revealActiveRow,
  } = props;
  const gt = useGT();
  const intentPrefetch = useThreadIntentPrefetch(thread.threadRef);
  const effectiveLiveState = resolveEffectiveLiveAttention(thread);
  const attentionPillLabel = resolveAttentionPillLabel(effectiveLiveState, gt);
  return (
    <button
      ref={
        isActive && revealActiveRow
          ? (row) => {
              if (row === null) return;
              return revealActiveRow(row, thread.id);
            }
          : undefined
      }
      type="button"
      data-sidebar-row={thread.id}
      data-sidebar-spotlight-card=""
      data-active={isActive ? "true" : undefined}
      aria-current={isActive ? "page" : undefined}
      onPointerEnter={intentPrefetch.onPointerEnter}
      onPointerLeave={intentPrefetch.onPointerLeave}
      onPointerDown={intentPrefetch.onPointerDown}
      onClick={(event) => onSelectThread(event, thread)}
      onDoubleClick={(event) => onStartRename(event, thread)}
      onContextMenu={(event) => {
        event.preventDefault();
        onContextMenu(thread, { x: event.clientX, y: event.clientY }, contextMenuSourceOf(event));
      }}
      data-sidebar-fork={isFork || undefined}
      className="cursor-pointer rounded-xl px-2.5 py-2 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
    >
      <div className="flex items-center gap-1.5">
        <SpotlightStatusIcon liveState={effectiveLiveState} />
        <span data-sidebar-spotlight-title="" className="min-w-0 flex-1 truncate font-medium">
          {thread.cleanTitle}
        </span>
        {jumpLabel && (
          <Kbd aria-hidden data-jump-hint>
            {jumpLabel}
          </Kbd>
        )}
        {attentionPillLabel !== null ? (
          <span
            data-sidebar-spotlight-pill={effectiveLiveState}
            className="shrink-0 rounded-full px-1.5 py-0.5 font-medium"
          >
            {attentionPillLabel}
          </span>
        ) : effectiveLiveState === "error" ? (
          <span
            data-sidebar-spotlight-pill="error"
            className="shrink-0 rounded-full px-1.5 py-0.5 font-medium"
          >
            {gt("Interrupted")}
          </span>
        ) : (
          <span data-sidebar-spotlight-pill="running" className="shrink-0">
            {gt("Running")}
          </span>
        )}
      </div>
      <div className="mt-0.5 flex items-center justify-between gap-2 pl-5">
        <span data-sidebar-spotlight-subline="" className="min-w-0 truncate">
          {formatSubline(thread)}
        </span>
        {thread.agentLabel ? (
          <span data-sidebar-spotlight-agent="" className="shrink-0">
            {thread.agentLabel}
          </span>
        ) : null}
      </div>
    </button>
  );
}

export const SidebarSpotlightSection = memo(function SidebarSpotlightSection({
  threads,
  forkRowKeys,
  jumpLabels,
  onStartRename,
  renamingThreadKey,
  renderEditingRow,
  activeThreadId,
  onSelectThread,
  onContextMenu,
  revealActiveRow,
}: SidebarSpotlightSectionProps) {
  const gt = useGT();

  if (threads.length === 0) {
    return null;
  }

  return (
    <section data-sidebar-spotlight="" className="mb-3">
      <div data-sidebar-spotlight-heading="" className="mb-1.5 px-2 font-medium">
        {gt("Live focus · {count}", { count: threads.length })}
      </div>
      <div className="flex flex-col gap-1.5">
        {threads.map((thread) => {
          if (thread.id === renamingThreadKey) return renderEditingRow(thread, "spotlight");
          return (
            <SpotlightThreadCard
              key={thread.id}
              thread={thread}
              isActive={thread.id === activeThreadId}
              isFork={forkRowKeys.has(thread.id)}
              jumpLabel={jumpLabels?.get(thread.id)}
              onSelectThread={onSelectThread}
              onStartRename={onStartRename}
              onContextMenu={onContextMenu}
              revealActiveRow={revealActiveRow}
            />
          );
        })}
      </div>
    </section>
  );
});
