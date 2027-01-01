/** The page a guest link opens. It shows one shared thread to a browser with no Co-op Code session. */
export const GUEST_PAGE_PATH = "/guest";

export function isGuestPage(): boolean {
  return window.location.pathname === GUEST_PAGE_PATH;
}
