import { useNavigate, useRouter, type AnyRouter } from "@tanstack/react-router";

import { GUEST_PAGE_PATH } from "../../guestPage";
import { withoutAssistantCitationHash } from "../../lib/assistantCitationNavigation";
import { resolveThreadRouteTarget, type ThreadRouteTarget } from "../../threadRoutes";

/** Settings and Usage open as modals over the last main-app view. */
export function isAppModalPage(pathname: string) {
  return (
    pathname === "/settings" ||
    pathname.startsWith("/settings/") ||
    pathname === "/usage" ||
    pathname === "/usage/"
  );
}

export function isSidebarUtilityPage(pathname: string) {
  return (
    pathname.startsWith("/projects/") || pathname === "/pull-requests" || pathname === "/issues"
  );
}

const SHELL_LESS_PATHS = new Set([
  "/pair",
  "/connect",
  "/connect-agent",
  "/approve-agent",
  GUEST_PAGE_PATH,
]);

interface AppModalReturnLocation {
  readonly href: string;
  readonly historyIndex: number;
  readonly isHistoryEntry: boolean;
  readonly threadTarget: ThreadRouteTarget | null;
}

const DISMISSED_APP_MODAL_ENTRIES_KEY = "coop:dismissed-app-modal-entries";

let mainAppHref: string | null = null;
let appModalReturnLocations: AppModalReturnLocation[] = [];
let appModalEntryKeys: string[] = [];
let initialHistoryIndex = 0;

function readDismissedAppModalEntryKeys(): string[] {
  try {
    const keys: unknown = JSON.parse(
      sessionStorage.getItem(DISMISSED_APP_MODAL_ENTRIES_KEY) ?? "[]",
    );
    return Array.isArray(keys) ? keys.filter((key): key is string => typeof key === "string") : [];
  } catch {
    return [];
  }
}

function dismissAppModalEntries(keys: readonly string[]) {
  if (keys.length === 0) return;
  const dismissed = [...readDismissedAppModalEntryKeys(), ...keys].slice(-50);
  try {
    sessionStorage.setItem(DISMISSED_APP_MODAL_ENTRIES_KEY, JSON.stringify(dismissed));
  } catch {
    // Ignore storage quota/privacy mode failures.
  }
}

/** Remembers where Settings, Usage, and the utility pages lead back to. */
export function startMainAppLocationTracking(router: AnyRouter): () => void {
  initialHistoryIndex = router.state.location.state.__TSR_index;
  appModalReturnLocations = [];
  appModalEntryKeys = [];
  const record = () => {
    const { pathname } = router.state.location;
    if (SHELL_LESS_PATHS.has(pathname)) return;
    const historyIndex = router.state.location.state.__TSR_index;
    while ((appModalReturnLocations.at(-1)?.historyIndex ?? Number.NaN) >= historyIndex) {
      appModalReturnLocations.pop();
    }
    if (isAppModalPage(pathname)) {
      const key = router.state.location.state.__TSR_key;
      if (key) appModalEntryKeys.push(key);
      return;
    }
    appModalEntryKeys = [];
    const href = withoutAssistantCitationHash(router.state.location.href);
    appModalReturnLocations.push({
      href,
      historyIndex,
      isHistoryEntry: href === router.state.location.href,
      threadTarget: resolveThreadRouteTarget(router.state.matches.at(-1)?.params ?? {}),
    });
    if (!isSidebarUtilityPage(pathname)) mainAppHref = href;
  };
  record();
  // Forward onto a dismissed modal steps back to the page it closed to instead of reopening it.
  const unsubscribeLoad = router.subscribe("onBeforeLoad", ({ fromLocation, toLocation }) => {
    const key = toLocation.state.__TSR_key;
    if (fromLocation && key && readDismissedAppModalEntryKeys().includes(key)) {
      router.history.go(fromLocation.state.__TSR_index - toLocation.state.__TSR_index);
    }
  });
  const unsubscribeResolved = router.subscribe("onResolved", record);
  return () => {
    unsubscribeLoad();
    unsubscribeResolved();
  };
}

/** The thread Settings or Usage opened over, for views mounted while the modal is open. */
export function getAppModalReturnThreadTarget() {
  return appModalReturnLocations.at(-1)?.threadTarget ?? null;
}

export function useNavigateToMainApp() {
  const navigate = useNavigate();
  return () => navigate({ href: mainAppHref ?? "/" });
}

/** Leaves Settings or Usage for the page that opened it without double-hopping history. */
export function useCloseAppModal() {
  const navigate = useNavigate();
  const router = useRouter();
  return () => {
    const returnLocation = appModalReturnLocations.at(-1);
    const href = returnLocation?.href ?? mainAppHref ?? "/";
    const returnIndex = returnLocation?.isHistoryEntry ? returnLocation.historyIndex : Number.NaN;
    const steps = router.state.location.state.__TSR_index - returnIndex;
    // Written as a negated comparison so a missing (NaN) history index also falls back to
    // client navigation.
    if (!(returnIndex >= initialHistoryIndex && steps > 0)) {
      return navigate({ href, replace: true });
    }
    dismissAppModalEntries(appModalEntryKeys);
    return router.history.go(-steps);
  };
}
