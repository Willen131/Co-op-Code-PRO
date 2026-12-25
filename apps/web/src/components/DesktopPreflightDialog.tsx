import { msg, T, useGT, useMessages } from "gt-react";
import { AlertTriangleIcon, CheckIcon, CopyIcon, RefreshCwIcon, XCircleIcon } from "lucide-react";
import { useEffect, useState } from "react";

import { useCopyToClipboard } from "~/hooks/useCopyToClipboard";

import { Badge } from "./ui/badge";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "./ui/dialog";

export type PreflightScenario =
  | "Win32WebView2RuntimeMissing"
  | "LinuxChromiumMissing"
  | "LinuxSnapFlatpakSandboxRestricted"
  | "LinuxWaylandCompanionWindowNotice"
  | "CdpHandshakeBlocked";

export interface DesktopPreflightDiagnostic {
  readonly scenario: PreflightScenario;
  readonly blocking?: boolean;
  readonly detail?: string;
  readonly fixCommand?: string;
}

interface PreflightStatusEnvelope {
  readonly issues?: readonly DesktopPreflightDiagnostic[];
}

interface PreflightBridge {
  readonly onPreflightStatusChange?: (listener: (payload: unknown) => void) => () => void;
  readonly retryPreflight?: () => Promise<
    readonly DesktopPreflightDiagnostic[] | PreflightStatusEnvelope | void
  >;
}

interface ScenarioCopy {
  readonly title: string;
  readonly summary: string;
  readonly defaultCommand: string;
  readonly defaultBlocking: boolean;
}

const SCENARIO_COPY: Readonly<Record<PreflightScenario, ScenarioCopy>> = {
  Win32WebView2RuntimeMissing: {
    title: msg("WebView2 Runtime is missing"),
    summary: msg(
      "Co-op Code requires the Microsoft Edge WebView2 Runtime to render the desktop UI and embedded preview.",
    ),
    defaultCommand: "winget install --id Microsoft.EdgeWebView2Runtime --silent",
    defaultBlocking: true,
  },
  LinuxChromiumMissing: {
    title: msg("No Chromium browser found"),
    summary: msg(
      "Install Chromium, Google Chrome, or Microsoft Edge so the local preview engine can launch.",
    ),
    defaultCommand: "sudo apt install -y chromium",
    defaultBlocking: true,
  },
  LinuxSnapFlatpakSandboxRestricted: {
    title: msg("Browser sandbox blocks debugging pipes"),
    summary: msg(
      "Snap or Flatpak browser builds block anonymous IPC pipes. Install a native package or choose another binary.",
    ),
    defaultCommand: "sudo apt install -y chromium-browser",
    defaultBlocking: true,
  },
  LinuxWaylandCompanionWindowNotice: {
    title: msg("Wayland companion window mode active"),
    summary: msg(
      "Embedded subsurface placement is unavailable on this Wayland session. Previews open in a companion window.",
    ),
    defaultCommand: "echo $XDG_SESSION_TYPE",
    defaultBlocking: false,
  },
  CdpHandshakeBlocked: {
    title: msg("Preview protocol handshake blocked"),
    summary: msg(
      "Local security policy or a stale browser process blocked the zero-port DevTools pipe or COM handshake.",
    ),
    defaultCommand: "echo 'Close stuck preview processes, verify debugging policy, then retry'",
    defaultBlocking: true,
  },
};

function isPreflightDiagnostic(value: unknown): value is DesktopPreflightDiagnostic {
  return (
    typeof value === "object" &&
    value !== null &&
    "scenario" in value &&
    typeof value.scenario === "string"
  );
}

function parsePreflightPayload(payload: unknown): readonly DesktopPreflightDiagnostic[] | null {
  if (Array.isArray(payload)) {
    if (payload.length === 0) return [];
    const valid = payload.filter(isPreflightDiagnostic);
    return valid.length > 0 ? valid : null;
  }
  if (typeof payload === "object" && payload !== null && "issues" in payload) {
    const raw = (payload as { readonly issues?: unknown }).issues;
    const list = Array.isArray(raw) ? raw : [];
    return list.filter(isPreflightDiagnostic);
  }
  return null;
}

function readInitialIssues(): readonly DesktopPreflightDiagnostic[] {
  if (typeof window === "undefined") return [];
  const boot = (
    window as unknown as {
      __COOP_BOOT__?: { preflightIssues?: unknown };
    }
  ).__COOP_BOOT__;
  return Array.isArray(boot?.preflightIssues)
    ? boot.preflightIssues.filter(isPreflightDiagnostic)
    : [];
}

function getPreflightBridge(): PreflightBridge | undefined {
  if (typeof window === "undefined") return undefined;
  return window.desktopBridge as unknown as PreflightBridge | undefined;
}

function PreflightIssueCard({ issue }: { readonly issue: DesktopPreflightDiagnostic }) {
  const gt = useGT();
  const m = useMessages();
  const copy = SCENARIO_COPY[issue.scenario] ?? SCENARIO_COPY.CdpHandshakeBlocked;
  const blocking = issue.blocking ?? copy.defaultBlocking;
  const command = issue.fixCommand ?? copy.defaultCommand;
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    target: {
      target: "preflight-fix-command",
      unavailableMessage: msg("Clipboard API is unavailable while copying fix command."),
      failureMessage: msg("Failed to copy fix command to the clipboard."),
    },
  });

  return (
    <div className="space-y-3 rounded-lg border border-hairline p-4">
      <div className="flex items-start justify-between gap-3">
        <div className="flex min-w-0 items-start gap-2.5">
          {blocking ? (
            <XCircleIcon className="mt-0.5 size-4 shrink-0 text-destructive" />
          ) : (
            <AlertTriangleIcon className="mt-0.5 size-4 shrink-0 text-warning" />
          )}
          <p className="text-sm leading-5 font-medium text-text-primary">{m(copy.title)}</p>
        </div>
        <Badge variant={blocking ? "error" : "warning"}>
          {blocking ? gt("Action required") : gt("Notice")}
        </Badge>
      </div>
      <p className="text-xs leading-relaxed text-text-secondary">
        {issue.detail ?? m(copy.summary)}
      </p>
      <div className="flex items-center gap-3 rounded-md border border-hairline bg-canvas py-1.5 ps-3 pe-1.5">
        <code className="min-w-0 flex-1 overflow-x-auto whitespace-nowrap font-mono text-xs leading-5 text-text-primary">
          {command}
        </code>
        <Button size="xs" variant="outline" onClick={() => copyToClipboard(command)}>
          {isCopied ? <CheckIcon /> : <CopyIcon />}
          {isCopied ? gt("Copied") : gt("Copy command")}
        </Button>
      </div>
    </div>
  );
}

export function DesktopPreflightDialog() {
  const gt = useGT();
  const [issues, setIssues] = useState<readonly DesktopPreflightDiagnostic[]>(readInitialIssues);
  const [dismissed, setDismissed] = useState(false);
  const [retrying, setRetrying] = useState(false);

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- subscribe to desktop preflight diagnostics from host bridge
  useEffect(() => {
    const bridge = getPreflightBridge();
    if (!bridge?.onPreflightStatusChange) return;
    const stop = bridge.onPreflightStatusChange((payload) => {
      const next = parsePreflightPayload(payload);
      if (next === null) return;
      setIssues(next);
      if (next.length > 0) setDismissed(false);
    });
    return () => {
      if (typeof stop === "function") stop();
    };
  }, []);

  if (dismissed || issues.length === 0) return null;

  const hasBlocking = issues.some(
    (issue) =>
      issue.blocking ??
      (SCENARIO_COPY[issue.scenario] ?? SCENARIO_COPY.CdpHandshakeBlocked).defaultBlocking,
  );

  const handleRetry = async () => {
    const bridge = getPreflightBridge();
    if (!bridge?.retryPreflight || retrying) return;
    setRetrying(true);
    try {
      const next = parsePreflightPayload(await bridge.retryPreflight());
      if (next !== null) {
        setIssues(next);
        if (next.length === 0) setDismissed(false);
      }
    } catch (error) {
      setRetrying(false);
      throw error;
    }
    setRetrying(false);
  };

  return (
    <Dialog open onOpenChange={(open) => !open && setDismissed(true)}>
      <DialogPopup showCloseButton={false}>
        <DialogHeader>
          <DialogTitle>
            {hasBlocking ? (
              <T>Desktop environment check needs attention</T>
            ) : (
              <T>Desktop environment notice</T>
            )}
          </DialogTitle>
          <DialogDescription>
            <T>
              Co-op Code ran a fast pre-flight check for the embedded preview engine. Review the
              guidance below, then retry or dismiss.
            </T>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel scrollFade={false}>
          <div className="space-y-3">
            {issues.map((issue) => (
              <PreflightIssueCard key={issue.scenario} issue={issue} />
            ))}
          </div>
        </DialogPanel>
        <DialogFooter>
          <Button variant="outline" onClick={() => setDismissed(true)}>
            <T>Dismiss</T>
          </Button>
          <Button disabled={retrying} variant="cta" onClick={() => void handleRetry()}>
            <RefreshCwIcon />
            {retrying ? gt("Retrying...") : gt("Retry")}
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}
