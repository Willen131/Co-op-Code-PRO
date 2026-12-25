import { T, useGT } from "gt-react";
import { DownloadIcon, FolderArchiveIcon, ShieldCheckIcon, Trash2Icon, XIcon } from "lucide-react";
import { useEffect, useState } from "react";

import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Switch } from "../ui/switch";
import { toastManager } from "../ui/toast";
import { SettingsRow, SettingsSection } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

export type BrowserEngineKind = "system" | "cef-sidecar";

export interface BrowserEngineState {
  readonly activeEngine: BrowserEngineKind;
  readonly sidecarInstalled: boolean;
  readonly sidecarVersion: string | null;
  readonly signatureVerified: boolean;
  readonly downloadProgress: number | null;
  readonly dirtyTabCount: number;
}

export interface OfflineBundleSelection {
  readonly archivePath?: string;
  readonly bundleDir?: string;
}

interface BrowserEngineBridge {
  readonly getState?: () => Promise<BrowserEngineState | unknown>;
  readonly onStateChange?: (listener: (state: unknown) => void) => () => void;
  readonly downloadSidecar?: () => Promise<BrowserEngineState | void>;
  readonly cancelDownload?: () => Promise<void>;
  readonly pickOfflineBundle?: () => Promise<string | OfflineBundleSelection | null>;
  readonly importOfflineBundle?: (
    selection?: OfflineBundleSelection,
  ) => Promise<BrowserEngineState | void>;
  readonly hotSwapEngine?: (
    engine: BrowserEngineKind,
    force?: boolean,
  ) => Promise<BrowserEngineState | void>;
  readonly uninstallSidecar?: () => Promise<BrowserEngineState | void>;
}

const DEFAULT_STATE: BrowserEngineState = {
  activeEngine: "system",
  sidecarInstalled: false,
  sidecarVersion: null,
  signatureVerified: false,
  downloadProgress: null,
  dirtyTabCount: 0,
};

function getBrowserEngineBridge(): BrowserEngineBridge | undefined {
  if (typeof window === "undefined") return undefined;
  return (window.desktopBridge as unknown as { browserEngine?: BrowserEngineBridge } | undefined)
    ?.browserEngine;
}

function clampProgress(value: number): number {
  return Math.max(0, Math.min(100, Math.round(value)));
}

function isBrowserEngineKind(value: unknown): value is BrowserEngineKind {
  return value === "system" || value === "cef-sidecar";
}

function normalizeDownloadProgress(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? clampProgress(value) : null;
}

function mergeBrowserEngineState(
  previous: BrowserEngineState,
  payload: unknown,
): BrowserEngineState | null {
  if (typeof payload !== "object" || payload === null || Array.isArray(payload)) return null;
  const record = payload as Record<string, unknown>;
  if ("navStatus" in record) return null;
  const hasEngineShape =
    isBrowserEngineKind(record.activeEngine) ||
    typeof record.sidecarInstalled === "boolean" ||
    typeof record.signatureVerified === "boolean" ||
    "downloadProgress" in record ||
    (typeof record.dirtyTabCount === "number" && Number.isFinite(record.dirtyTabCount));
  if (!hasEngineShape) return null;
  return {
    activeEngine: isBrowserEngineKind(record.activeEngine)
      ? record.activeEngine
      : previous.activeEngine,
    sidecarInstalled:
      typeof record.sidecarInstalled === "boolean"
        ? record.sidecarInstalled
        : previous.sidecarInstalled,
    sidecarVersion:
      typeof record.sidecarVersion === "string" || record.sidecarVersion === null
        ? record.sidecarVersion
        : previous.sidecarVersion,
    signatureVerified:
      typeof record.signatureVerified === "boolean"
        ? record.signatureVerified
        : previous.signatureVerified,
    downloadProgress:
      "downloadProgress" in record
        ? normalizeDownloadProgress(record.downloadProgress)
        : previous.downloadProgress,
    dirtyTabCount:
      typeof record.dirtyTabCount === "number" &&
      Number.isFinite(record.dirtyTabCount) &&
      record.dirtyTabCount >= 0
        ? Math.floor(record.dirtyTabCount)
        : previous.dirtyTabCount,
  };
}

function resolveOfflineBundleSelection(
  value: string | OfflineBundleSelection | null | undefined,
): OfflineBundleSelection | null {
  if (typeof value === "string") {
    const trimmed = value.trim();
    return trimmed.length > 0 ? { archivePath: trimmed } : null;
  }
  if (typeof value === "object" && value !== null) {
    const archivePath = typeof value.archivePath === "string" ? value.archivePath.trim() : "";
    const bundleDir = typeof value.bundleDir === "string" ? value.bundleDir.trim() : "";
    if (archivePath.length > 0) return { archivePath };
    if (bundleDir.length > 0) return { bundleDir };
  }
  return null;
}

function readErrorMessage(cause: unknown, fallback: string): string {
  return cause instanceof Error && cause.message.trim().length > 0 ? cause.message : fallback;
}

export function BrowserEngineSection({ disabled }: { readonly disabled: boolean }) {
  const gt = useGT();
  const searchableSetting = useSearchableSetting();
  const [state, setState] = useState<BrowserEngineState>(DEFAULT_STATE);
  const [busy, setBusy] = useState(false);
  const [pendingSwapEngine, setPendingSwapEngine] = useState<BrowserEngineKind | null>(null);
  const [uninstallConfirmOpen, setUninstallConfirmOpen] = useState(false);

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- loads and subscribes to desktop browser engine runtime state
  useEffect(() => {
    const bridge = getBrowserEngineBridge();
    if (disabled || !bridge) return;
    let active = true;
    void bridge
      .getState?.()
      .then((next) => {
        if (active) setState((current) => mergeBrowserEngineState(current, next) ?? current);
      })
      .catch(() => undefined);
    const stop = bridge.onStateChange?.((next) => {
      setState((current) => mergeBrowserEngineState(current, next) ?? current);
    });
    return () => {
      active = false;
      if (typeof stop === "function") stop();
    };
  }, [disabled]);

  const bridgeAvailable = !disabled && getBrowserEngineBridge() !== undefined;
  const downloadProgress = normalizeDownloadProgress(state.downloadProgress);
  const downloading = downloadProgress !== null;
  const progress = downloadProgress ?? 0;

  const runAction = async (
    action: (bridge: BrowserEngineBridge) => Promise<BrowserEngineState | void> | undefined,
    failureTitle: string,
  ) => {
    const bridge = getBrowserEngineBridge();
    if (!bridge || busy) return;
    setBusy(true);
    try {
      const next = await action(bridge);
      if (next !== undefined) {
        setState((current) => mergeBrowserEngineState(current, next) ?? current);
      }
    } catch (cause) {
      toastManager.add({
        type: "error",
        title: failureTitle,
        description: readErrorMessage(cause, gt("Please try again.")),
      });
    }
    setBusy(false);
  };

  const applySwap = (target: BrowserEngineKind, force = false) => {
    setPendingSwapEngine(null);
    void runAction(
      (bridge) => bridge.hotSwapEngine?.(target, force),
      gt("Could not switch browser engine"),
    );
  };

  const requestSwap = (checked: boolean) => {
    const target: BrowserEngineKind = checked ? "cef-sidecar" : "system";
    if (target === state.activeEngine) return;
    if (state.dirtyTabCount > 0) {
      setPendingSwapEngine(target);
      return;
    }
    applySwap(target, false);
  };

  const handleImportOfflineBundle = () => {
    void runAction(async (bridge) => {
      if (!bridge.importOfflineBundle) return undefined;
      if (typeof bridge.pickOfflineBundle === "function") {
        const selection = resolveOfflineBundleSelection(await bridge.pickOfflineBundle());
        if (!selection) return undefined;
        return bridge.importOfflineBundle(selection);
      }
      return bridge.importOfflineBundle();
    }, gt("Could not import .tar.zst bundle"));
  };

  return (
    <SettingsSection id="browser-engine" title={gt("Browser engine & extensions")}>
      <SettingsRow
        {...searchableSetting("browser-engine-runtime")}
        devicePreference
        description={
          state.activeEngine === "cef-sidecar"
            ? gt("Running Signed CEF OSR Sidecar for consistent rendering across platforms.")
            : gt("Running System WebView2 / Chromium with minimal disk and memory footprint.")
        }
        status={
          <div className="flex flex-wrap items-center gap-2">
            <Badge size="sm" variant="secondary">
              {state.activeEngine === "cef-sidecar"
                ? gt("Signed CEF OSR Sidecar")
                : gt("System WebView2 / Chromium")}
            </Badge>
            <Badge size="sm" variant={state.signatureVerified ? "emerald" : "warning"}>
              <ShieldCheckIcon />
              {state.signatureVerified
                ? gt("Ed25519 verified")
                : state.sidecarInstalled
                  ? gt("Signature unverified")
                  : gt("Sidecar not installed")}
            </Badge>
            {state.sidecarVersion ? (
              <span className="text-xs tabular-nums text-text-muted">v{state.sidecarVersion}</span>
            ) : null}
          </div>
        }
        control={
          <div className="flex items-center gap-2">
            <span className="text-xs text-text-muted">
              <T>Hot-swap to CEF</T>
            </span>
            <Switch
              checked={state.activeEngine === "cef-sidecar"}
              disabled={!bridgeAvailable || !state.sidecarInstalled || busy}
              aria-label={gt("Hot-swap browser engine to Signed CEF OSR Sidecar")}
              onCheckedChange={(checked) => requestSwap(Boolean(checked))}
            />
          </div>
        }
      />
      <SettingsRow
        {...searchableSetting("browser-extensions")}
        devicePreference
        description={gt(
          "Download the signed CEF OSR sidecar online, import an offline .tar.zst bundle, or remove all sidecar files.",
        )}
        control={
          <div className="flex flex-wrap items-center justify-end gap-2">
            {downloading ? (
              <Button
                size="sm"
                variant="outline"
                disabled={!bridgeAvailable}
                onClick={() =>
                  void runAction(
                    (bridge) => bridge.cancelDownload?.(),
                    gt("Could not cancel download"),
                  )
                }
              >
                <XIcon />
                <T>Cancel</T>
              </Button>
            ) : (
              <Button
                size="sm"
                variant="outline"
                disabled={!bridgeAvailable || busy}
                onClick={() =>
                  void runAction(
                    (bridge) => bridge.downloadSidecar?.(),
                    gt("Could not download CEF sidecar"),
                  )
                }
              >
                <DownloadIcon />
                <T>Download</T>
              </Button>
            )}
            <Button
              size="sm"
              variant="outline"
              disabled={!bridgeAvailable || busy || downloading}
              onClick={handleImportOfflineBundle}
            >
              <FolderArchiveIcon />
              <T>Import .tar.zst</T>
            </Button>
            <Button
              size="sm"
              variant="destructive-outline"
              disabled={!bridgeAvailable || !state.sidecarInstalled || busy || downloading}
              onClick={() => setUninstallConfirmOpen(true)}
            >
              <Trash2Icon />
              <T>Uninstall</T>
            </Button>
          </div>
        }
      >
        {downloading ? (
          <div className="space-y-2 pt-3">
            <div className="flex items-center justify-between text-xs text-text-muted">
              <T>Downloading signed sidecar</T>
              <span className="shrink-0 tabular-nums">{progress}%</span>
            </div>
            <div className="h-1.5 w-full overflow-hidden rounded-full bg-track">
              <div
                className="h-full rounded-full bg-primary transition-[width] duration-200 ease-snappy motion-reduce:transition-none"
                style={{ width: `${progress}%` }}
              />
            </div>
          </div>
        ) : null}
      </SettingsRow>

      <AlertDialog
        open={pendingSwapEngine !== null}
        onOpenChange={(open) => !open && setPendingSwapEngine(null)}
      >
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>
              <T>Switch browser engine with open tabs?</T>
            </AlertDialogTitle>
            <AlertDialogDescription>
              <T>
                Switching browser engines without restarting reloads open preview tabs and discards
                unsaved in-page form state.
              </T>
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose render={<Button variant="outline" />}>
              <T>Cancel</T>
            </AlertDialogClose>
            <Button
              variant="cta"
              onClick={() => pendingSwapEngine && applySwap(pendingSwapEngine, true)}
            >
              <T>Switch engine</T>
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>

      <AlertDialog open={uninstallConfirmOpen} onOpenChange={setUninstallConfirmOpen}>
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>
              <T>Uninstall CEF OSR sidecar?</T>
            </AlertDialogTitle>
            <AlertDialogDescription>
              <T>
                This removes the signed sidecar binary, cached archives, and extension manifests so
                Co-op Code returns cleanly to the system browser engine.
              </T>
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose render={<Button variant="outline" />}>
              <T>Cancel</T>
            </AlertDialogClose>
            <Button
              variant="destructive"
              onClick={() => {
                setUninstallConfirmOpen(false);
                void runAction(
                  (bridge) => bridge.uninstallSidecar?.(),
                  gt("Could not uninstall CEF sidecar"),
                );
              }}
            >
              <T>Uninstall</T>
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </SettingsSection>
  );
}
