import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import { m } from "~/i18n/messages";
import { useAtomValue } from "@effect/atom-react";
import { scopedThreadKey } from "@coop-code/client-runtime/environment";
import { settlePromise } from "@coop-code/client-runtime/state/runtime";
import type { DesktopPreviewAnnotationVoiceConfig } from "@coop-code/contracts";
import { previewStreamDownloadUrl } from "@coop-code/client-runtime/preview/server-browser-stream";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@coop-code/client-runtime/state/runtime";
import {
  AuthOrchestrationOperateScope,
  DEFAULT_BROWSER_PROFILE_ID,
  INCOGNITO_BROWSER_PROFILE_ID,
  FILL_PREVIEW_VIEWPORT,
  type PreviewAnnotationPayload,
  type PreviewAnnotationSubmissionResult,
  PreviewTabId,
  type ScopedThreadRef,
  DEFAULT_PREVIEW_ZOOM_FACTOR,
  PREVIEW_ZOOM_LEVELS,
  type PreviewAdjustInput,
} from "@coop-code/contracts";
import {
  normalizePreviewUrl,
  isPreviewUrlNormalizationError,
  resolveAddressBarInput,
  previewPdfAssetUrl,
  resolveSearchUrlTemplate,
} from "@coop-code/shared/preview";
import { msg, T, useGT, useMessages } from "gt-react";
import { useEffect, useEffectEvent, useRef, useState } from "react";

import {
  BROWSER_HISTORY_MAX_ENTRIES_PER_PROJECT,
  recordVisitForThread,
  removeUrlForThread,
  useThreadRecentHistory,
} from "~/browserHistoryStore";
import { type ComposerImageAttachment, useComposerDraftStore } from "~/composerDraftStore";
import {
  capturePreviewAnnotationScreenshot,
  preparePreviewAnnotation,
} from "~/lib/previewAnnotation";
import { readComposerImageBytes } from "../chat/composerAttachmentFiles";
import { ensureLocalApi } from "~/localApi";
import { getClientSettings } from "~/hooks/useSettings";
import {
  rememberPreviewUrl,
  setPreviewDiagnosticsEnabled,
  updatePreviewServerSnapshot,
  usePreviewDiagnosticsEnabled,
  useThreadPreviewState,
} from "~/previewStateStore";
import {
  resolveDiscoveredServerUrl,
  resolveExternalServerUrl,
} from "~/browser/browserTargetResolver";
import { useEnvironmentSupportsServerBrowser } from "~/state/entities";
import {
  useEnvironment,
  useEnvironmentHttpBaseUrl,
  usePrimaryEnvironmentId,
} from "~/state/environments";
import { previewEnvironment } from "~/state/preview";
import { usePreviewStreamAccess } from "~/state/previewStream";
import { useAtomCommand } from "~/state/use-atom-command";
import {
  browserMiniPlayerSource,
  selectThreadPreviewMiniPlayerTabId,
  usePreviewMiniPlayerStore,
} from "~/previewMiniPlayerStore";
import { readEnvironmentScope, useEnvironmentScope } from "~/state/session";
import { useRightPanelStore } from "~/rightPanelStore";

import { effectiveShortcutsForCommand, shortcutLabelForCommand } from "~/keybindings";
import { randomUUID } from "~/lib/utils";
import { primaryServerKeybindingsAtom } from "~/state/server";
import { PreviewAnnotationSpeech } from "./PreviewAnnotationSpeech";
import { PreviewRemotePickBar } from "./PreviewRemotePickBar";
import { previewBridge } from "./previewBridge";
import { subscribePreviewAction } from "./previewActionBus";
import { closePreviewSession } from "./closePreviewSession";
import { openPreviewSession } from "./openPreviewSession";
import { showPreviewPopup } from "./showPreviewPopup";
import { PreviewChromeRow } from "./PreviewChromeRow";
import { PreviewEmptyState } from "./PreviewEmptyState";
import { PreviewMoreMenu, type PreviewMoreMenuActions } from "./PreviewMoreMenu";
import { commitBrowserViewportChange } from "~/browser/browserViewportActions";
import { browserResponsiveViewportForToggle, useBrowserDefaults } from "~/browser/browserDefaults";
import { BrowserDeviceToolbar } from "~/browser/BrowserDeviceToolbar";
import { BROWSER_DEVICE_TOOLBAR_HEIGHT } from "~/browser/browserViewportLayout";
import { useBrowserLayoutZoomFactor } from "~/browser/useBrowserLayoutZoomFactor";
import { previewRuntimeTabId } from "~/browser/previewRuntimeTabId";
import { isBrowserSettingsReadError } from "~/browser/openFileInPreview";
import { PreviewFileNotShown, PreviewUnreachable } from "./PreviewUnreachable";
import type { MessageResolver } from "~/i18n/messages";
import { revealInFileExplorerLabel } from "./fileExplorerLabel";
import { Badge } from "~/components/ui/badge";
import { navigateDesktopTab } from "~/browser/desktopTabLifetime";
import { BrowserSurfaceSlot } from "~/browser/BrowserSurfaceSlot";
import {
  alternatePreviewRuntime,
  previewRuntimeFor,
  useDesktopLoadsLoopback,
  useRendersServerTabNatively,
} from "~/browser/previewRuntime";
import { ServerBrowserSurface, type ServerBrowserHandle } from "~/browser/ServerBrowserSurface";
import { cn } from "~/lib/utils";
import { useBrowserSurfaceStore } from "~/browser/browserSurfaceStore";
import { usePreviewSession } from "./usePreviewSession";
import { ZoomIndicator } from "./ZoomIndicator";
import { AgentBrowserCursor } from "./AgentBrowserCursor";
import { PreviewFindBar } from "./PreviewFindBar";
import {
  findActiveBrowserRecordingRuntimeTabId,
  isBrowserRecordingStartCancelledError,
  startBrowserRecording,
  stopBrowserRecording,
  useActiveBrowserRecordingTabIds,
} from "~/browser/browserRecording";
import { stackedThreadToast, toastManager } from "~/components/ui/toast";
import { Tooltip, TooltipPopup, TooltipTrigger } from "~/components/ui/tooltip";
import { observeResize } from "~/lib/observeResize";

interface Props {
  threadRef: ScopedThreadRef;
  tabId?: string | null;
  configuredUrls?: ReadonlyArray<string> | undefined;
  visible: boolean;
  onSendAnnotation?: (
    annotation: PreviewAnnotationPayload,
    image: ComposerImageAttachment | null,
  ) => void;
}

function previewProfileName(
  profiles: ReadonlyArray<{ readonly id: string; readonly name: string }>,
  profileId: string,
  resolve: MessageResolver,
): string {
  return (
    profiles.find((profile) => profile.id === profileId)?.name ?? resolve(msg("Removed profile"))
  );
}

const localApi = typeof window === "undefined" ? null : ensureLocalApi();

function ServerTabFileNotShown(props: {
  readonly threadRef: ScopedThreadRef;
  readonly tabId: string;
  readonly url: string;
  readonly download: { readonly id: string; readonly fileName: string };
}) {
  const access = usePreviewStreamAccess(props.threadRef.environmentId);
  return (
    <PreviewFileNotShown
      url={props.url}
      fileName={props.download.fileName}
      downloadUrl={
        access
          ? previewStreamDownloadUrl(
              { access, threadId: props.threadRef.threadId, tabId: props.tabId },
              props.download.id,
            )
          : null
      }
      onOpen={() =>
        void localApi?.shell
          .openExternal(resolveExternalServerUrl(props.threadRef.environmentId, props.url))
          .catch(() => undefined)
      }
    />
  );
}

function focusPreviewWebview(runtimeTabId: string) {
  document
    .querySelector<HTMLElement>(`[data-preview-viewport="${CSS.escape(runtimeTabId)}"] webview`)
    ?.focus();
}

function focusPreviewPage(runtimeTabId: string) {
  const active = document.activeElement;
  if (active && active !== document.body && !active.closest("[data-preview-panel-mode]")) return;
  focusPreviewWebview(runtimeTabId);
}

// Once accepted, a pick can outlive its tab. Restore focus even if reading its image fails.
async function runElementPick(
  apply: (markSubmitted: () => void) => Promise<void>,
  finish: (submitted: boolean) => void,
) {
  let submitted = false;
  try {
    await apply(() => {
      submitted = true;
    });
  } finally {
    finish(submitted);
  }
}

function showRecordingSavedToast(options: {
  artifactPath: string;
  bridge: NonNullable<typeof previewBridge>;
  labels: {
    saved: string;
    reveal: string;
    copyPath: string;
    copied: string;
    copyPathErrorTitle: string;
    clipboardUnavailable: string;
    fallbackError: string;
  };
}) {
  const { artifactPath, bridge, labels } = options;
  let pathCopied = false;
  let toastId: ReturnType<typeof toastManager.add>;
  const revealAction = {
    children: labels.reveal,
    onClick: () => void bridge.revealArtifact(artifactPath),
  };
  const copyPath = () => {
    if (!navigator.clipboard?.writeText) {
      toastManager.update(
        toastId,
        stackedThreadToast({
          type: "error",
          title: labels.copyPathErrorTitle,
          description: labels.clipboardUnavailable,
          actionProps: revealAction,
        }),
      );
      return;
    }

    void navigator.clipboard.writeText(artifactPath).then(
      () => {
        pathCopied = true;
        updateRecordingToast();
        window.setTimeout(() => {
          pathCopied = false;
          updateRecordingToast();
        }, 2_000);
      },
      (error) => {
        toastManager.update(
          toastId,
          stackedThreadToast({
            type: "error",
            title: labels.copyPathErrorTitle,
            description: thrownErrorMessage(error, m) ?? labels.fallbackError,
            actionProps: revealAction,
          }),
        );
      },
    );
  };
  const updateRecordingToast = () => {
    toastManager.update(
      toastId,
      stackedThreadToast({
        type: "success",
        title: labels.saved,
        actionProps: revealAction,
        data: {
          secondaryActionProps: {
            children: pathCopied ? labels.copied : labels.copyPath,
            disabled: pathCopied,
            onClick: copyPath,
          },
          secondaryActionVariant: "outline",
        },
      }),
    );
  };

  toastId = toastManager.add(
    stackedThreadToast({
      type: "success",
      title: labels.saved,
      actionProps: revealAction,
      data: {
        secondaryActionProps: {
          children: labels.copyPath,
          onClick: copyPath,
        },
        secondaryActionVariant: "outline",
      },
    }),
  );
}

function showScreenshotSavedToast(options: {
  artifactPath: string;
  bridge: NonNullable<typeof previewBridge>;
  labels: {
    saved: string;
    reveal: string;
    copyImage: string;
    copyPath: string;
    copied: string;
    copyPathErrorTitle: string;
    copyImageErrorTitle: string;
    clipboardUnavailable: string;
    fallbackError: string;
  };
}) {
  const { artifactPath, bridge, labels } = options;
  const revealAction = {
    children: labels.reveal,
    onClick: () => void bridge.revealArtifact(artifactPath),
  };
  let pathCopied = false;
  let imageCopied = false;
  let toastId: ReturnType<typeof toastManager.add>;

  const updateScreenshotToast = (
    type: "success" | "error" = "success",
    title = labels.saved,
    description?: string,
  ) => {
    toastManager.update(
      toastId,
      stackedThreadToast({
        type,
        title,
        description,
        actionProps: {
          children: imageCopied ? labels.copied : labels.copyImage,
          disabled: imageCopied,
          onClick: copyImage,
        },
        data: {
          additionalActions: [
            {
              id: "copy-path",
              props: {
                children: pathCopied ? labels.copied : labels.copyPath,
                disabled: pathCopied,
                onClick: copyPath,
              },
            },
          ],
          secondaryActionProps: {
            ...revealAction,
          },
          secondaryActionVariant: "outline",
        },
      }),
    );
  };

  const copyPath = () => {
    if (!navigator.clipboard?.writeText) {
      updateScreenshotToast("error", labels.copyPathErrorTitle, labels.clipboardUnavailable);
      return;
    }

    void navigator.clipboard.writeText(artifactPath).then(
      () => {
        pathCopied = true;
        updateScreenshotToast();
        window.setTimeout(() => {
          pathCopied = false;
          updateScreenshotToast();
        }, 2_000);
      },
      (error) => {
        updateScreenshotToast(
          "error",
          labels.copyPathErrorTitle,
          thrownErrorMessage(error, m) ?? labels.fallbackError,
        );
      },
    );
  };

  const copyImage = () => {
    void bridge.copyArtifactToClipboard(artifactPath).then(
      () => {
        imageCopied = true;
        updateScreenshotToast();
        window.setTimeout(() => {
          imageCopied = false;
          updateScreenshotToast();
        }, 2_000);
      },
      (error) => {
        updateScreenshotToast(
          "error",
          labels.copyImageErrorTitle,
          thrownErrorMessage(error, m) ?? labels.fallbackError,
        );
      },
    );
  };

  toastId = toastManager.add(
    stackedThreadToast({
      type: "success",
      title: labels.saved,
      actionProps: {
        children: labels.copyImage,
        onClick: copyImage,
      },
      data: {
        additionalActions: [
          {
            id: "copy-path",
            props: {
              children: labels.copyPath,
              onClick: copyPath,
            },
          },
        ],
        secondaryActionProps: {
          ...revealAction,
        },
        secondaryActionVariant: "outline",
      },
    }),
  );
}

export function PreviewView({
  threadRef,
  tabId: requestedTabId,
  configuredUrls,
  visible,
  onSendAnnotation,
}: Props) {
  const gt = useGT();
  const messages = useMessages();
  const urlInputRef = useRef<HTMLInputElement | null>(null);
  const [find, setFind] = useState<{ tabId: string; requestId: number } | null>(null);
  const [pickActive, setPickActive] = useState(false);
  const canSendAnnotation =
    useEnvironmentScope(threadRef.environmentId, AuthOrchestrationOperateScope) &&
    Boolean(onSendAnnotation);
  const activeRecordingTabIds = useActiveBrowserRecordingTabIds();
  const pickActiveRef = useRef<{
    cancelled: boolean;
    mode: "desktop" | "remote";
    tabId: string;
    runtimeTabId: string | null;
  } | null>(null);
  const [annotationVoice, setAnnotationVoice] =
    useState<DesktopPreviewAnnotationVoiceConfig | null>(null);
  const [remotePickSessionId, setRemotePickSessionId] = useState<string | null>(null);
  const remoteVoiceNoteRef = useRef("");
  const includeDiagnostics = usePreviewDiagnosticsEnabled(threadRef);
  const includeDiagnosticsRef = useRef(includeDiagnostics);
  useEffect(() => {
    includeDiagnosticsRef.current = includeDiagnostics;
  }, [includeDiagnostics]);
  const keybindings = useAtomValue(primaryServerKeybindingsAtom);
  const previewState = useThreadPreviewState(threadRef);
  const recentHistoryEntries = useThreadRecentHistory(
    threadRef,
    BROWSER_HISTORY_MAX_ENTRIES_PER_PROJECT,
  );
  const miniPlayerTabId = usePreviewMiniPlayerStore((state) =>
    selectThreadPreviewMiniPlayerTabId(state.byThreadKey, threadRef),
  );
  const addPreviewAnnotation = useComposerDraftStore((store) => store.addPreviewAnnotation);
  const addImage = useComposerDraftStore((store) => store.addImage);
  const environmentHttpBaseUrl = useEnvironmentHttpBaseUrl(threadRef.environmentId);
  const open = useAtomCommand(previewEnvironment.open);
  const closePreview = useAtomCommand(previewEnvironment.close, "preview close");
  const environmentLabel = useEnvironment(threadRef.environmentId)?.label ?? null;
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const serverBrowser = useEnvironmentSupportsServerBrowser(threadRef.environmentId);
  const desktopLoadsLoopback = useDesktopLoadsLoopback(threadRef.environmentId);
  const adjust = useAtomCommand(previewEnvironment.adjust, "preview appearance or zoom");
  const pickElementRpc = useAtomCommand(previewEnvironment.pickElement, {
    label: "preview pick element",
    reportFailure: false,
  });
  const cancelPickElementRpc = useAtomCommand(previewEnvironment.cancelPickElement, {
    label: "preview cancel pick element",
    reportFailure: false,
  });

  usePreviewSession(threadRef);

  const tabId = requestedTabId ?? previewState.activeTabId;
  const runtimeTabId = tabId
    ? previewRuntimeTabId(threadRef, previewState.serverEpoch, tabId)
    : null;
  if (find !== null && find.tabId !== runtimeTabId) setFind(null);
  const recordingRuntimeTabId =
    tabId && runtimeTabId
      ? activeRecordingTabIds.has(runtimeTabId)
        ? runtimeTabId
        : findActiveBrowserRecordingRuntimeTabId(threadRef, tabId)
      : null;
  const snapshot = tabId ? (previewState.sessions[tabId] ?? null) : null;
  const nativeServerTab = useRendersServerTabNatively(threadRef.environmentId, snapshot);
  const isServerTab = snapshot?.runtime === "server" && !nativeServerTab;
  const serverOwnsRendering = snapshot?.runtime === "server";
  const serverSurfaceRef = useRef<ServerBrowserHandle | null>(null);
  const serverSurfaceBoxRef = useRef<HTMLDivElement | null>(null);
  const [serverAspectRatioLocked, setServerAspectRatioLocked] = useState(false);
  const [serverToolbarWidth, setServerToolbarWidth] = useState(0);
  const serverToolbarShown =
    snapshot?.runtime === "server" && (snapshot.viewport ?? FILL_PREVIEW_VIEWPORT)._tag !== "fill";
  const serverBodyRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const element = serverBodyRef.current;
    if (!element || !serverToolbarShown) return;
    return observeResize(element, ([entry]) =>
      setServerToolbarWidth(Math.max(1, Math.round(entry?.contentRect.width ?? 0))),
    );
  }, [serverToolbarShown]);
  const [serverControlledTabId, setServerControlledTabId] = useState<string | null>(null);
  const serverInputDisabled = isServerTab && serverControlledTabId !== runtimeTabId;
  const [serverStreamSettledTabId, setServerStreamSettledTabId] = useState<string | null>(null);
  // A desktop page that mounted before its tab went headless leaves its stale state here.
  const desktopOverlay =
    tabId && !isServerTab ? (previewState.desktopByTabId[tabId] ?? null) : null;
  const layoutZoomFactor = useBrowserLayoutZoomFactor(desktopOverlay?.zoomFactor ?? 1);
  // A new Electron tab is Idle until its first URL commits, while the server already has it Loading.
  const desktopNavStatus =
    (!serverOwnsRendering || (nativeServerTab && snapshot?.navStatus._tag === "Idle")) &&
    desktopOverlay?.navStatus._tag !== "Idle"
      ? desktopOverlay?.navStatus
      : undefined;
  const navStatus = desktopNavStatus ?? snapshot?.navStatus ?? { _tag: "Idle" as const };
  const url = navStatus._tag === "Idle" ? "" : navStatus.url;
  const loading = desktopOverlay?.loading ?? navStatus._tag === "Loading";
  const canGoBack = desktopOverlay?.canGoBack ?? snapshot?.canGoBack ?? false;
  const canGoForward = desktopOverlay?.canGoForward ?? snapshot?.canGoForward ?? false;
  const refreshDisabled = navStatus._tag === "Idle";
  const isUnreachable = navStatus._tag === "LoadFailed";
  const showEmptyState = navStatus._tag === "Idle";
  const serverStreamPending =
    isServerTab && !showEmptyState && !isUnreachable && serverStreamSettledTabId !== runtimeTabId;
  const controller = desktopOverlay?.controller ?? "none";
  const viewport = snapshot?.viewport ?? FILL_PREVIEW_VIEWPORT;
  const browserDefaults = useBrowserDefaults();
  // IPC interprets undefined profile ids as all profiles.
  const activeProfileId = snapshot?.profileId ?? DEFAULT_BROWSER_PROFILE_ID;
  const activeProfileName = previewProfileName(browserDefaults.profiles, activeProfileId, messages);
  const panelRect = useBrowserSurfaceStore((state) =>
    runtimeTabId ? (state.byTabId[runtimeTabId]?.rect ?? null) : null,
  );

  /** Resolves to the profile of the tab that loaded the URL, or null when nothing opened. */
  const navigateToResolvedUrl = async (resolvedUrl: string) => {
    if (isServerTab && serverSurfaceRef.current) {
      if (serverInputDisabled) return null;
      serverSurfaceRef.current.navigate(resolvedUrl);
      rememberPreviewUrl(threadRef, resolvedUrl);
      return activeProfileId;
    }
    if (runtimeTabId && previewBridge) {
      await navigateDesktopTab(runtimeTabId, resolvedUrl);
      rememberPreviewUrl(threadRef, resolvedUrl);
      focusPreviewPage(runtimeTabId);
      return activeProfileId;
    }
    const result = await openPreviewSession({ openPreview: open, threadRef, url: resolvedUrl });
    if (result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      const error = squashAtomCommandFailure(result);
      if (isBrowserSettingsReadError(error)) {
        toastManager.add({
          type: "error",
          title: gt("Unable to open browser"),
          description: error.message,
        });
      }
    }
    return result._tag === "Success"
      ? (result.value.profileId ?? DEFAULT_BROWSER_PROFILE_ID)
      : null;
  };

  // Incognito visits stay out of the project's persisted history.
  const isHistoryProfile = (profileId: string | null) =>
    profileId !== null && profileId !== INCOGNITO_BROWSER_PROFILE_ID;

  const handleSubmitUrl = async (next: string) => {
    try {
      const resolved = resolveAddressBarInput(next, resolveSearchUrlTemplate(getClientSettings()));
      if (isHistoryProfile(await navigateToResolvedUrl(resolved))) {
        recordVisitForThread(threadRef, resolved);
      }
    } catch (error) {
      toastManager.add({
        type: "error",
        title: gt("Could not open this address"),
        description: isPreviewUrlNormalizationError(error)
          ? gt("Enter an http or https URL.")
          : (thrownErrorMessage(error, m) ?? gt("An error occurred.")),
      });
    }
  };

  const handleOpenServerUrl = async (next: string) => {
    try {
      const opensInServerBrowser =
        isServerTab ||
        !previewBridge ||
        (!snapshot && previewRuntimeFor(threadRef.environmentId) === "server");
      const resolved = opensInServerBrowser
        ? normalizePreviewUrl(next)
        : resolveDiscoveredServerUrl(threadRef.environmentId, next);
      if (isHistoryProfile(await navigateToResolvedUrl(resolved))) {
        recordVisitForThread(threadRef, next);
      }
    } catch (error) {
      toastManager.add({
        type: "error",
        title: gt("Could not open this address"),
        description: isPreviewUrlNormalizationError(error)
          ? gt("Enter an http or https URL.")
          : (thrownErrorMessage(error, m) ?? gt("An error occurred.")),
      });
    }
  };

  const handleRefresh = () => {
    if (isServerTab) serverSurfaceRef.current?.reload();
    else if (previewBridge && runtimeTabId) void previewBridge.refresh(runtimeTabId);
  };

  const handleStopLoading = () => {
    if (isServerTab) serverSurfaceRef.current?.stopLoading();
    else if (previewBridge && runtimeTabId) void previewBridge.stopLoading(runtimeTabId);
  };

  const adjustServerTab = async (change: Omit<PreviewAdjustInput, "threadId" | "tabId">) => {
    if (!tabId) return;
    const result = await adjust({
      environmentId: threadRef.environmentId,
      input: { threadId: threadRef.threadId, tabId, ...change },
    });
    if (result._tag === "Failure") {
      const error = squashAtomCommandFailure(result);
      toastManager.add({
        type: "error",
        title: gt("Unable to change the browser tab"),
        description: thrownErrorMessage(error, m) ?? gt("An error occurred."),
      });
      return;
    }
    updatePreviewServerSnapshot(threadRef, result.value);
  };

  const serverZoomFactor = snapshot?.zoomFactor ?? DEFAULT_PREVIEW_ZOOM_FACTOR;
  const stepServerZoom = (direction: -1 | 0 | 1) => {
    const index = PREVIEW_ZOOM_LEVELS.indexOf(serverZoomFactor);
    const next =
      direction === 0
        ? DEFAULT_PREVIEW_ZOOM_FACTOR
        : PREVIEW_ZOOM_LEVELS[
            Math.min(
              Math.max((index < 0 ? 7 : index) + direction, 0),
              PREVIEW_ZOOM_LEVELS.length - 1,
            )
          ]!;
    if (next !== serverZoomFactor) void adjustServerTab({ zoomFactor: next });
  };

  const canFindInPage =
    previewBridge !== null &&
    runtimeTabId !== null &&
    desktopOverlay !== null &&
    !isServerTab &&
    !showEmptyState &&
    !isUnreachable;
  const handleFind = () => {
    if (!canFindInPage) {
      toastManager.add({ type: "info", title: gt("Find on page isn't available for this page") });
      return;
    }
    setFind((previous) => ({ tabId: runtimeTabId, requestId: (previous?.requestId ?? 0) + 1 }));
  };

  // Otherwise focus falls to the body and the next find shortcut misses the preview.
  const closeFind = () => {
    setFind(null);
    if (runtimeTabId) focusPreviewPage(runtimeTabId);
  };

  const handleZoomIn = () => {
    if (serverOwnsRendering) stepServerZoom(1);
    else if (previewBridge && runtimeTabId) void previewBridge.zoomIn(runtimeTabId);
  };

  const handleZoomOut = () => {
    if (serverOwnsRendering) stepServerZoom(-1);
    else if (previewBridge && runtimeTabId) void previewBridge.zoomOut(runtimeTabId);
  };

  const handleResetZoom = () => {
    if (serverOwnsRendering) stepServerZoom(0);
    else if (previewBridge && runtimeTabId) void previewBridge.resetZoom(runtimeTabId);
  };

  const handleToggleDeviceToolbar = () => {
    if (!runtimeTabId || !tabId) return;
    const target = { threadRef, tabId, runtimeTabId };
    if (viewport._tag !== "fill") {
      void commitBrowserViewportChange(target, FILL_PREVIEW_VIEWPORT).catch(() => undefined);
      return;
    }

    void commitBrowserViewportChange(
      target,
      browserResponsiveViewportForToggle({
        defaults: browserDefaults,
        // Only BrowserSurfaceSlot publishes a store rect; streamed tabs measure their own box.
        panelRect: isServerTab
          ? (serverSurfaceBoxRef.current?.getBoundingClientRect() ?? null)
          : panelRect,
        zoomFactor: isServerTab ? serverZoomFactor : layoutZoomFactor,
      }),
    ).catch(() => undefined);
  };

  const handleBack = () => {
    if (isServerTab) serverSurfaceRef.current?.history(-1);
    else if (previewBridge && runtimeTabId) void previewBridge.goBack(runtimeTabId);
  };

  const handleForward = () => {
    if (isServerTab) serverSurfaceRef.current?.history(1);
    else if (previewBridge && runtimeTabId) void previewBridge.goForward(runtimeTabId);
  };

  const handleOpenInBrowser = () => {
    if (!localApi || !url) return;
    // Both desktop and server tabs address the environment's localhost; the system browser needs its own route there.
    const externalUrl = resolveExternalServerUrl(threadRef.environmentId, url);
    void localApi.shell.openExternal(externalUrl).catch(() => undefined);
  };

  const moveTarget = alternatePreviewRuntime(
    threadRef.environmentId,
    primaryEnvironmentId,
    serverBrowser,
    desktopLoadsLoopback,
    snapshot,
  );
  const moveLabel =
    moveTarget === "server"
      ? environmentLabel === null
        ? gt("Open in the environment's browser")
        : gt("Open in {environment}''s browser", { environment: environmentLabel })
      : gt("Open on this computer");
  const handleMoveTab = async () => {
    if (!moveTarget || !tabId || !snapshot) return;
    const result = await openPreviewSession({
      openPreview: open,
      threadRef,
      ...(url
        ? {
            url:
              moveTarget === "desktop"
                ? resolveDiscoveredServerUrl(threadRef.environmentId, url)
                : url,
          }
        : {}),
      viewport,
      ...(snapshot.profileId === undefined ? {} : { profileId: snapshot.profileId }),
      runtime: moveTarget,
    });
    if (result._tag === "Failure") {
      if (isAtomCommandInterrupted(result)) return;
      const error = squashAtomCommandFailure(result);
      toastManager.add({
        type: "error",
        title: gt("Unable to move the browser tab"),
        description: thrownErrorMessage(error, m) ?? gt("An error occurred."),
      });
      return;
    }
    useRightPanelStore.getState().openBrowser(threadRef, result.value.tabId);
    await closePreviewSession({ closePreview, snapshot, tabId, threadRef });
  };

  const handlePictureInPicture = () => {
    if (!tabId) return;
    if (miniPlayerTabId === tabId) {
      usePreviewMiniPlayerStore.getState().close(threadRef);
      return;
    }
    usePreviewMiniPlayerStore.getState().open(threadRef, browserMiniPlayerSource(tabId));
    useRightPanelStore.getState().close(threadRef);
  };

  const desktopCall = (op: ((tabId: string) => Promise<void>) | undefined) => () => {
    if (op && runtimeTabId) void op(runtimeTabId).catch(() => undefined);
  };
  const moreMenuActions: PreviewMoreMenuActions | null = serverOwnsRendering
    ? {
        hardReload: () => void adjustServerTab({ hardReload: true }),
        setColorScheme: (colorScheme) => void adjustServerTab({ colorScheme }),
        zoomIn: handleZoomIn,
        zoomOut: handleZoomOut,
        resetZoom: handleResetZoom,
        clearCookies: () => void adjustServerTab({ clear: "cookies" }),
        clearCache: () => void adjustServerTab({ clear: "cache" }),
        ...(nativeServerTab && previewBridge
          ? {
              openDevTools: desktopCall(previewBridge.openDevTools),
              toggleNativePictureInPicture: () => handleNativePictureInPicture(),
              ...(canFindInPage ? { find: handleFind } : {}),
            }
          : {}),
      }
    : previewBridge
      ? {
          hardReload: desktopCall(previewBridge.hardReload),
          setColorScheme: (colorScheme) => {
            if (runtimeTabId)
              void previewBridge?.setColorScheme(runtimeTabId, colorScheme).catch(() => undefined);
          },
          zoomIn: handleZoomIn,
          zoomOut: handleZoomOut,
          resetZoom: handleResetZoom,
          clearCookies: () =>
            void previewBridge
              ?.clearCookies(threadRef.environmentId, activeProfileId)
              .catch(() => undefined),
          clearCache: () =>
            void previewBridge
              ?.clearCache(threadRef.environmentId, activeProfileId)
              .catch(() => undefined),
          openDevTools: desktopCall(previewBridge.openDevTools),
          toggleNativePictureInPicture: () => handleNativePictureInPicture(),
          ...(canFindInPage ? { find: handleFind } : {}),
        }
      : null;

  const handleNativePictureInPicture = () => {
    if (!previewBridge || !runtimeTabId) return;
    const operation = desktopOverlay?.pictureInPicture
      ? previewBridge.pictureInPicture.close
      : previewBridge.pictureInPicture.open;
    void operation(runtimeTabId).catch((error) => {
      toastManager.add({
        type: "error",
        title: gt("Unable to update popped-out preview"),
        description: thrownErrorMessage(error, m) ?? gt("An error occurred."),
      });
    });
  };

  const handleCapture = (record: boolean) => {
    if (!previewBridge || !runtimeTabId || !tabId) return;
    const bridge = previewBridge;
    if (recordingRuntimeTabId) {
      void stopBrowserRecording(recordingRuntimeTabId).then(
        (artifact) => {
          if (!artifact) return;
          showRecordingSavedToast({
            artifactPath: artifact.path,
            bridge,
            labels: {
              saved: gt("Recording saved"),
              reveal: revealInFileExplorerLabel(navigator.platform, messages),
              copyPath: gt("Copy path"),
              copied: gt("Copied!"),
              copyPathErrorTitle: gt("Unable to copy recording path"),
              clipboardUnavailable: gt("Clipboard API unavailable."),
              fallbackError: gt("An error occurred."),
            },
          });
        },
        (error) => {
          toastManager.add({
            type: "error",
            title: gt("Unable to stop recording"),
            description: thrownErrorMessage(error, m) ?? gt("An error occurred."),
          });
        },
      );
      return;
    }
    if (record) {
      void startBrowserRecording(runtimeTabId, threadRef, tabId).catch((error) => {
        const description = thrownErrorMessage(error, m) ?? gt("An error occurred.");
        if (isBrowserRecordingStartCancelledError(error)) return;
        toastManager.add({
          type: "error",
          title: gt("Unable to start recording"),
          description,
        });
      });
      return;
    }
    void bridge.captureScreenshot(runtimeTabId).then(
      (artifact) => {
        showScreenshotSavedToast({
          artifactPath: artifact.path,
          bridge,
          labels: {
            saved: gt("Screenshot saved"),
            reveal: revealInFileExplorerLabel(navigator.platform, messages),
            copyImage: gt("Copy image"),
            copyPath: gt("Copy path"),
            copied: gt("Copied!"),
            copyPathErrorTitle: gt("Unable to copy screenshot path"),
            copyImageErrorTitle: gt("Unable to copy screenshot"),
            clipboardUnavailable: gt("Clipboard API unavailable."),
            fallbackError: gt("An error occurred."),
          },
        });
      },
      (error) => {
        toastManager.add({
          type: "error",
          title: gt("Unable to capture screenshot"),
          description: thrownErrorMessage(error, m) ?? gt("An error occurred."),
        });
      },
    );
  };

  const handleToggleDiagnostics = () => {
    const next = !includeDiagnostics;
    includeDiagnosticsRef.current = next;
    setPreviewDiagnosticsEnabled(threadRef, next);
  };

  const cancelActivePick = () => {
    const active = pickActiveRef.current;
    if (!active) return;
    active.cancelled = true;
    pickActiveRef.current = null;
    remoteVoiceNoteRef.current = "";
    setPickActive(false);
    setAnnotationVoice(null);
    setRemotePickSessionId(null);
    if (active.mode === "remote") {
      void cancelPickElementRpc({
        environmentId: threadRef.environmentId,
        input: { threadId: threadRef.threadId, tabId: PreviewTabId.make(active.tabId) },
      });
    } else if (previewBridge && active.runtimeTabId) {
      void previewBridge.cancelPickElement(active.runtimeTabId).catch(() => undefined);
    }
  };

  const commitPickedAnnotation = async (
    result: PreviewAnnotationSubmissionResult,
    voiceComment?: string,
  ) => {
    const { annotation: rawPicked, submission, screenshotFailed = false } = result;
    const picked = preparePreviewAnnotation(rawPicked, {
      includeDiagnostics: includeDiagnosticsRef.current,
      ...(voiceComment !== undefined ? { voiceComment } : {}),
    });
    // Send annotations even if the optional crop fails or stalls; drop failed screenshots so prompts cannot
    // claim an attachment.
    const capture = capturePreviewAnnotationScreenshot(picked);
    const cropDropped = screenshotFailed || capture.status === "failed";
    const annotation = capture.status === "failed" ? { ...picked, screenshot: null } : picked;
    if (capture.status === "captured") await readComposerImageBytes(capture.file);
    addPreviewAnnotation(threadRef, annotation);
    if (cropDropped) {
      toastManager.add(
        stackedThreadToast({
          type: "error",
          title: gt("Could not capture the picked element"),
          description: gt("The annotation was kept without the screenshot."),
        }),
      );
    }
    const screenshotFile = capture.status === "captured" ? capture.file : null;
    const image =
      screenshotFile && annotation.screenshot
        ? ({
            type: "image",
            id: annotation.id,
            name: screenshotFile.name,
            mimeType: screenshotFile.type,
            sizeBytes: screenshotFile.size,
            previewUrl: annotation.screenshot.dataUrl,
            file: screenshotFile,
          } satisfies ComposerImageAttachment)
        : null;
    if (image) {
      addImage(threadRef, image);
    }
    if (
      submission === "send" &&
      readEnvironmentScope(threadRef.environmentId, AuthOrchestrationOperateScope)
    ) {
      onSendAnnotation?.(annotation, image);
    }
  };

  const handlePickElement = () => {
    if (pickActiveRef.current) {
      cancelActivePick();
      return;
    }
    if (!tabId) return;
    const remotePick = isServerTab;
    if (!remotePick && (!previewBridge || !runtimeTabId)) return;
    // Capture app focus before main moves it into guest webContents.
    const previouslyFocused =
      typeof document !== "undefined" ? (document.activeElement as HTMLElement | null) : null;
    const pickRequest = {
      cancelled: false,
      mode: remotePick ? ("remote" as const) : ("desktop" as const),
      tabId,
      runtimeTabId,
    };
    pickActiveRef.current = pickRequest;
    setPickActive(true);
    const finishPick = (submitted: boolean) => {
      const isCurrentPick = pickActiveRef.current === pickRequest;
      if (isCurrentPick) {
        pickActiveRef.current = null;
        remoteVoiceNoteRef.current = "";
        setPickActive(false);
        setAnnotationVoice(null);
        setRemotePickSessionId(null);
      }
      if (
        (isCurrentPick || submitted) &&
        previouslyFocused &&
        previouslyFocused.isConnected &&
        typeof previouslyFocused.focus === "function"
      ) {
        try {
          previouslyFocused.focus({ preventScroll: true });
        } catch {}
      }
    };
    if (remotePick) {
      remoteVoiceNoteRef.current = "";
      setRemotePickSessionId(randomUUID());
      void settlePromise(() =>
        runElementPick(async (markSubmitted) => {
          const rpcResult = await pickElementRpc({
            environmentId: threadRef.environmentId,
            input: { threadId: threadRef.threadId, tabId: PreviewTabId.make(tabId) },
          });
          if (pickRequest.cancelled) return;
          if (rpcResult._tag === "Failure") {
            if (!isAtomCommandInterrupted(rpcResult)) {
              const error = squashAtomCommandFailure(rpcResult);
              toastManager.add({
                type: "error",
                title: gt("Could not annotate preview"),
                description: thrownErrorMessage(error, m) ?? gt("An error occurred."),
              });
            }
            return;
          }
          const result = rpcResult.value;
          if (!result || pickRequest.cancelled) return;
          const voiceComment = remoteVoiceNoteRef.current;
          if (pickActiveRef.current === pickRequest) {
            pickActiveRef.current = null;
            remoteVoiceNoteRef.current = "";
            setPickActive(false);
            setRemotePickSessionId(null);
            markSubmitted();
          }
          await commitPickedAnnotation(result, voiceComment);
        }, finishPick),
      );
      return;
    }
    // The guest learns only the dictation chords, never the whole keybinding config.
    const voice: DesktopPreviewAnnotationVoiceConfig = {
      sessionId: randomUUID(),
      shortcuts: effectiveShortcutsForCommand(keybindings, "composer.dictation", {
        context: { previewFocus: true, previewOpen: true, editableFocus: true },
      }),
    };
    setAnnotationVoice(voice);
    const bridge = previewBridge!;
    const activeRuntimeTabId = runtimeTabId!;
    void settlePromise(() =>
      runElementPick(async (markSubmitted) => {
        await bridge.setAnnotationSendEnabled(
          activeRuntimeTabId,
          Boolean(onSendAnnotation) &&
            readEnvironmentScope(threadRef.environmentId, AuthOrchestrationOperateScope),
        );
        if (pickRequest.cancelled) return;
        // Main's WebContents.focus() cannot move the embedder's DOM focus into a guest, so key
        // presses would stay in the app; only focusing the <webview> element hands them to the page.
        focusPreviewWebview(activeRuntimeTabId);
        const result = await bridge.pickElement(activeRuntimeTabId, voice);
        if (!result || pickRequest.cancelled) return;
        // The accepted pick must survive further clicks, tab changes, and unmount; stop cancellation here.
        if (pickActiveRef.current === pickRequest) {
          pickActiveRef.current = null;
          setPickActive(false);
          setAnnotationVoice(null);
          markSubmitted();
        }
        await commitPickedAnnotation(result);
      }, finishPick),
    );
  };

  useEffect(() => {
    if (!pickActive || isServerTab || !previewBridge || !runtimeTabId) return;
    void previewBridge
      .setAnnotationSendEnabled(runtimeTabId, canSendAnnotation)
      .catch(() => undefined);
  }, [canSendAnnotation, isServerTab, pickActive, runtimeTabId]);

  const cancelPickOnTabChange = useEffectEvent((activeRuntimeTabId: string | null) => {
    if (pickActiveRef.current?.runtimeTabId !== activeRuntimeTabId) return;
    cancelActivePick();
  });
  useEffect(() => {
    return () => {
      cancelPickOnTabChange(runtimeTabId);
    };
  }, [runtimeTabId]);

  // Subscribe only while visible; ChatView always owns URL-aware toggle-panel handling.
  const onPreviewAction = useEffectEvent(
    (action: Parameters<Parameters<typeof subscribePreviewAction>[0]>[0]) => {
      switch (action) {
        case "refresh":
          handleRefresh();
          return;
        case "back":
          handleBack();
          return;
        case "forward":
          handleForward();
          return;
        case "focus-url":
          urlInputRef.current?.focus();
          return;
        case "zoom-in":
          handleZoomIn();
          return;
        case "zoom-out":
          handleZoomOut();
          return;
        case "reset-zoom":
          handleResetZoom();
          return;
        case "find":
          handleFind();
          return;
        case "toggle-panel":
          return;
      }
    },
  );
  useEffect(() => {
    if (!visible) return;
    const unsubscribeAction = subscribePreviewAction((action) => onPreviewAction(action));
    // A focused page swallows its own keydowns, so the desktop forwards these
    // shortcuts from the guest as menu actions instead.
    const unsubscribeMenu = window.desktopBridge?.onMenuAction((action) => {
      if (action === "preview.focusUrl") onPreviewAction("focus-url");
      if (action === "preview.zoomIn") onPreviewAction("zoom-in");
      if (action === "preview.zoomOut") onPreviewAction("zoom-out");
      if (action === "preview.resetZoom") onPreviewAction("reset-zoom");
      if (action === "preview.find") onPreviewAction("find");
    });
    return () => {
      unsubscribeAction();
      unsubscribeMenu?.();
    };
  }, [visible]);

  return (
    <div
      className="flex min-h-0 flex-1 flex-col bg-background"
      data-thread-key={scopedThreadKey(threadRef)}
      data-preview-view
    >
      {pickActive && runtimeTabId && annotationVoice ? (
        <PreviewAnnotationSpeech
          key={annotationVoice.sessionId}
          threadRef={threadRef}
          tabId={runtimeTabId}
          config={annotationVoice}
          keybindings={keybindings}
        />
      ) : null}
      <PreviewChromeRow
        url={url}
        loading={loading || serverStreamPending}
        canGoBack={canGoBack && !serverInputDisabled}
        canGoForward={canGoForward && !serverInputDisabled}
        refreshDisabled={refreshDisabled || serverInputDisabled}
        inputDisabled={serverInputDisabled}
        urlInputRef={urlInputRef}
        onBack={handleBack}
        onForward={handleForward}
        onRefresh={handleRefresh}
        onStopLoading={handleStopLoading}
        onSubmit={(next) => void handleSubmitUrl(next)}
        onOpenInBrowser={tabId ? handleOpenInBrowser : undefined}
        onCapture={previewBridge && tabId && !isServerTab ? handleCapture : undefined}
        captureDisabled={!desktopOverlay || isUnreachable}
        recording={recordingRuntimeTabId !== null}
        onPictureInPicture={
          tabId && (isServerTab || previewBridge) ? handlePictureInPicture : undefined
        }
        pictureInPicture={miniPlayerTabId === tabId}
        pictureInPictureDisabled={
          isUnreachable || (!isServerTab && !desktopOverlay?.hasWebContents)
        }
        onPickElement={tabId && (isServerTab || previewBridge) ? handlePickElement : undefined}
        pickActive={pickActive}
        pickDisabled={!tabId || isUnreachable || (isServerTab && showEmptyState)}
        pickDisabledReason={
          isUnreachable
            ? gt("Page didn't load. Pick is unavailable until the page renders")
            : undefined
        }
        includeDiagnostics={includeDiagnostics}
        onToggleDiagnostics={handleToggleDiagnostics}
        leadingActions={
          activeProfileId !== browserDefaults.profileId ? (
            <Tooltip>
              <TooltipTrigger render={<Badge variant="outline" className="max-w-28 shrink-0" />}>
                <span className="truncate">{activeProfileName}</span>
              </TooltipTrigger>
              <TooltipPopup side="top">{activeProfileName}</TooltipPopup>
            </Tooltip>
          ) : null
        }
        trailingActions={
          moreMenuActions ? (
            <PreviewMoreMenu
              enabled={
                runtimeTabId !== null &&
                (serverOwnsRendering || (desktopOverlay?.hasWebContents ?? false))
              }
              actions={moreMenuActions}
              {...(moveTarget
                ? { move: { label: moveLabel, onMove: () => void handleMoveTab() } }
                : {})}
              profileName={activeProfileName}
              findShortcutLabel={shortcutLabelForCommand(keybindings, "preview.find", {
                context: { previewFocus: true },
              })}
              zoomFactor={
                serverOwnsRendering ? serverZoomFactor : (desktopOverlay?.zoomFactor ?? 1)
              }
              colorScheme={
                serverOwnsRendering
                  ? (snapshot?.colorScheme ?? "system")
                  : (desktopOverlay?.colorScheme ?? "system")
              }
              deviceToolbarVisible={viewport._tag !== "fill"}
              onToggleDeviceToolbar={handleToggleDeviceToolbar}
              nativePictureInPicture={desktopOverlay?.pictureInPicture ?? false}
            />
          ) : null
        }
      />

      {pickActive && isServerTab && snapshot && remotePickSessionId ? (
        <PreviewRemotePickBar
          key={remotePickSessionId}
          threadRef={threadRef}
          tabId={snapshot.tabId}
          sessionId={remotePickSessionId}
          keybindings={keybindings}
          includeDiagnostics={includeDiagnostics}
          onToggleDiagnostics={handleToggleDiagnostics}
          onVoiceDraftChange={(text) => {
            remoteVoiceNoteRef.current = text;
          }}
          onCancel={cancelActivePick}
        />
      ) : null}

      <div ref={serverBodyRef} className="relative min-h-0 flex-1 overflow-hidden">
        {runtimeTabId && snapshot && isServerTab ? (
          <>
            {viewport._tag !== "fill" && !showEmptyState && !isUnreachable ? (
              <div className="absolute inset-x-0 top-0 z-10">
                <BrowserDeviceToolbar
                  setting={viewport}
                  width={serverToolbarWidth}
                  aspectRatio={serverAspectRatioLocked ? viewport.width / viewport.height : null}
                  onAspectRatioChange={(ratio) => setServerAspectRatioLocked(ratio !== null)}
                  onChange={(setting) =>
                    commitBrowserViewportChange(
                      { threadRef, tabId: snapshot.tabId, runtimeTabId },
                      setting,
                    )
                  }
                />
              </div>
            ) : null}
            <div
              ref={serverSurfaceBoxRef}
              className={cn(
                "absolute inset-x-0 bottom-0",
                (showEmptyState || isUnreachable) && "invisible",
              )}
              style={{ top: viewport._tag !== "fill" ? BROWSER_DEVICE_TOOLBAR_HEIGHT : 0 }}
            >
              <ServerBrowserSurface
                key={runtimeTabId}
                ref={serverSurfaceRef}
                environmentId={threadRef.environmentId}
                threadId={threadRef.threadId}
                tabId={snapshot.tabId}
                pdfUrl={
                  navStatus._tag === "Success"
                    ? previewPdfAssetUrl(url, environmentHttpBaseUrl)
                    : null
                }
                visible={visible}
                onFirstFrame={() => setServerStreamSettledTabId(runtimeTabId)}
                onNoFrames={() => setServerStreamSettledTabId(runtimeTabId)}
                onControl={(control) =>
                  setServerControlledTabId(control?.controller === "you" ? runtimeTabId : null)
                }
                onPopup={(popupTabId) => showPreviewPopup(threadRef, popupTabId, "panel")}
                // Stays connected under the empty state so a URL picked there reaches the page.
                className="absolute inset-0 h-full w-full"
              />
            </div>
          </>
        ) : runtimeTabId && snapshot && !showEmptyState ? (
          previewBridge ? (
            <BrowserSurfaceSlot
              key={runtimeTabId}
              tabId={runtimeTabId}
              visible={visible && !isUnreachable}
              className="absolute inset-0 h-full w-full"
            />
          ) : (
            <div className="flex h-full items-center justify-center p-8 text-center">
              <p className="max-w-sm text-sm text-muted-foreground">
                <T>This tab is open in the Co-op Code desktop app.</T>
              </p>
            </div>
          )
        ) : null}
        {showEmptyState ? (
          <PreviewEmptyState
            threadRef={threadRef}
            environmentId={threadRef.environmentId}
            configuredUrls={configuredUrls}
            recentEntries={recentHistoryEntries}
            onRemoveRecent={(url) => removeUrlForThread(threadRef, url)}
            onOpenUrl={(next) => void handleOpenServerUrl(next)}
          />
        ) : null}
        {snapshot && desktopOverlay ? (
          <ZoomIndicator zoomFactor={desktopOverlay.zoomFactor} />
        ) : null}
        {runtimeTabId &&
        desktopOverlay &&
        !showEmptyState &&
        !isUnreachable &&
        !activeRecordingTabIds.has(runtimeTabId) ? (
          <AgentBrowserCursor
            tabId={runtimeTabId}
            zoomFactor={layoutZoomFactor}
            controller={controller}
          />
        ) : null}
        {find && canFindInPage && find.tabId === runtimeTabId ? (
          <PreviewFindBar
            key={find.tabId}
            tabId={find.tabId}
            focusRequestId={find.requestId}
            onClose={closeFind}
          />
        ) : null}
        {navStatus._tag === "LoadFailed" && navStatus.download ? (
          <div className="absolute inset-0 z-10 bg-background">
            <ServerTabFileNotShown
              threadRef={threadRef}
              tabId={snapshot?.tabId ?? ""}
              url={navStatus.url}
              download={navStatus.download}
            />
          </div>
        ) : navStatus._tag === "LoadFailed" ? (
          <div className="absolute inset-0 z-10 bg-background">
            <PreviewUnreachable
              url={navStatus.url}
              code={navStatus.code}
              description={navStatus.description}
              onReload={handleRefresh}
              {...(moveTarget === "server"
                ? { move: { label: moveLabel, onMove: () => void handleMoveTab() } }
                : {})}
            />
          </div>
        ) : null}
      </div>
    </div>
  );
}
