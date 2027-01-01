import type { EnvironmentId } from "@coop-code/contracts";
import { isLoopbackHost, normalizePreviewUrl } from "@coop-code/shared/preview";
import { isLocalLoopbackHost, isPrivateNetworkHost } from "@coop-code/shared/hostClassification";

import type { ConnectionTarget } from "@coop-code/client-runtime/connection";

import { isDesktopLocalConnectionTarget } from "~/connection/desktopLocal";
import { isElectron } from "~/env";
import { readPreparedConnection } from "~/state/session";

export { normalizeHostname, isLocalLoopbackHost } from "@coop-code/shared/hostClassification";

const resolveEnvironmentPortTarget = (sourceUrl: URL, environmentUrl: URL): string => {
  if (!isPrivateNetworkHost(environmentUrl.hostname)) {
    throw new Error(
      "This environment port needs the planned authenticated preview gateway; its server address is not directly private-network reachable.",
    );
  }
  // Preserve the discovered port, protocol, query and fragment. The environment
  // hostname already includes any IPv6 brackets required by the URL setter.
  const resolved = new URL(sourceUrl);
  resolved.hostname = isLocalLoopbackHost(environmentUrl.hostname)
    ? "localhost"
    : environmentUrl.hostname;
  return resolved.toString();
};

// Loopback servers on the desktop's own primary and WSL backends answer on this machine's localhost.
const reachesEnvironmentLoopback = (target: ConnectionTarget): boolean =>
  isElectron &&
  (target._tag === "PrimaryConnectionTarget" || isDesktopLocalConnectionTarget(target));

/** Desktop carries every other environment's loopback traffic through the preview tunnel. */
export const tunnelsEnvironmentLoopback = (target: ConnectionTarget | undefined): boolean =>
  isElectron && !(target !== undefined && reachesEnvironmentLoopback(target));

const resolveLoopbackUrl = (
  environmentId: EnvironmentId,
  rawUrl: string,
  tunnelled: boolean,
): string => {
  try {
    const normalizedUrl = normalizePreviewUrl(rawUrl);
    const parsed = new URL(normalizedUrl);
    if (tunnelled || !isLoopbackHost(parsed.hostname)) return normalizedUrl;
    const connection = readPreparedConnection(environmentId);
    if (!connection) return rawUrl;
    if (connection.target && reachesEnvironmentLoopback(connection.target)) return normalizedUrl;
    return resolveEnvironmentPortTarget(parsed, new URL(connection.httpBaseUrl));
  } catch {
    return rawUrl;
  }
};

/** The URL an in-app tab loads. A desktop webview keeps localhost; its partition reaches the environment. */
export const resolveDiscoveredServerUrl = (environmentId: EnvironmentId, rawUrl: string): string =>
  resolveLoopbackUrl(environmentId, rawUrl, isElectron);

/** The URL for the system browser, which has no tunnel and needs an address it can reach itself. */
export const resolveExternalServerUrl = (environmentId: EnvironmentId, rawUrl: string): string =>
  resolveLoopbackUrl(environmentId, rawUrl, false);
