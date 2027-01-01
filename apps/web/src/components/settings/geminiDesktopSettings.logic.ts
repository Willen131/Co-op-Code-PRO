import type { GeminiMcpAccessState, GeminiMcpHealthChecks } from "@coop-code/contracts";
import { msg } from "gt-react";

type GeminiCheckKey = keyof GeminiMcpHealthChecks;
type GeminiCheckStatus = GeminiMcpHealthChecks["listener"];
type GeminiCheckTone = "green" | "yellow" | "red";

const HEALTH_CHECK_KEYS: ReadonlyArray<GeminiCheckKey> = [
  "listener",
  "tailscale",
  "funnel",
  "https",
  "workspace",
];

const DEFAULT_LOCAL_PORT = 3774;
const ALLOWED_FUNNEL_PORTS: ReadonlySet<number> = new Set([8443, 10000]);
const ASCII_HOSTNAME = /^[A-Za-z0-9.-]+$/u;
const VALID_DNS_LABEL = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/u;

const DEFAULT_CHECK_MESSAGES: Readonly<Record<GeminiCheckStatus, string>> = {
  unchecked: msg("Status has not been checked yet. Run a check to inspect it."),
  ready: msg("Check passed and is ready."),
  disabled: msg("This component is turned off. Enable it to continue."),
  notInstalled: msg(
    "Tailscale is not installed. Install Tailscale on this computer, then check again.",
  ),
  offline: msg(
    "Tailscale is offline. Sign in to Tailscale and connect this computer to your tailnet.",
  ),
  magicDns: msg("MagicDNS is turned off. Enable MagicDNS in the Tailscale admin console."),
  https: msg(
    "HTTPS certificates are turned off. Enable HTTPS Certificates in the Tailscale admin console.",
  ),
  portInUse: msg(
    "The configured port is already in use. Choose another port or stop the conflicting service.",
  ),
  failed: msg("Health check failed. Review the configuration and check again."),
  empty: msg("No workspace is configured. Open a project or add a shared folder."),
};

const KEY_CHECK_MESSAGES: Readonly<
  Record<GeminiCheckKey, Readonly<Partial<Record<GeminiCheckStatus, string>>>>
> = {
  listener: {
    ready: msg("Local MCP listener is running on loopback."),
    disabled: msg("Local MCP listener is turned off. Enable it to accept Gemini connections."),
    unchecked: msg("Local MCP listener has not been checked yet. Run a check to verify it."),
    portInUse: msg(
      "The local MCP port is already in use. Close the conflicting process or change the port.",
    ),
    failed: msg("Local MCP listener did not respond. Restart the listener and check again."),
  },
  tailscale: {
    ready: msg("Tailscale is signed in with MagicDNS and HTTPS enabled."),
    disabled: msg("Tailscale is not enabled for Gemini access. Turn on Funnel to use Tailscale."),
    unchecked: msg("Tailscale status has not been checked yet. Run a check to inspect it."),
    failed: msg(
      "Tailscale status could not be read. Make sure Tailscale is running and check again.",
    ),
  },
  funnel: {
    ready: msg("Tailscale Funnel is forwarding HTTPS traffic to the local MCP listener."),
    disabled: msg(
      "No Funnel route was detected on this port. Funnel is optional for local access.",
    ),
    unchecked: msg("Tailscale Funnel has not been checked yet. Run a check to verify the route."),
    portInUse: msg(
      "The selected Funnel port is used by another Tailscale route. Switch ports or clear the existing route.",
    ),
    notInstalled: msg(
      "Tailscale is required for Funnel. Install Tailscale on this computer, then check again.",
    ),
    offline: msg("Tailscale is offline. Connect to your tailnet before enabling Funnel."),
    magicDns: msg("Funnel requires MagicDNS. Enable MagicDNS in the Tailscale admin console."),
    https: msg(
      "Funnel requires HTTPS certificates. Enable HTTPS Certificates in the Tailscale admin console.",
    ),
    failed: msg(
      "Tailscale Funnel could not be configured. Check Tailscale Funnel permissions and try again.",
    ),
  },
  https: {
    ready: msg("Public HTTPS endpoint responded with valid OAuth discovery metadata."),
    disabled: msg("The public HTTPS check requires a running listener and a working Funnel route."),
    unchecked: msg("Public HTTPS endpoint has not been verified yet. Run a check to probe it."),
    https: msg(
      "HTTPS certificate is not ready. Enable HTTPS Certificates in the Tailscale admin console and retry.",
    ),
    failed: msg(
      "Public HTTPS probe failed. Wait for the TLS certificate or verify Funnel and network rules.",
    ),
  },
  workspace: {
    ready: msg("At least one project or shared folder is available to Gemini."),
    empty: msg("No workspace is exposed to Gemini. Open a project or add a shared folder."),
    disabled: msg("Workspace sharing is turned off. Enable a workspace mode to expose files."),
    unchecked: msg(
      "Workspace access has not been checked yet. Run a check to verify available folders.",
    ),
    failed: msg("Workspace access could not be verified. Check that selected folders still exist."),
  },
};

function normalizeSafeTailnetDnsName(raw: string | null): string | null {
  if (raw === null || !ASCII_HOSTNAME.test(raw)) return null;
  const host = (raw.endsWith(".") ? raw.slice(0, -1) : raw).toLowerCase();
  if (!host.endsWith(".ts.net")) return null;
  const labels = host.slice(0, -".ts.net".length).split(".");
  const [device, tailnet] = labels;
  if (labels.length !== 2 || !device || !tailnet) return null;
  return VALID_DNS_LABEL.test(device) && VALID_DNS_LABEL.test(tailnet)
    ? `${device}.${tailnet}.ts.net`
    : null;
}

export function healthSummary(checks: GeminiMcpHealthChecks): { ready: number; total: number } {
  let ready = 0;
  for (const key of HEALTH_CHECK_KEYS) {
    if (checks[key] === "ready") ready += 1;
  }
  return { ready, total: HEALTH_CHECK_KEYS.length };
}

// An unchecked route is unknown. Only report what the local checks established.
export function isLocalMcpReady({ listenerEnabled, funnelEnabled, checks }: GeminiMcpAccessState) {
  return (
    listenerEnabled &&
    checks.listener === "ready" &&
    checks.workspace === "ready" &&
    !funnelEnabled &&
    (checks.funnel === "disabled" || checks.funnel === "unchecked") &&
    (checks.https === "disabled" || checks.https === "unchecked")
  );
}

export function checkTone(status: GeminiCheckStatus): GeminiCheckTone {
  switch (status) {
    case "ready":
      return "green";
    case "unchecked":
    case "disabled":
    case "empty":
      return "yellow";
    case "notInstalled":
    case "offline":
    case "magicDns":
    case "https":
    case "portInUse":
    case "failed":
      return "red";
  }
}

export function checkMessage(key: GeminiCheckKey, status: GeminiCheckStatus): string {
  return KEY_CHECK_MESSAGES[key][status] ?? DEFAULT_CHECK_MESSAGES[status];
}

export function mcpUrls(state: GeminiMcpAccessState): {
  local: string;
  publicUrl: string | null;
} {
  const localPort =
    Number.isInteger(state.localPort) && state.localPort >= 1 && state.localPort <= 65535
      ? state.localPort
      : DEFAULT_LOCAL_PORT;
  const local = `http://127.0.0.1:${localPort}/mcp`;
  if (
    !state.funnelEnabled ||
    !state.listenerEnabled ||
    state.checks.listener !== "ready" ||
    state.checks.funnel !== "ready" ||
    state.checks.https !== "ready" ||
    !ALLOWED_FUNNEL_PORTS.has(state.funnelPort)
  ) {
    return { local, publicUrl: null };
  }
  const safeDnsName = normalizeSafeTailnetDnsName(state.dnsName);
  return {
    local,
    publicUrl: safeDnsName ? `https://${safeDnsName}:${state.funnelPort}/mcp` : null,
  };
}

export function countdown(expiresAtMs: number, nowMs: number): string {
  if (!Number.isFinite(expiresAtMs) || !Number.isFinite(nowMs)) return "00:00";
  const totalSeconds = Math.max(0, Math.ceil((expiresAtMs - nowMs) / 1000));
  if (totalSeconds >= 3600) {
    const hours = Math.floor(totalSeconds / 3600);
    const minutes = Math.floor((totalSeconds % 3600) / 60);
    const seconds = totalSeconds % 60;
    return `${hours}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
  }
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

export function formatBytes(bytes: number): string {
  const safe = Number.isFinite(bytes) ? Math.max(0, bytes) : 0;
  if (Math.round(safe) < 1024) return `${Math.round(safe)} B`;
  const units = ["KB", "MB", "GB"] as const;
  let value = safe / 1024;
  let unitIndex = 0;
  while (value >= 1024 && unitIndex < units.length - 1) {
    value /= 1024;
    unitIndex += 1;
  }
  const formatted = value >= 100 ? Math.round(value).toString() : value.toFixed(1);
  const nextUnit = units[unitIndex + 1];
  if (Number(formatted) >= 1024 && nextUnit !== undefined) {
    return `${(value / 1024).toFixed(1)} ${nextUnit}`;
  }
  const unit = units[unitIndex] ?? "GB";
  return `${formatted} ${unit}`;
}

export function formatDuration(ms: number): string {
  const safe = Number.isFinite(ms) ? Math.max(0, ms) : 0;
  if (Math.round(safe) < 1000) return `${Math.round(safe)} ms`;
  const seconds = safe / 1000;
  if (Number(seconds.toFixed(1)) < 60) return `${seconds.toFixed(1)} s`;
  const totalSeconds = Math.round(seconds);
  if (totalSeconds < 3600) {
    const minutes = Math.floor(totalSeconds / 60);
    const remainder = totalSeconds % 60;
    return remainder === 0 ? `${minutes}m` : `${minutes}m ${remainder}s`;
  }
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  return minutes === 0 ? `${hours}h` : `${hours}h ${minutes}m`;
}
