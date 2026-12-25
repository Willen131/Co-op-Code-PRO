import { isChatWorkspaceActive } from "../../browser/workspaceModeStore";
import { navigateFromSidebar } from "../sidebar/navigateFromSidebar";
import { useEffect, useRef, useState, type ComponentType, type KeyboardEvent } from "react";
import {
  BarChart3Icon,
  BookOpenIcon,
  BotIcon,
  DatabaseIcon,
  GitBranchIcon,
  GlobeIcon,
  InfoIcon,
  PaletteIcon,
  SearchIcon,
  Settings2Icon,
  SlidersHorizontalIcon,
  SmartphoneIcon,
  WrenchIcon,
  XIcon,
} from "lucide-react";
import { resolveEventKeys } from "@coop-code/shared/keybindings";
import { Link, useLocation, useNavigate } from "@tanstack/react-router";
import { T, useGT, useMessages } from "gt-react";

import { cn } from "../../lib/utils";
import { Button } from "../ui/button";
import { Kbd } from "../ui/kbd";
import {
  SidebarGroup,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarInput,
} from "../ui/sidebar";
import { scrollToSettingsTarget } from "./settingsLayout";
import {
  searchSettings,
  revealSettingsSearchTarget,
  SETTINGS_CATEGORIES,
  settingsCategoryForPath,
  SETTINGS_SECTION_LABELS,
  type SettingsPath,
  type SettingsSearchItem,
} from "./settingsSearch";
import { useAvailableSettingsSearchItems } from "./useAvailableSettingsSearchItems";
import { handleSettingsSectionKeyDown } from "./settingsSectionNavigation";
import { workspaceAreaProps } from "../../lib/workspaceFocus";

const CATEGORY_ICONS: Partial<Record<SettingsPath, ComponentType<{ className?: string }>>> = {
  "/settings/general": Settings2Icon,
  "/settings/appearance": PaletteIcon,
  "/settings/providers": BotIcon,
  "/settings/presets": SlidersHorizontalIcon,
  "/settings/chat-browser": GlobeIcon,
  "/settings/api-delegation": SearchIcon,
  "/settings/mobile-access": SmartphoneIcon,
  "/settings/usage-monitor": BarChart3Icon,
  "/settings/projects": GitBranchIcon,
  "/settings/memories": BookOpenIcon,
  "/settings/keybindings": WrenchIcon,
  "/settings/cache": DatabaseIcon,
  "/settings/about": InfoIcon,
};

// Attached only to the highlighted result, so it runs whenever the highlight lands on a row.
function scrollResultIntoView(row: HTMLElement | null) {
  row?.scrollIntoView({ block: "nearest" });
}

export function SettingsSidebarNav({ pathname }: { pathname: string }) {
  const gt = useGT();
  const m = useMessages();
  const navArea = workspaceAreaProps("settings-nav", 0, gt("Settings sections"));
  const navigate = useNavigate();
  const currentHash = useLocation({ select: (location) => location.hash });
  const activeCategory = settingsCategoryForPath(pathname);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  // Below md the nav is an icon rail; searching expands it over the page.
  const [compactSearchOpen, setCompactSearchOpen] = useState(false);
  const [activeResultIndex, setActiveResultIndex] = useState(0);
  const searchableItems = useAvailableSettingsSearchItems();
  const results = searchSettings(query, searchableItems, m);
  const isSearching = query.trim().length > 0;
  const hasResults = results.length > 0;
  const maxResultIndex = Math.max(results.length - 1, 0);
  // Persist the clamp so a shrink-then-recover of results keeps the clamped highlight.
  if (activeResultIndex > maxResultIndex) {
    setActiveResultIndex(maxResultIndex);
  }

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- window keydown listener for the find and slash search shortcuts
  useEffect(() => {
    const handleKeyDown = (event: globalThis.KeyboardEvent) => {
      if (isChatWorkspaceActive() || event.defaultPrevented || event.isComposing) return;
      const eventKeys = resolveEventKeys(event);
      const isFindShortcut =
        eventKeys.has("f") && (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey;
      // Shift is allowed only when the layout types "/" with it (German Shift+7); Shift on
      // the physical Slash key types "?" or "," instead.
      const isSlashShortcut =
        eventKeys.has("/") &&
        (event.key === "/" || !event.shiftKey) &&
        !event.metaKey &&
        !event.ctrlKey &&
        !event.altKey;
      if (!isFindShortcut && !isSlashShortcut) return;

      const target = event.target;
      if (
        target instanceof HTMLElement &&
        ((isSlashShortcut &&
          (target.tagName === "INPUT" ||
            target.tagName === "TEXTAREA" ||
            target.isContentEditable)) ||
          target.closest(
            '[role="dialog"]:not([data-app-modal]), [aria-modal="true"]:not([data-app-modal]), [data-slot$="popup"]:not([data-app-modal]), [data-keybinding-capture]',
          ) !== null)
      ) {
        return;
      }

      event.preventDefault();
      setCompactSearchOpen(true);
      searchInputRef.current?.focus();
      searchInputRef.current?.select();
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, []);

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- focuses the search input DOM node after the compact search opens
  useEffect(() => {
    if (compactSearchOpen) searchInputRef.current?.focus();
  }, [compactSearchOpen]);

  const handleSectionClick = (to: SettingsPath, button: HTMLButtonElement) => {
    navigateFromSidebar(button, () => navigate({
      to,
      hash: "",
      replace: true,
      hashScrollIntoView: false,
    }));
  };

  const clearSearch = () => {
    setQuery("");
    setActiveResultIndex(0);
  };
  const handleSearchResultClick = (item: SettingsSearchItem) => {
    clearSearch();
    setCompactSearchOpen(false);
    const targetId = item.targetId ?? item.id;
    revealSettingsSearchTarget(targetId);
    if (pathname === item.to && currentHash.replace(/^#/, "") === targetId) {
      scrollToSettingsTarget(targetId);
      return;
    }
    void navigate({
      to: item.to,
      hash: targetId,
      replace: true,
      hashScrollIntoView: false,
      state: { settingsTargetHighlight: true },
    });
  };

  const handleSearchKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    if (event.key === "Escape" && isSearching) {
      event.preventDefault();
      event.stopPropagation();
      clearSearch();
      return;
    }
    if (results.length === 0) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setActiveResultIndex((activeResultIndex + 1) % results.length);
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      setActiveResultIndex((activeResultIndex - 1 + results.length) % results.length);
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      const result = results[activeResultIndex];
      if (result) handleSearchResultClick(result);
    }
  };

  return (
    <nav
      {...navArea}
      role="navigation"
      className={cn(
        "flex w-60 shrink-0 flex-col bg-chassis text-text-primary max-md:w-14",
        compactSearchOpen &&
          "max-md:absolute max-md:inset-y-0 max-md:start-0 max-md:z-10 max-md:w-full",
      )}
    >
      <div
        tabIndex={-1}
        className="min-h-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain [overflow-anchor:none] [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
      >
        <SidebarGroup>
          <div className="flex flex-col gap-2">
            <div
              className={cn(
                "flex h-9 items-center gap-2 rounded-xl bg-track px-2.5 py-1.5 text-sm font-medium text-text-muted transition-colors hover:bg-track-hover hover:text-text-primary focus-within:bg-canvas focus-within:text-text-primary focus-within:ring-1 focus-within:ring-inset focus-within:ring-border-strong",
                !compactSearchOpen && "max-md:hidden",
              )}
            >
              <SearchIcon className="size-4 shrink-0 text-text-muted" />
              {/* Native search inputs clear on Escape even during IME composition. */}
              <SidebarInput
                ref={searchInputRef}
                nativeInput
                type="text"
                value={query}
                onChange={(event) => {
                  setQuery(event.currentTarget.value);
                  setActiveResultIndex(0);
                }}
                onKeyDown={handleSearchKeyDown}
                onFocus={() => setCompactSearchOpen(true)}
                onBlur={() => {
                  if (!isSearching) setCompactSearchOpen(false);
                }}
                placeholder={gt("Search")}
                aria-label={gt("Search settings")}
                role="combobox"
                aria-autocomplete="list"
                aria-expanded={isSearching && hasResults}
                aria-controls={isSearching && hasResults ? "settings-search-results" : undefined}
                aria-activedescendant={
                  isSearching && results[activeResultIndex]
                    ? `settings-search-result-${results[activeResultIndex].id}`
                    : undefined
                }
                className="min-w-0 flex-1"
              />
              {isSearching ? (
                <Button
                  type="button"
                  size="icon-micro"
                  variant="ghost-muted"
                  className="shrink-0"
                  aria-label={gt("Clear settings search")}
                  onClick={() => {
                    clearSearch();
                    searchInputRef.current?.focus();
                  }}
                >
                  <XIcon className="size-3" />
                </Button>
              ) : (
                <Kbd>/</Kbd>
              )}
            </div>
            {isSearching && results.length === 0 ? (
              <p
                role="status"
                className="px-2 py-6 text-center text-xs text-sidebar-muted-foreground"
              >
                <T>No settings found</T>
              </p>
            ) : null}
            {isSearching ? (
              <SidebarMenu
                id={hasResults ? "settings-search-results" : undefined}
                role={hasResults ? "listbox" : undefined}
                aria-label={hasResults ? gt("Settings search results") : undefined}
              >
                {results.map((item, index) => (
                  <SidebarMenuItem
                    key={item.id}
                    role="presentation"
                    ref={index === activeResultIndex ? scrollResultIntoView : undefined}
                  >
                    <button
                      type="button"
                      id={`settings-search-result-${item.id}`}
                      role="option"
                      aria-selected={index === activeResultIndex}
                      tabIndex={-1}
                      data-active={index === activeResultIndex}
                      data-sidebar="menu-button"
                      data-slot="sidebar-menu-button"
                      className={cn(
                        "flex min-h-10 w-full cursor-pointer items-start rounded-xl px-2.5 py-2 text-left transition-[color,background-color,scale] duration-150 ease-snappy outline-none active:scale-99 motion-reduce:transition-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
                        index === activeResultIndex
                          ? "bg-sidebar-row-active text-text-primary"
                          : "text-text-secondary hover:bg-sidebar-row-hover hover:text-text-primary",
                      )}
                      onMouseMove={() => setActiveResultIndex(index)}
                      onClick={() => handleSearchResultClick(item)}
                    >
                      <span className="min-w-0 flex-1">
                        <span className="block break-words whitespace-normal text-sm font-medium text-text-primary">
                          {m(item.title)}
                        </span>
                        <span className="block whitespace-normal text-2xs text-text-muted">
                          {m(
                            settingsCategoryForPath(item.to)?.label ??
                              SETTINGS_SECTION_LABELS[item.to],
                          )}
                        </span>
                      </span>
                    </button>
                  </SidebarMenuItem>
                ))}
              </SidebarMenu>
            ) : (
              <div className="flex flex-col gap-4">
                {compactSearchOpen ? null : (
                  <SidebarMenu className="md:hidden">
                    <SidebarMenuItem>
                      <SidebarMenuButton
                        aria-label={gt("Search settings")}
                        onClick={() => setCompactSearchOpen(true)}
                      >
                        <SearchIcon />
                      </SidebarMenuButton>
                    </SidebarMenuItem>
                  </SidebarMenu>
                )}
                <SidebarMenu onKeyDown={handleSettingsSectionKeyDown}>
                  {SETTINGS_CATEGORIES.map((category) => {
                    const to = category.paths[0];
                    const Icon = CATEGORY_ICONS[to] ?? Settings2Icon;
                    const isActive = activeCategory === category;
                    return (
                      <SidebarMenuItem key={to}>
                        <button
                          type="button"
                          data-settings-section={to}
                          data-active={isActive}
                          data-sidebar="menu-button"
                          data-slot="sidebar-menu-button"
                          aria-current={isActive ? "page" : undefined}
                          aria-label={m(category.label)}
                          className={cn(
                            "flex h-9 w-full cursor-pointer items-center gap-2.5 overflow-hidden rounded-xl px-2.5 py-1.5 text-left text-sm transition-[color,background-color,scale] duration-150 ease-snappy outline-none active:scale-98 motion-reduce:transition-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring [&>svg]:size-4 [&>svg]:shrink-0",
                            !compactSearchOpen && "max-md:justify-center max-md:px-0",
                            isActive
                              ? "bg-sidebar-row-active font-medium text-text-primary [&>svg]:text-text-primary"
                              : "font-medium text-text-muted hover:bg-sidebar-row-hover hover:text-text-primary [&>svg]:text-text-muted hover:[&>svg]:text-text-primary",
                          )}
                          onClick={(event) => handleSectionClick(to, event.currentTarget)}
                        >
                          <Icon aria-hidden />
                          <span className={cn("truncate", !compactSearchOpen && "max-md:sr-only")}>
                            {m(category.label)}
                          </span>
                        </button>
                      </SidebarMenuItem>
                    );
                  })}
                </SidebarMenu>
              </div>
            )}
          </div>
        </SidebarGroup>
      </div>
    </nav>
  );
}

export function SettingsSubpageNav({ pathname }: { pathname: string }) {
  const category = settingsCategoryForPath(pathname);
  const gt = useGT();
  const m = useMessages();
  if (!category || category.paths.length < 2) return null;

  return (
    <nav
      aria-label={gt("Settings pages")}
      className="shrink-0 border-b border-hairline px-3 py-2.5 sm:px-5"
    >
      <div className="flex w-full flex-wrap items-center gap-1 rounded-full bg-track p-1">
        {category.paths.map((to) => {
          const isCurrent = to === pathname;
          return (
            <Link
              key={to}
              to={to}
              hash=""
              replace
              aria-current={isCurrent ? "page" : undefined}
              className={cn(
                "flex-1 rounded-full px-3 py-1.5 text-center text-sm whitespace-nowrap transition-[color,background-color,box-shadow,scale] duration-150 ease-snappy active:scale-98 motion-reduce:transition-none focus-visible:outline-2 focus-visible:outline-ring",
                isCurrent
                  ? "bg-float-pill font-medium text-text-primary shadow-float-pill"
                  : "text-text-muted hover:text-text-primary",
              )}
            >
              {m(SETTINGS_SECTION_LABELS[to])}
            </Link>
          );
        })}
      </div>
    </nav>
  );
}
