import { MobileSharedFiles } from "./MobileSharedFiles";
import { readMobileAccessOrigin } from "../../environments/primary/target";
import { useDeadlinePassed } from "../../hooks/useDeadline";
import { useNowSecond } from "../../hooks/useNowSecond";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import {
  type MobileAccessCommand,
  type MobileAccessState,
  type MobileFileMode,
} from "@coop-code/contracts";
import { QrCode } from "@coop-code/shared/qrCode";
import { T, useGT } from "gt-react";
import { useEffect, useState } from "react";
import { Button } from "../ui/button";
import { Switch } from "../ui/switch";
import { toastManager } from "../ui/toast";
import { SettingsPageContainer, SettingsRow, SettingsSection } from "./settingsLayout";

function PairingCountdown({ expiresAt }: { expiresAt: number }) {
  const gt = useGT();
  const seconds = Math.max(0, Math.ceil((expiresAt - useNowSecond()) / 1000));
  return (
    <span className="text-sm tabular-nums text-muted-foreground">
      {gt("Expires in {time}", {
        time: `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`,
      })}
    </span>
  );
}

function PairingCode({ pairing }: { readonly pairing: NonNullable<MobileAccessState["pairing"]> }) {
  const gt = useGT();
  const expired = useDeadlinePassed(pairing.expiresAt);
  const [copied, setCopied] = useState(false);
  const draw = (canvas: HTMLCanvasElement | null) => {
    if (!canvas) return;
    const qr = QrCode.encodeText(pairing.url, QrCode.Ecc.MEDIUM);
    const scale = 4;
    const margin = 4;
    canvas.width = canvas.height = (qr.size + 2 * margin) * scale;
    const context = canvas.getContext("2d");
    if (!context) return;
    context.fillStyle = "#fff";
    context.fillRect(0, 0, canvas.width, canvas.height);
    context.fillStyle = "#000";
    for (let y = 0; y < qr.size; y++) {
      for (let x = 0; x < qr.size; x++) {
        if (qr.getModule(x, y))
          context.fillRect((x + margin) * scale, (y + margin) * scale, scale, scale);
      }
    }
  };
  if (expired)
    return (
      <p className="mx-3 mb-3 rounded-xl bg-subcard px-4 py-3 text-sm text-muted-foreground sm:mx-4">
        <T>Pairing code expired.</T>
      </p>
    );
  return (
    <div className="mx-3 mb-3 grid justify-items-start gap-3 rounded-xl bg-subcard p-4 sm:mx-4">
      <canvas
        aria-label={gt("Phone pairing QR code")}
        role="img"
        className="max-w-full rounded-lg border border-hairline bg-card p-1.5 [image-rendering:pixelated]"
        ref={draw}
      />
      <div className="flex flex-wrap items-center gap-2.5">
        <Button
          size="sm-pill"
          variant="outline"
          onClick={() =>
            void navigator.clipboard.writeText(pairing.url).then(
              () => setCopied(true),
              () =>
                toastManager.add({ type: "error", title: gt("Could not copy the pairing link.") }),
            )
          }
        >
          {copied ? gt("Copied") : gt("Copy link")}
        </Button>
        <PairingCountdown expiresAt={pairing.expiresAt} />
      </div>
      <p className="text-sm text-muted-foreground">
        <T>After pairing, add the page to your phone’s home screen for quick access.</T>
      </p>
    </div>
  );
}

function DesktopMobileAccessSettings({
  command,
}: {
  readonly command: (input: MobileAccessCommand) => Promise<MobileAccessState>;
}) {
  const gt = useGT();
  const [state, setState] = useState<MobileAccessState>();
  const [detection, setDetection] = useState<MobileAccessState["status"]>("unchecked");
  const [pairing, setPairing] = useState<MobileAccessState["pairing"]>();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let active = true;
    void command({ action: "status" }).then(
      (result) => {
        if (active) setState(result);
      },
      () => {
        if (active) setFailed(true);
      },
    );
    return () => {
      active = false;
    };
  }, [command]);

  async function run(input: MobileAccessCommand) {
    if (busy) return;
    setBusy(true);
    setFailed(false);
    try {
      const result = await command(input);
      setState(result);
      if (result.status !== "unchecked") setDetection(result.status);
      if (
        result.pairing ||
        !result.enabled ||
        input.action === "revokeAll" ||
        input.action === "pair"
      ) {
        setPairing(result.pairing);
      }
    } catch {
      setFailed(true);
    }
    setBusy(false);
  }

  const modes = {
    project: gt("Registered projects"),
    folders: gt("Projects and selected folders"),
    global: gt("All local drives"),
  };
  const status = state?.status === "unsupported" ? "unsupported" : detection;
  const statusText = {
    unchecked: gt("Check this computer’s Tailscale status."),
    unsupported: gt(
      "Mobile Access requires the native desktop backend and permission to connect from other devices.",
    ),
    notInstalled: gt("Install Tailscale on this computer, then check again."),
    offline: gt("Sign in to Tailscale and connect this computer to your tailnet."),
    magicDns: gt("Enable MagicDNS in the Tailscale admin console."),
    https: gt("Enable HTTPS Certificates in the Tailscale admin console."),
    identity: gt("Sign in to Tailscale on this computer with a user account."),
    available: gt("Tailscale is online and HTTPS is ready."),
    portInUse: gt("Another Tailscale route is using port 443."),
    publicPort: gt("Tailscale port 443 is configured for public access."),
    checkFailed: gt("Tailscale status could not be read."),
  }[status];
  const error =
    state?.problem === "cleanupFailed"
      ? gt("Access is blocked. Tailscale route removal could not be confirmed.")
      : state?.problem === "serveFailed"
        ? gt("Tailscale could not start the private HTTPS route.")
        : failed || state?.problem
          ? gt("Mobile Access could not complete this request.")
          : null;

  const statusDotClass =
    status === "available"
      ? "bg-emerald-accent"
      : status === "portInUse" || status === "publicPort" || status === "checkFailed"
        ? "bg-warning"
        : "bg-text-faint";

  return (
    <>
      <SettingsSection title={gt("Tailscale status")} id="mobile-access">
        <SettingsRow
          title={
            <span className="inline-flex items-center gap-2">
              <span className={`size-2 shrink-0 rounded-full ${statusDotClass}`} aria-hidden />
              <span>{statusText}</span>
            </span>
          }
          description={state?.origin && <span className="wrap-anywhere">{state.origin}</span>}
          control={
            <Button
              size="sm-pill"
              variant="outline"
              disabled={busy}
              onClick={() => void run({ action: "detect" })}
            >
              <T>Check again</T>
            </Button>
          }
        />
        <SettingsRow
          title={gt("Enable Tailscale mobile access")}
          description={gt(
            "Phone access is limited to paired devices signed in to your Tailscale account.",
          )}
          control={
            <Switch
              checked={state?.enabled ?? false}
              disabled={busy || !state || status === "unsupported"}
              aria-label={gt("Enable Tailscale mobile access")}
              onCheckedChange={(value) => void run({ action: value ? "enable" : "disable" })}
            />
          }
        />
        <SettingsRow
          title={gt("Turn off mobile access when quitting")}
          control={
            <Switch
              checked={state?.autoClose ?? true}
              disabled={busy || !state || status === "unsupported"}
              aria-label={gt("Turn off mobile access when quitting")}
              onCheckedChange={(enabled) => void run({ action: "autoClose", enabled })}
            />
          }
        />
        {error && (
          <p
            role="alert"
            className="mx-3 my-2 rounded-xl bg-error-surface px-3.5 py-2.5 text-sm text-destructive sm:mx-4"
          >
            {error}
          </p>
        )}
        {state?.problem === "cleanupFailed" && (
          <div className="px-4 py-3">
            <Button
              size="sm-pill"
              variant="outline"
              disabled={busy}
              onClick={() => void run({ action: "disable" })}
            >
              <T>Retry removal</T>
            </Button>
          </div>
        )}
      </SettingsSection>
      {state && status !== "unsupported" && (
        <SettingsSection title={gt("Read-only file sharing")}>
          <SettingsRow
            title={gt("Shared folders")}
            description={
              state.fileMode === "global"
                ? gt("Paired phones can browse files on all local drives.")
                : state.fileMode === "folders"
                  ? gt(
                      "Paired phones can browse all registered projects, their verified worktrees and the folders you add below.",
                    )
                  : gt(
                      "All registered projects and their verified worktrees are shared automatically with paired phones.",
                    )
            }
            control={
              <Select
                value={state.fileMode ?? "project"}
                disabled={busy}
                onValueChange={(mode) => {
                  if (mode) void run({ action: "fileMode", mode });
                }}
              >
                <SelectTrigger aria-label={gt("Shared folders")} size="sm">
                  <SelectValue>{modes[state.fileMode ?? "project"]}</SelectValue>
                </SelectTrigger>
                <SelectPopup>
                  {(Object.keys(modes) as MobileFileMode[]).map((mode) => (
                    <SelectItem key={mode} value={mode}>
                      {modes[mode]}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            }
          />
          {state.fileMode === "folders" && (
            <>
              {(state.folders ?? []).map((path) => (
                <SettingsRow
                  key={path}
                  title={path}
                  control={
                    <Button
                      disabled={busy}
                      size="sm-pill"
                      variant="outline"
                      onClick={() => void run({ action: "removeFolder", path })}
                    >
                      {gt("Remove")}
                    </Button>
                  }
                />
              ))}
              <div className="px-4 py-3">
                <Button
                  size="sm-pill"
                  variant="outline"
                  disabled={busy}
                  onClick={async () => {
                    const path = await window.desktopBridge?.pickFolder();
                    if (path) await run({ action: "addFolder", path });
                  }}
                >
                  {gt("Add folder")}
                </Button>
              </div>
            </>
          )}
        </SettingsSection>
      )}
      {state?.enabled && (
        <SettingsSection title={gt("Pair a phone")}>
          <SettingsRow
            title={gt("Scan once with your phone")}
            control={
              <Button size="sm-pill" disabled={busy} onClick={() => void run({ action: "pair" })}>
                <T>Generate pairing QR code</T>
              </Button>
            }
          />
          {pairing && <PairingCode key={pairing.url} pairing={pairing} />}
        </SettingsSection>
      )}
      {state && status !== "unsupported" && (
        <SettingsSection
          title={gt("Paired devices")}
          headerAction={
            <Button
              size="sm-pill"
              variant="outline"
              disabled={busy}
              onClick={() => void run({ action: "status" })}
            >
              <T>Refresh</T>
            </Button>
          }
        >
          {state.devices.length === 0 ? (
            <p className="px-4 py-3 text-sm text-muted-foreground">
              <T>No paired phones.</T>
            </p>
          ) : (
            <>
              {state.devices.map((device) => (
                <SettingsRow
                  key={device.sessionId}
                  title={<span className="wrap-anywhere">{device.name}</span>}
                  description={
                    <span className="grid gap-1">
                      <span>
                        {gt("Paired {time}", { time: new Date(device.issuedAt).toLocaleString() })}
                      </span>
                      {device.connected ? (
                        <span className="inline-flex w-fit items-center gap-1.5 rounded-full border border-accent-border bg-accent-soft px-2 py-0.5 text-xs font-medium text-accent-soft-fg">
                          <span
                            className="size-1.5 shrink-0 rounded-full bg-emerald-accent"
                            aria-hidden
                          />
                          <T>Connected</T>
                        </span>
                      ) : (
                        device.lastActiveAt !== null && (
                          <span>
                            {gt("Last active {time}", {
                              time: new Date(device.lastActiveAt).toLocaleString(),
                            })}
                          </span>
                        )
                      )}
                    </span>
                  }
                  control={
                    <Button
                      size="sm-pill"
                      variant="destructive-outline"
                      disabled={busy}
                      onClick={() => void run({ action: "revoke", sessionId: device.sessionId })}
                    >
                      <T>Revoke</T>
                    </Button>
                  }
                />
              ))}
              <div className="px-4 py-3">
                <Button
                  size="sm-pill"
                  variant="destructive-outline"
                  disabled={busy}
                  onClick={() => void run({ action: "revokeAll" })}
                >
                  <T>Revoke all devices</T>
                </Button>
              </div>
            </>
          )}
        </SettingsSection>
      )}
      <p className="rounded-xl bg-subcard px-4 py-3 text-sm text-muted-foreground wrap-anywhere">
        <T>
          If your phone and computer are on the same LAN but the connection is slow, check proxy
          rules such as Clash TUN. On Windows, place a DIRECT rule for tailscaled.exe before proxy
          rules. On devices using a proxy, also route 100.64.0.0/10 and *.ts.net through DIRECT.
        </T>
      </p>
    </>
  );
}

export function MobileAccessSettingsPage() {
  const command = window.desktopBridge?.manageMobileAccess;
  return (
    <SettingsPageContainer>
      {command ? (
        <DesktopMobileAccessSettings command={command} />
      ) : readMobileAccessOrigin() ? (
        <MobileSharedFiles />
      ) : (
        <p className="rounded-xl bg-subcard px-4 py-3 text-sm text-muted-foreground">
          <T>Manage Mobile Access on the computer running Co-op Code.</T>
        </p>
      )}
    </SettingsPageContainer>
  );
}
