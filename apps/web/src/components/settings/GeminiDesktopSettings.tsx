import {
  type GeminiMcpAccessCommand,
  type GeminiMcpAccessLevel,
  type GeminiMcpAccessState,
  type GeminiMcpHealthChecks,
} from "@coop-code/contracts";
import { T, useGT, useMessages } from "gt-react";
import { CopyIcon, ExternalLinkIcon, EyeIcon, EyeOffIcon, FolderPlusIcon } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { useDeadlinePassed } from "../../hooks/useDeadline";
import { useNowSecond } from "../../hooks/useNowSecond";
import { cn } from "../../lib/utils";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import { toastManager } from "../ui/toast";
import { GeminiToolCallLogCard } from "./GeminiToolCallLogCard";
import {
  checkMessage,
  checkTone,
  countdown,
  healthSummary,
  isLocalMcpReady,
  mcpUrls,
} from "./geminiDesktopSettings.logic";
import { SettingsPageContainer, SettingsRow, SettingsSection } from "./settingsLayout";

const GEMINI_CONNECTORS_URL = "https://gemini.google.com/customize/connectors";
type HealthCheckKey = keyof GeminiMcpHealthChecks;
type HealthCheckStatus = GeminiMcpHealthChecks["listener"];
type HealthCheckTone = ReturnType<typeof checkTone> | "neutral";
type FunnelPort = GeminiMcpAccessState["funnelPort"];
type WorkspaceMode = GeminiMcpAccessState["workspaceMode"];

const HEALTH_CHECK_KEYS: readonly HealthCheckKey[] = [
  "listener",
  "tailscale",
  "funnel",
  "https",
  "workspace",
];
const FUNNEL_PORTS: readonly FunnelPort[] = [8443, 10000];
const WORKSPACE_MODES: readonly WorkspaceMode[] = ["projects", "folders"];
const ACCESS_LEVELS: readonly GeminiMcpAccessLevel[] = [
  "read-only",
  "approval-required",
  "auto-accept-edits",
  "auto",
  "full-access",
];
const TONE_DOT_CLASS: Readonly<Record<HealthCheckTone, string>> = {
  green: "bg-emerald-accent",
  yellow: "bg-warning",
  red: "bg-destructive",
  neutral: "bg-muted-foreground",
};
const TONE_BADGE_VARIANT: Readonly<
  Record<HealthCheckTone, "success" | "warning" | "error" | "secondary">
> = {
  green: "success",
  yellow: "warning",
  red: "error",
  neutral: "secondary",
};

function isAccessLevel(value: string): value is GeminiMcpAccessLevel {
  return (ACCESS_LEVELS as readonly string[]).includes(value);
}

function maskPairingCode(code: string): string {
  return "•".repeat(Math.max(8, Math.min(24, code.length)));
}

function GeminiPairingCode({
  pairing,
  levelLabel,
}: {
  readonly pairing: NonNullable<GeminiMcpAccessState["pairing"]>;
  readonly levelLabel: string;
}) {
  const gt = useGT();
  const expired = useDeadlinePassed(pairing.expiresAtMs);
  const nowMs = useNowSecond(!expired);
  const [revealed, setRevealed] = useState(false);
  const [copied, setCopied] = useState(false);
  const remaining = countdown(pairing.expiresAtMs, nowMs);

  if (expired) {
    return (
      <p className="mx-3 mb-3 rounded-xl bg-subcard px-4 py-3 text-sm text-muted-foreground sm:mx-4">
        <T>Pairing code expired.</T>
      </p>
    );
  }

  return (
    <div className="mx-3 mb-3 grid gap-3 rounded-xl bg-subcard p-4 sm:mx-4">
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
        <code
          aria-label={revealed ? gt("Pairing code") : gt("Hidden pairing code")}
          className="min-w-0 font-mono text-sm font-medium text-text-primary wrap-anywhere select-all"
        >
          {revealed ? pairing.code : maskPairingCode(pairing.code)}
        </code>
        <Badge size="sm" variant={pairing.level === "full-access" ? "warning" : "secondary"}>
          {levelLabel}
        </Badge>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <Button
          size="sm-pill"
          variant="outline"
          aria-pressed={revealed}
          onClick={() => setRevealed((current) => !current)}
        >
          {revealed ? <EyeOffIcon aria-hidden /> : <EyeIcon aria-hidden />}
          {revealed ? gt("Hide code") : gt("Show code")}
        </Button>
        <Button
          size="sm-pill"
          variant="outline"
          onClick={() =>
            void navigator.clipboard.writeText(pairing.code).then(
              () => setCopied(true),
              () =>
                toastManager.add({ type: "error", title: gt("Could not copy the pairing code.") }),
            )
          }
        >
          <CopyIcon aria-hidden />
          {copied ? gt("Copied") : gt("Copy pairing code")}
        </Button>
        <span className="text-sm tabular-nums text-muted-foreground">
          {gt("Expires in {time}", { time: remaining })}
        </span>
      </div>
      <p className="text-xs text-muted-foreground">
        <T>Keep this code private. It can be redeemed once on the OAuth approval screen.</T>
      </p>
    </div>
  );
}

function GeminiHealthRadar({
  checks,
  localReady,
}: {
  readonly checks: GeminiMcpHealthChecks;
  readonly localReady: boolean;
}) {
  const gt = useGT();
  const m = useMessages();
  const labels: Readonly<Record<HealthCheckKey, string>> = {
    listener: gt("Local MCP listener"),
    tailscale: gt("Tailscale"),
    funnel: gt("Tailscale Funnel"),
    https: gt("Public HTTPS"),
    workspace: gt("Workspace access"),
  };
  const statusLabels: Readonly<Record<HealthCheckStatus, string>> = {
    unchecked: gt("Unchecked"),
    ready: gt("Ready"),
    disabled: gt("Off"),
    notInstalled: gt("Not installed"),
    offline: gt("Offline"),
    magicDns: gt("MagicDNS"),
    https: gt("HTTPS"),
    portInUse: gt("Port in use"),
    failed: gt("Failed"),
    empty: gt("Empty"),
  };

  return (
    <ul
      role="list"
      aria-label={gt("Gemini connection health checks")}
      className="mx-3 mb-3 divide-y divide-hairline rounded-xl bg-subcard sm:mx-4"
    >
      {HEALTH_CHECK_KEYS.map((key) => {
        const status = checks[key];
        const tone =
          localReady && key !== "listener" && key !== "workspace" && status !== "ready"
            ? "neutral"
            : checkTone(status);
        return (
          <li key={key} className="min-w-0 space-y-1 px-3.5 py-2.5">
            <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
              <span className="inline-flex min-w-0 items-center gap-2 text-sm font-medium text-text-primary">
                <span
                  className={cn("size-2 shrink-0 rounded-full", TONE_DOT_CLASS[tone])}
                  aria-hidden
                />
                <span>{labels[key]}</span>
              </span>
              <Badge size="sm" variant={TONE_BADGE_VARIANT[tone]}>
                {statusLabels[status]}
              </Badge>
            </div>
            <p className="text-xs leading-normal text-text-muted">{m(checkMessage(key, status))}</p>
          </li>
        );
      })}
    </ul>
  );
}

function DesktopGeminiSettings({
  command,
}: {
  readonly command: (input: GeminiMcpAccessCommand) => Promise<GeminiMcpAccessState>;
}) {
  const gt = useGT();
  const [state, setState] = useState<GeminiMcpAccessState>();
  const [pairing, setPairing] = useState<GeminiMcpAccessState["pairing"]>();
  const [level, setLevel] = useState<GeminiMcpAccessLevel>("approval-required");
  const [draftPort, setDraftPort] = useState<FunnelPort | null>(null);
  const [copiedValue, setCopiedValue] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const mountedRef = useRef(true);
  const inFlightRef = useRef(false);
  const requestSeqRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    const seq = ++requestSeqRef.current;
    void command({ target: "geminiMcp", action: "status" }).then(
      (result) => {
        if (!mountedRef.current || seq !== requestSeqRef.current) return;
        setState(result);
        setFailed(false);
        if (result.pairing) setPairing(result.pairing);
        if (result.checks.tailscale === "unchecked" && !inFlightRef.current) {
          void command({ target: "geminiMcp", action: "detect" }).then(
            (diagnosed) => {
              if (mountedRef.current && seq === requestSeqRef.current) setState(diagnosed);
            },
            () => {
              if (mountedRef.current && seq === requestSeqRef.current) setFailed(true);
            },
          );
        }
      },
      () => {
        if (!mountedRef.current || seq !== requestSeqRef.current) return;
        setFailed(true);
      },
    );
    return () => {
      mountedRef.current = false;
    };
  }, [command]);

  async function run(input: GeminiMcpAccessCommand) {
    if (inFlightRef.current) return;
    inFlightRef.current = true;
    const seq = ++requestSeqRef.current;
    setBusy(true);
    setFailed(false);
    const result = await command(input).catch(() => null);
    const shouldRefresh =
      input.action === "setListener" ||
      input.action === "setFunnel" ||
      // A grant may already be gone when shutting down its direct sessions fails.
      input.action === "revokeClient" ||
      input.action === "autoConfigure";
    const snapshot =
      !result && shouldRefresh
        ? await command({ target: "geminiMcp", action: "status" }).catch(() => null)
        : result;
    inFlightRef.current = false;
    if (!mountedRef.current) return;
    setBusy(false);
    if (seq !== requestSeqRef.current) return;
    setFailed(!result);
    if (!snapshot) return;
    setState(snapshot);
    if (snapshot.funnelEnabled || snapshot.funnelPort === draftPort) setDraftPort(null);
    if (
      snapshot.pairing ||
      !snapshot.listenerEnabled ||
      input.action === "revokeAll" ||
      input.action === "pair"
    ) {
      setPairing(snapshot.pairing);
    }
  }

  async function addFolder() {
    if (inFlightRef.current) return;
    const pickFolder = window.desktopBridge?.pickFolder;
    if (!pickFolder) return;
    inFlightRef.current = true;
    setBusy(true);
    setFailed(false);
    let path: string | null = null;
    try {
      path = await pickFolder();
    } catch {
      if (mountedRef.current) setFailed(true);
    }
    inFlightRef.current = false;
    if (mountedRef.current) setBusy(false);
    if (!path || !mountedRef.current) return;
    await run({ target: "geminiMcp", action: "addFolder", path });
  }

  function copyText(value: string, failureMessage: string) {
    void navigator.clipboard.writeText(value).then(
      () => {
        if (mountedRef.current) setCopiedValue(value);
      },
      () => toastManager.add({ type: "error", title: failureMessage }),
    );
  }

  async function openGeminiConnectors() {
    const failureMessage = gt("Could not open Gemini connectors.");
    const openExternal = window.desktopBridge?.openExternal;
    if (openExternal) {
      try {
        const opened = await openExternal(GEMINI_CONNECTORS_URL);
        if (!opened) toastManager.add({ type: "error", title: failureMessage });
      } catch {
        toastManager.add({ type: "error", title: failureMessage });
      }
      return;
    }
    const opened = window.open(GEMINI_CONNECTORS_URL, "_blank", "noopener,noreferrer");
    if (!opened) toastManager.add({ type: "error", title: failureMessage });
  }

  const workspaceModes: Readonly<Record<WorkspaceMode, string>> = {
    projects: gt("Registered projects"),
    folders: gt("Projects and selected folders"),
  };
  const levelLabels: Readonly<Record<GeminiMcpAccessLevel, string>> = {
    "read-only": gt("Read-only"),
    "approval-required": gt("Supervised (approval required)"),
    "auto-accept-edits": gt("Auto-accept edits"),
    auto: gt("Auto"),
    "full-access": gt("Full access"),
  };
  const commandWarning = gt(
    "Allows commands without approval. Agents may access files outside the selected workspace.",
  );
  const levelDescriptions: Readonly<Record<GeminiMcpAccessLevel, string>> = {
    "read-only": gt("Inspect authorized workspaces and threads without making changes."),
    "approval-required": gt("Agents ask for approval before running edits or shell commands."),
    "auto-accept-edits": gt("Allows file edits automatically while asking before shell commands."),
    auto: [
      gt("Allows agents to run routine workspace actions without prompting."),
      commandWarning,
    ].join(" "),
    "full-access": commandWarning,
  };

  const selectedPort: FunnelPort = state?.funnelEnabled
    ? state.funnelPort
    : (draftPort ?? state?.funnelPort ?? 8443);
  const summary = state
    ? healthSummary(state.checks)
    : { ready: 0, total: HEALTH_CHECK_KEYS.length };
  const localReady = !!state && isLocalMcpReady(state);
  const summaryTone: HealthCheckTone = !state
    ? failed
      ? "red"
      : "yellow"
    : localReady || summary.ready === summary.total
      ? "green"
      : HEALTH_CHECK_KEYS.some((key) => checkTone(state.checks[key]) === "red")
        ? "red"
        : "yellow";
  const urls = state ? mcpUrls(state) : null;

  return (
    <>
      <SettingsSection title={gt("Gemini desktop connection")} id="gemini-desktop">
        <SettingsRow
          title={
            <span className="inline-flex items-center gap-2">
              <span
                className={cn("size-2 shrink-0 rounded-full", TONE_DOT_CLASS[summaryTone])}
                aria-hidden
              />
              <span>
                {localReady
                  ? gt("Local MCP is ready")
                  : state
                    ? gt("{ready} of {total} checks ready", {
                        ready: summary.ready,
                        total: summary.total,
                      })
                    : failed
                      ? gt("Could not load Gemini desktop connection status.")
                      : gt("Loading Gemini desktop connection status…")}
              </span>
            </span>
          }
          description={gt(
            "Auto-configuration publishes this MCP endpoint on the internet through Tailscale Funnel. Mobile access on port 443 stays private.",
          )}
          control={
            <div className="flex flex-wrap items-center gap-2">
              <Button
                size="sm-pill"
                disabled={busy || !state}
                onClick={() =>
                  void run({ target: "geminiMcp", action: "autoConfigure", port: selectedPort })
                }
              >
                <T>Auto-configure & check</T>
              </Button>
              <Button
                size="sm-pill"
                variant="outline"
                disabled={busy}
                onClick={() => void run({ target: "geminiMcp", action: "detect" })}
              >
                <T>Check again</T>
              </Button>
            </div>
          }
        />
        {state && <GeminiHealthRadar checks={state.checks} localReady={localReady} />}
      </SettingsSection>
      {state && urls && (
        <SettingsSection title={gt("Connection endpoints")}>
          <SettingsRow
            title={gt("Public Gemini MCP URL")}
            description={
              urls.publicUrl ? (
                <code className="font-mono text-xs text-text-primary wrap-anywhere">
                  {urls.publicUrl}
                </code>
              ) : (
                gt("Check the listener, Funnel route and HTTPS before copying the public MCP URL.")
              )
            }
            control={
              <Button
                size="sm-pill"
                variant="outline"
                disabled={!urls.publicUrl}
                onClick={() => {
                  if (urls.publicUrl) {
                    copyText(urls.publicUrl, gt("Could not copy the public MCP URL."));
                  }
                }}
              >
                <CopyIcon aria-hidden />
                {copiedValue === urls.publicUrl && urls.publicUrl
                  ? gt("Copied")
                  : gt("Copy MCP URL")}
              </Button>
            }
          />
          <SettingsRow
            title={gt("Local MCP URL")}
            description={
              <code className="font-mono text-xs text-text-primary wrap-anywhere">
                {urls.local}
              </code>
            }
            control={
              <Button
                size="sm-pill"
                variant="outline"
                onClick={() => copyText(urls.local, gt("Could not copy the local MCP URL."))}
              >
                <CopyIcon aria-hidden />
                {copiedValue === urls.local ? gt("Copied") : gt("Copy local URL")}
              </Button>
            }
          />
          <SettingsRow
            title={gt("Gemini custom connectors")}
            description={gt("Paste the public MCP URL when adding a custom connector in Gemini.")}
            control={
              <Button size="sm-pill" variant="outline" onClick={() => void openGeminiConnectors()}>
                <ExternalLinkIcon aria-hidden />
                <T>Open Gemini connector settings</T>
              </Button>
            }
          />
        </SettingsSection>
      )}
      <SettingsSection title={gt("Listener and public access")}>
        <SettingsRow
          title={gt("Enable local MCP listener")}
          description={gt("Listen on 127.0.0.1:{port} for local Gemini MCP requests.", {
            port: state?.localPort ?? 3774,
          })}
          control={
            <Switch
              checked={state?.listenerEnabled ?? false}
              disabled={busy || !state}
              aria-label={gt("Enable local MCP listener")}
              onCheckedChange={(enabled) =>
                void run({ target: "geminiMcp", action: "setListener", enabled })
              }
            />
          }
        />
        <SettingsRow
          title={gt("Enable Tailscale Funnel")}
          description={gt("Publish the MCP listener over public HTTPS on port {port}.", {
            port: selectedPort,
          })}
          control={
            <Switch
              checked={state?.funnelEnabled ?? false}
              disabled={busy || !state || (!state.listenerEnabled && !state.funnelEnabled)}
              aria-label={gt("Enable Tailscale Funnel")}
              onCheckedChange={(enabled) => {
                if (!state) return;
                void run({
                  target: "geminiMcp",
                  action: "setFunnel",
                  enabled,
                  port: enabled ? selectedPort : state.funnelPort,
                });
              }}
            />
          }
        />
        <SettingsRow
          title={gt("Funnel HTTPS port")}
          description={gt("Keep port 443 free for private Tailscale mobile access.")}
          control={
            <Select
              value={String(selectedPort)}
              disabled={busy || !state}
              onValueChange={(value) => {
                if (value !== "8443" && value !== "10000") return;
                const port: FunnelPort = value === "10000" ? 10000 : 8443;
                if (state?.funnelEnabled) {
                  void run({ target: "geminiMcp", action: "setFunnel", enabled: true, port });
                } else {
                  setDraftPort(port);
                }
              }}
            >
              <SelectTrigger aria-label={gt("Funnel HTTPS port")} size="sm">
                <SelectValue>{String(selectedPort)}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {FUNNEL_PORTS.map((port) => (
                  <SelectItem key={port} value={String(port)}>
                    {String(port)}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
          }
        />
        <SettingsRow
          title={gt("Turn off Tailscale Funnel when quitting")}
          description={gt("Automatically closes this app’s Funnel route when Co-op Code exits.")}
          control={
            <Switch
              checked={state?.autoCloseFunnel ?? true}
              disabled={busy || !state}
              aria-label={gt("Turn off Tailscale Funnel when quitting")}
              onCheckedChange={(enabled) =>
                void run({ target: "geminiMcp", action: "setAutoClose", enabled })
              }
            />
          }
        />
        {failed && (
          <p
            role="alert"
            className="mx-3 my-2 rounded-xl bg-error-surface px-3.5 py-2.5 text-sm text-destructive sm:mx-4"
          >
            <T>Gemini desktop connection could not complete this request.</T>
          </p>
        )}
        {failed && !state && (
          <div className="px-4 py-3">
            <Button
              size="sm-pill"
              variant="outline"
              disabled={busy}
              onClick={() => void run({ target: "geminiMcp", action: "status" })}
            >
              <T>Retry</T>
            </Button>
          </div>
        )}
      </SettingsSection>
      {state && (
        <SettingsSection title={gt("Workspace access")}>
          <SettingsRow
            title={gt("Authorized workspaces")}
            description={
              state.workspaceMode === "folders"
                ? gt("Gemini can access registered projects and the folders listed below.")
                : gt("Gemini can only access projects registered in Co-op Code.")
            }
            control={
              <Select
                value={state.workspaceMode}
                disabled={busy}
                onValueChange={(mode) => {
                  if (mode === "projects" || mode === "folders") {
                    void run({ target: "geminiMcp", action: "setWorkspaceMode", mode });
                  }
                }}
              >
                <SelectTrigger aria-label={gt("Authorized workspaces")} size="sm">
                  <SelectValue>{workspaceModes[state.workspaceMode]}</SelectValue>
                </SelectTrigger>
                <SelectPopup>
                  {WORKSPACE_MODES.map((mode) => (
                    <SelectItem key={mode} value={mode}>
                      {workspaceModes[mode]}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            }
          />
          {state.workspaceMode === "folders" && (
            <>
              {state.folders.length === 0 ? (
                <p className="px-4 py-3 text-sm text-muted-foreground">
                  <T>No additional folders selected.</T>
                </p>
              ) : (
                state.folders.map((path) => (
                  <SettingsRow
                    key={path}
                    title={<span className="wrap-anywhere">{path}</span>}
                    control={
                      <Button
                        disabled={busy}
                        size="sm-pill"
                        variant="outline"
                        onClick={() =>
                          void run({ target: "geminiMcp", action: "removeFolder", path })
                        }
                      >
                        {gt("Remove")}
                      </Button>
                    }
                  />
                ))
              )}
              <div className="px-4 py-3">
                <Button
                  size="sm-pill"
                  variant="outline"
                  disabled={busy}
                  onClick={() => void addFolder()}
                >
                  <FolderPlusIcon aria-hidden />
                  {gt("Add folder")}
                </Button>
              </div>
            </>
          )}
        </SettingsSection>
      )}
      <SettingsSection title={gt("Gemini pairing")} id="gemini-pairing">
        <SettingsRow
          title={gt("Pairing permission level")}
          description={levelDescriptions[level]}
          control={
            <Select
              value={level}
              disabled={busy || !state}
              onValueChange={(next) => {
                if (next && isAccessLevel(next)) setLevel(next);
              }}
            >
              <SelectTrigger aria-label={gt("Pairing permission level")} size="sm">
                <SelectValue>{levelLabels[level]}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {ACCESS_LEVELS.map((option) => (
                  <SelectItem key={option} value={option}>
                    {levelLabels[option]}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
          }
        />
        <SettingsRow
          title={gt("One-time pairing code")}
          description={
            state && !state.listenerEnabled
              ? gt("Enable the local MCP listener before generating a pairing code.")
              : gt(
                  "Choose the same permission level on the Gemini authorization page and enter this code within 10 minutes.",
                )
          }
          control={
            <Button
              size="sm-pill"
              disabled={busy || !state || !state.listenerEnabled}
              onClick={() => void run({ target: "geminiMcp", action: "pair", level })}
            >
              <T>Generate pairing code</T>
            </Button>
          }
        />
        {pairing && (
          <GeminiPairingCode
            key={pairing.code}
            pairing={pairing}
            levelLabel={levelLabels[pairing.level]}
          />
        )}
      </SettingsSection>
      {state && (
        <SettingsSection
          title={gt("Authorized clients")}
          headerAction={
            <Button
              size="sm-pill"
              variant="outline"
              disabled={busy}
              onClick={() => void run({ target: "geminiMcp", action: "status" })}
            >
              <T>Refresh</T>
            </Button>
          }
        >
          {state.clients.length === 0 ? (
            <p className="px-4 py-3 text-sm text-muted-foreground">
              <T>No authorized Gemini clients.</T>
            </p>
          ) : (
            state.clients.map((client) => (
              <SettingsRow
                key={client.id}
                title={<span className="wrap-anywhere">{client.name}</span>}
                control={
                  <Button
                    size="sm-pill"
                    variant="destructive-outline"
                    disabled={busy}
                    aria-label={gt("Revoke {client}", { client: client.name })}
                    onClick={() =>
                      void run({ target: "geminiMcp", action: "revokeClient", clientId: client.id })
                    }
                  >
                    <T>Revoke</T>
                  </Button>
                }
                description={
                  <span className="flex flex-wrap items-center gap-2">
                    <Badge
                      size="sm"
                      variant={client.level === "full-access" ? "warning" : "secondary"}
                    >
                      {levelLabels[client.level]}
                    </Badge>
                    <span>
                      {gt("Expires {time}", {
                        time: new Date(client.expiresAtMs).toLocaleString(),
                      })}
                    </span>
                  </span>
                }
              />
            ))
          )}
          <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
            <p className="min-w-0 flex-1 text-xs text-muted-foreground">
              <T>
                Revoking all access invalidates Gemini grants, unused desktop pairing codes and the
                current static token. Phone sessions stay connected.
              </T>
            </p>
            <Button
              size="sm-pill"
              variant="destructive-outline"
              disabled={busy}
              onClick={() => void run({ target: "geminiMcp", action: "revokeAll" })}
            >
              <T>Revoke all access</T>
            </Button>
          </div>
        </SettingsSection>
      )}
      <GeminiToolCallLogCard
        logs={state?.logs ?? []}
        busy={busy || !state}
        onRefresh={() => void run({ target: "geminiMcp", action: "status" })}
        onClear={() => void run({ target: "geminiMcp", action: "clearLogs" })}
      />
    </>
  );
}

export function GeminiDesktopSettingsPage() {
  const command = window.desktopBridge?.manageMobileAccess;
  return (
    <SettingsPageContainer>
      {command ? (
        <DesktopGeminiSettings command={command} />
      ) : (
        <p className="rounded-xl bg-subcard px-4 py-3 text-sm text-muted-foreground">
          <T>Manage Gemini desktop connection on the computer running Co-op Code.</T>
        </p>
      )}
    </SettingsPageContainer>
  );
}
