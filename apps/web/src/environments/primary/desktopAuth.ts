import { PRIMARY_LOCAL_ENVIRONMENT_ID, type DesktopBridge } from "@coop-code/contracts";
import { isLoopbackHostname } from "@coop-code/shared/hostClassification";

let cachedBridge: DesktopBridge | undefined;
let cachedToken: string | null = null;
let inFlight: Promise<string | null> | null = null;

function currentBridge() {
  const bridge = globalThis.window?.desktopBridge;
  if (bridge !== cachedBridge) {
    cachedBridge = bridge;
    invalidateDesktopPrimaryBearerToken();
  }
  return bridge;
}

export function matchesDesktopPrimary(httpBaseUrl: string, wsBaseUrl?: string): boolean {
  const http = URL.parse(httpBaseUrl);
  if (!http || !isLoopbackHostname(http.hostname)) return false;
  const primary = currentBridge()
    ?.getLocalEnvironmentBootstraps?.()
    .find((row) => row.id === PRIMARY_LOCAL_ENVIRONMENT_ID);
  if (!primary?.httpBaseUrl || URL.parse(primary.httpBaseUrl)?.origin !== http.origin) return false;
  if (wsBaseUrl === undefined) return true;
  if (!primary.wsBaseUrl) return false;
  const ws = URL.parse(wsBaseUrl);
  return (
    ws !== null &&
    ws.host === http.host &&
    ws.protocol === (http.protocol === "https:" ? "wss:" : "ws:") &&
    URL.parse(primary.wsBaseUrl)?.origin === ws.origin
  );
}

export function peekCachedDesktopPrimaryBearerToken(): string | null {
  return currentBridge() ? cachedToken : null;
}

export function readDesktopPrimaryBearerToken(): Promise<string | null> {
  const token = peekCachedDesktopPrimaryBearerToken();
  return token !== null ? Promise.resolve(token) : refreshDesktopPrimaryBearerToken();
}

export function invalidateDesktopPrimaryBearerToken(staleToken?: string | null): void {
  if (staleToken !== undefined && (staleToken === null || cachedToken !== staleToken)) return;
  cachedToken = null;
  inFlight = null;
}

async function readFromHost(bridge: DesktopBridge) {
  const token = await bridge.getLocalEnvironmentBearerToken();
  // The native topology event can arrive before its async snapshot replaces
  // the synchronous cache. Join that read before sending a rotated credential.
  if (
    bridge.readLocalEnvironmentBootstraps &&
    typeof bridge.getLocalEnvironmentBootstraps === "function"
  ) {
    const rows = await bridge.readLocalEnvironmentBootstraps();
    const live = rows.find((row) => row.id === PRIMARY_LOCAL_ENVIRONMENT_ID);
    if (
      !live?.httpBaseUrl ||
      !live.wsBaseUrl ||
      !matchesDesktopPrimary(live.httpBaseUrl, live.wsBaseUrl)
    ) {
      throw new Error("Desktop endpoint changed.");
    }
  }
  return token;
}

export function refreshDesktopPrimaryBearerToken(
  rejectedToken?: string | null,
): Promise<string | null> {
  const bridge = currentBridge();
  if (!bridge) return Promise.resolve(null);
  if (inFlight) return inFlight;
  if (rejectedToken !== undefined && cachedToken !== null && cachedToken !== rejectedToken) {
    return Promise.resolve(cachedToken);
  }
  cachedToken = null;
  const request = readFromHost(bridge).then(
    (raw) => {
      const token = typeof raw === "string" && raw.trim().length > 0 ? raw : null;
      // A topology change may have invalidated this request while IPC was pending.
      if (inFlight === request) {
        cachedToken = token;
        inFlight = null;
      }
      return token;
    },
    (error: unknown) => {
      if (inFlight === request) inFlight = null;
      throw error;
    },
  );
  inFlight = request;
  return request;
}

export function __resetDesktopPrimaryAuthForTests(): void {
  cachedBridge = undefined;
  invalidateDesktopPrimaryBearerToken();
}
