import { Link } from "@tanstack/react-router";
import { useGT } from "gt-react";
import { FolderPlusIcon, PlusIcon, SearchIcon, Settings2Icon, XIcon } from "lucide-react";
import {
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
  type RefObject,
} from "react";

import { cn } from "~/lib/utils";
import { useSidebar } from "../ui/sidebar";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import type { SidebarLayoutMode } from "./threadSidebarFusion.types";
import "./sidebarTopControls.css";

export interface SidebarTopControlsProps {
  layoutMode: SidebarLayoutMode;
  onLayoutModeChange: (mode: SidebarLayoutMode) => void;
  hasProjects: boolean;
  projectScope: ReactNode;
  onNewProject: () => void;
  onNewThread: (event: ReactMouseEvent) => void;
  newThreadActive: boolean;
  newThreadShortcutLabel: string | null | undefined;
  searchInputRef: RefObject<HTMLInputElement | null>;
  searchQuery: string;
  onSearchQueryChange: (value: string) => void;
  onSearchKeyDown: (event: ReactKeyboardEvent<HTMLInputElement>) => void;
  isSearching: boolean;
  searchResultCount: number;
  activeSearchResultIndex: number;
  onClearSearch: () => void;
}

export function SidebarTopControls({
  layoutMode,
  onLayoutModeChange,
  hasProjects,
  projectScope,
  onNewProject,
  onNewThread,
  newThreadActive,
  newThreadShortcutLabel,
  searchInputRef,
  searchQuery,
  onSearchQueryChange,
  onSearchKeyDown,
  isSearching,
  searchResultCount,
  activeSearchResultIndex,
  onClearSearch,
}: SidebarTopControlsProps) {
  const gt = useGT();
  const { isMobile, setOpenMobile } = useSidebar();
  const resultsVisible = isSearching && searchResultCount > 0;
  // Shrinking results can remove the active option; never leave aria-activedescendant pointing at it.
  const activeResultExists = resultsVisible && activeSearchResultIndex < searchResultCount;
  const newThreadLabel = newThreadShortcutLabel
    ? gt("New thread ({shortcut})", { shortcut: newThreadShortcutLabel })
    : gt("New thread");

  return (
    <div className="mb-3 flex flex-col gap-1.5">
      <div className="flex min-h-8 items-center justify-between gap-1.5">
        <Tooltip>
          <TooltipTrigger
            render={
              <button
                type="button"
                data-sidebar-new-thread=""
                aria-label={gt("New thread")}
                onClick={onNewThread}
                className={cn(
                  "inline-flex h-8 shrink-0 cursor-pointer items-center gap-2 rounded-full px-3 py-1.5 text-sm font-medium text-text-primary transition-[background-color,color,scale] duration-100 ease-snappy active:scale-97 motion-reduce:transition-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
                  newThreadActive ? "bg-sidebar-row-active" : "hover:bg-sidebar-row-hover",
                )}
              />
            }
          >
            <PlusIcon className="size-4 shrink-0" strokeWidth={1.75} aria-hidden />
            <span>{gt("New")}</span>
          </TooltipTrigger>
          <TooltipPopup side="top">{newThreadLabel}</TooltipPopup>
        </Tooltip>

        <div className="flex h-8 min-w-0 items-center gap-1.5">
          <div role="group" aria-label={gt("Sidebar view")} data-sidebar-view-switch="">
            <button
              type="button"
              data-sidebar-view-option=""
              aria-pressed={layoutMode === "project_tree"}
              onClick={() => onLayoutModeChange("project_tree")}
              className="focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
            >
              {gt("Projects", { $context: "sidebar view mode" })}
            </button>
            <button
              type="button"
              data-sidebar-view-option=""
              aria-pressed={layoutMode === "status_stream"}
              onClick={() => onLayoutModeChange("status_stream")}
              className="focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
            >
              {gt("Stream", { $context: "sidebar view mode" })}
            </button>
          </div>
          <Tooltip>
            <TooltipTrigger
              render={
                <button
                  type="button"
                  aria-label={gt("Add project")}
                  onClick={onNewProject}
                  className="inline-flex size-8 shrink-0 cursor-pointer items-center justify-center rounded-full text-text-muted transition-[background-color,color,scale] duration-100 ease-snappy active:scale-95 motion-reduce:transition-none hover:bg-sidebar-row-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                />
              }
            >
              <FolderPlusIcon className="size-4" strokeWidth={1.75} aria-hidden />
            </TooltipTrigger>
            <TooltipPopup side="top">{gt("Add project")}</TooltipPopup>
          </Tooltip>
        </div>
      </div>

      <div className="flex items-center gap-1.5">
        <div
          data-sidebar-search-row=""
          className="flex h-8 min-w-0 flex-1 items-center gap-2 rounded-xl px-2.5 text-sm text-text-primary"
        >
          <SearchIcon className="size-4 shrink-0 text-text-muted" strokeWidth={1.75} aria-hidden />
          <input
            ref={searchInputRef}
            type="search"
            value={searchQuery}
            onChange={(event) => onSearchQueryChange(event.currentTarget.value)}
            onKeyDown={onSearchKeyDown}
            placeholder={gt("Search", { $context: "search field placeholder" })}
            aria-label={gt("Search threads")}
            role="combobox"
            aria-autocomplete="list"
            aria-expanded={resultsVisible}
            aria-controls={resultsVisible ? "sidebar-thread-search-results" : undefined}
            aria-activedescendant={
              activeResultExists
                ? `sidebar-thread-search-result-${activeSearchResultIndex}`
                : undefined
            }
            className="min-w-0 flex-1 bg-transparent text-sm font-normal text-text-primary placeholder:text-text-muted focus:outline-none"
          />
          {isSearching ? (
            <button
              type="button"
              aria-label={gt("Clear thread search")}
              onClick={() => {
                onClearSearch();
                searchInputRef.current?.focus();
              }}
              className="inline-flex size-5 shrink-0 cursor-pointer items-center justify-center rounded-full text-text-muted transition-colors hover:bg-track-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
            >
              <XIcon className="size-3.5" strokeWidth={1.75} aria-hidden />
            </button>
          ) : null}
        </div>
        {hasProjects ? <div className="flex shrink-0 items-center">{projectScope}</div> : null}
      </div>

      <Link
        to="/settings/presets"
        onClick={() => {
          if (isMobile) setOpenMobile(false);
        }}
        className="group/customize inline-flex h-8 w-full items-center gap-2 rounded-xl px-2.5 py-1.5 text-sm font-medium text-text-secondary transition-[background-color,color,scale] duration-100 ease-snappy active:scale-99 motion-reduce:transition-none hover:bg-sidebar-row-hover hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
      >
        <Settings2Icon
          className="size-4 shrink-0 text-text-muted transition-colors group-hover/customize:text-current"
          strokeWidth={1.75}
          aria-hidden
        />
        <span>{gt("Presets")}</span>
      </Link>
    </div>
  );
}
