import type { ContextMenuSource } from "@coop-code/contracts";
import { useGT } from "gt-react";
import { memo, type ReactNode, type MouseEvent as ReactMouseEvent } from "react";

import { Kbd } from "../ui/kbd";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";
import { contextMenuSourceOf } from "../../contextMenuSource";
import { isMeaningfulGitBranch } from "./threadSidebarFusion.logic";
import type { SidebarThreadViewModel } from "./threadSidebarFusion.types";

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

export function SpotlightStatusIcon({
  liveState,
}: {
  readonly liveState: SidebarThreadViewModel["liveState"];
}) {
  if (liveState === "approval") {
    return (
      <span className="flex size-3.5 shrink-0 items-center justify-center" aria-hidden="true">
        <span
          ref={observeVisibleAnimation}
          data-sidebar-fusion-pulse=""
          data-sidebar-spotlight-dot="approval"
          className="size-2 rounded-full bg-emerald-accent"
        />
      </span>
    );
  }
  if (liveState === "error") {
    return (
      <span className="flex size-3.5 shrink-0 items-center justify-center" aria-hidden="true">
        <span data-sidebar-spotlight-dot="error" className="size-2 rounded-full" />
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
          const jumpLabel = jumpLabels?.get(thread.id);
          const isActive = thread.id === activeThreadId;
          return (
            <button
              key={thread.id}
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
              onClick={(event) => onSelectThread(event, thread)}
              onDoubleClick={(event) => onStartRename(event, thread)}
              onContextMenu={(event) => {
                event.preventDefault();
                onContextMenu(
                  thread,
                  { x: event.clientX, y: event.clientY },
                  contextMenuSourceOf(event),
                );
              }}
              data-sidebar-fork={forkRowKeys.has(thread.id) || undefined}
              className="cursor-pointer rounded-xl px-2.5 py-2 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
            >
              <div className="flex items-center gap-1.5">
                <SpotlightStatusIcon liveState={thread.liveState} />
                <span
                  data-sidebar-spotlight-title=""
                  className="min-w-0 flex-1 truncate font-medium"
                >
                  {thread.cleanTitle}
                </span>
                {jumpLabel && (
                  <Kbd aria-hidden data-jump-hint>
                    {jumpLabel}
                  </Kbd>
                )}
                {thread.liveState === "approval" ? (
                  <span
                    data-sidebar-spotlight-pill="approval"
                    className="shrink-0 rounded-full px-1.5 py-0.5 font-medium"
                  >
                    {gt("Needs approval")}
                  </span>
                ) : thread.liveState === "error" ? (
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
        })}
      </div>
    </section>
  );
});
