import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import { workspaceAreaProps } from "../lib/workspaceFocus";
import { useAtomMount, useAtomValue } from "@effect/atom-react";
import { msg, T, useGT, useMessages } from "gt-react";
import { m } from "../i18n/messages";
import {
  isAtomCommandInterrupted,
  executeAtomQuery,
  squashAtomCommandFailure,
} from "@coop-code/client-runtime/state/runtime";
import {
  INITIAL_TERMINAL_OUTPUT_CURSOR,
  isDismissibleTerminalActivity,
  readTerminalOutputUpdate,
  resolveEffectiveTerminalActivity,
  type TerminalOutputCursor,
  type TerminalOutputUpdate,
  type TerminalSessionState,
} from "@coop-code/client-runtime/state/terminal";
import {
  Plus,
  Square,
  SquareSplitHorizontal,
  SquareSplitVertical,
  TerminalSquare,
  Trash2,
} from "lucide-react";
import {
  AuthPreviewOperateScope,
  AuthFilesystemReadScope,
  AuthOrchestrationOperateScope,
  AuthTerminalOperateScope,
  type ContextMenuItem,
  type ProviderInstanceId,
  type ResolvedKeybindingsConfig,
  type ScopedThreadRef,
  type TerminalActivity,
  type ThreadId,
} from "@coop-code/contracts";
import { getTerminalLabel } from "@coop-code/shared/terminalLabelsCopy";
import * as Schema from "effect/Schema";
import { AsyncResult } from "effect/reactivity";
import {
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  useEffect,
  useContext,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { Popover, PopoverPopup, PopoverTrigger } from "~/components/ui/popover";
import { Button } from "~/components/ui/button";
import { PanelTabCloseButton } from "~/components/ui/panel-tab-close-button";
import { stackedThreadToast, toastManager } from "~/components/ui/toast";
import { readTextFromClipboard, writeTextToClipboard } from "~/hooks/useCopyToClipboard";
import { cn } from "~/lib/utils";
import { type TerminalContextSelection } from "~/lib/terminalContext";
import {
  GhosttyTerminalSurface,
  type GhosttyTerminalSurfaceOptions,
} from "~/terminal/ghostty/surface";
import { terminalThemeFromApp } from "~/terminal/terminalTheme";
import { useOpenInPreferredEditor } from "../editorPreferences";
import { isTerminalUrl, resolveTerminalLinkTarget } from "../terminal-links";
import {
  isDiffToggleShortcut,
  isTerminalClearShortcut,
  isTerminalNewShortcut,
  isTerminalSplitShortcut,
  isTerminalSplitVerticalShortcut,
  isTerminalToggleShortcut,
  isThreadNavigationShortcut,
  terminalDeleteShortcutData,
  terminalNavigationShortcutData,
} from "../keybindings";
import {
  DEFAULT_THREAD_TERMINAL_HEIGHT,
  MAX_TERMINALS_PER_GROUP,
  type ThreadTerminalGroup,
} from "../types";
import { readLocalApi } from "~/localApi";
import { confirmTerminalClose } from "~/lib/terminalCloseConfirm";
import { useClientSettings } from "../hooks/useSettings";
import { getFileMetadataQueryAtom } from "../hooks/useFileMetadata";
import { FileMetadataThreadContext } from "../hooks/FileMetadataThreadProvider";
import { useLocalStorage } from "../hooks/useLocalStorage";
import { attachedTerminalSessionAtom } from "../state/terminalSessions";
import { appAtomRegistry } from "../rpc/atomRegistry";
import { serverEnvironment } from "../state/server";
import { previewEnvironment } from "../state/preview";
import { readEnvironmentScope } from "../state/session";
import { terminalEnvironment } from "../state/terminal";
import { useEnvironmentScope } from "../state/session";
import { openTerminalLinkInPreview } from "./preview/openTerminalLinkInPreview";
import { terminalInputWriter } from "./terminal/terminalInputWriter";
import { useAtomCommand } from "../state/use-atom-command";
import { preventTerminalCloseShortcut } from "../lib/terminalCloseShortcut";
import { subscribeDocumentReturn } from "../lib/documentActivity";
import { observeResize } from "../lib/observeResize";
import { useTerminalUiStateStore } from "../terminalUiStateStore";
import { TerminalActivityDot } from "./terminal/SidebarTerminalIndicator";
import { threadShortcutContext } from "./Sidebar.logic";
import {
  consumePendingTerminalFocus,
  focusTerminal,
  focusTerminalViewport,
  registerTerminalFocusTarget,
} from "../lib/terminalFocus";
import {
  resolveTerminalFontPreference,
  resolveTerminalFontSizePreference,
  TYPOGRAPHY_ADVANCED_STORAGE_KEY,
} from "../appearanceFonts";

const MIN_DRAWER_HEIGHT = 180;
const MAX_DRAWER_HEIGHT_RATIO = 0.75;

interface DrawerLayout {
  viewportHeight: number;
  chatColumnHeight?: number;
  headerHeight?: number;
  composerHeight?: number;
}

function resolveTerminalDrawerMaxHeight(input: DrawerLayout): number {
  const windowCap = Math.max(
    MIN_DRAWER_HEIGHT,
    Math.floor(input.viewportHeight * MAX_DRAWER_HEIGHT_RATIO),
  );
  if (input.chatColumnHeight === undefined) return windowCap;
  // The composer overlays the timeline, so flex layout cannot reserve its
  // height; without this cap a tall drawer pushes it into the header.
  return Math.min(
    windowCap,
    Math.max(0, input.chatColumnHeight - (input.headerHeight ?? 0) - (input.composerHeight ?? 0)),
  );
}

const DRAG_HEIGHT_PROPERTY = "--terminal-drawer-drag-height";

function clampDrawerHeight(height: number, maxHeight: number): number {
  const safeHeight = Number.isFinite(height) ? height : DEFAULT_THREAD_TERMINAL_HEIGHT;
  return Math.min(Math.max(Math.round(safeHeight), MIN_DRAWER_HEIGHT), maxHeight);
}

function chatColumnOf(drawer: HTMLElement | null): HTMLElement | null {
  return drawer?.closest<HTMLElement>("[data-chat-column]") ?? null;
}

function readDrawerLayout(column: HTMLElement | null): Omit<DrawerLayout, "composerHeight"> {
  const viewportHeight = typeof window === "undefined" ? 0 : window.innerHeight;
  if (!column) return { viewportHeight };
  return {
    viewportHeight,
    chatColumnHeight: column.clientHeight,
    headerHeight: column.querySelector<HTMLElement>("[data-chat-header]")?.offsetHeight ?? 0,
  };
}

function writeSystemMessage(
  terminal: Pick<GhosttyTerminalSurface, "write">,
  message: string,
): void {
  terminal.write(`\r\n[terminal] ${message}\r\n`);
}

export function writeTerminalOutputUpdate(
  terminal: Pick<GhosttyTerminalSurface, "resetAndWrite" | "write">,
  update: TerminalOutputUpdate,
): void {
  if (update.type === "reset") {
    terminal.resetAndWrite(update.data);
  } else if (update.type === "append") {
    terminal.write(update.data);
  }
}

// Avoid formatting unbounded scrollback selections on every output update.
const MAX_COMPARED_SELECTION_CELLS = 3_000;

export function synchronizeTerminalOutput(
  terminal: Pick<
    GhosttyTerminalSurface,
    "resetAndWrite" | "write" | "getSelection" | "getSelectionCellCount" | "clearSelection"
  >,
  session: Pick<TerminalSessionState, "output" | "version">,
  cursor: TerminalOutputCursor,
): TerminalOutputCursor {
  if (session.version === 0) return cursor;
  const update = readTerminalOutputUpdate(session.output, cursor);
  if (update.type === "none") return update.cursor;
  const cells = terminal.getSelectionCellCount();
  const compared = cells <= MAX_COMPARED_SELECTION_CELLS;
  const selection = cells > 0 && compared ? terminal.getSelection() : "";
  writeTerminalOutputUpdate(terminal, update);
  if (!compared || (cells > 0 && terminal.getSelection() !== selection)) {
    terminal.clearSelection({ source: "output" });
  }
  return update.cursor;
}

/** Writes what changed between two session notifications: new output, then the error, again after a reset. */
export function synchronizeTerminalSession(
  terminal: Parameters<typeof synchronizeTerminalOutput>[0],
  previous: Pick<TerminalSessionState, "output" | "version" | "error">,
  session: Pick<TerminalSessionState, "output" | "version" | "error">,
  cursor: TerminalOutputCursor,
): TerminalOutputCursor {
  const nextCursor =
    session.version === previous.version && session.output === previous.output
      ? cursor
      : synchronizeTerminalOutput(terminal, session, cursor);
  // An attach failure can change only the error, keeping the last buffer.
  if (
    session.error !== null &&
    (session.error !== previous.error ||
      nextCursor.generation !== cursor.generation ||
      nextCursor.resetVersion !== cursor.resetVersion)
  ) {
    writeSystemMessage(terminal, session.error);
  }
  return nextCursor;
}

// Read visibility when WASM finishes loading, not when setup starts.
function withLiveVisibility(
  visibleRef: { readonly current: boolean },
  options: Omit<GhosttyTerminalSurfaceOptions, "visible">,
): GhosttyTerminalSurfaceOptions {
  return {
    ...options,
    get visible() {
      return visibleRef.current;
    },
  };
}

function runtimeEnvSignature(runtimeEnv: Record<string, string> | undefined): string {
  if (!runtimeEnv) return "";
  return JSON.stringify(
    Object.entries(runtimeEnv)
      .filter(([key, value]) => key.length > 0 && typeof value === "string")
      .sort(([leftKey], [rightKey]) => leftKey.localeCompare(rightKey)),
  );
}

function terminalFontOptions(family: string, size: number): { family?: string; size: number } {
  const trimmed = family.trim();
  return trimmed.length > 0 ? { family: trimmed, size } : { size };
}

function terminalSelectionLineRange(position: { start: { y: number }; end: { y: number } }): {
  lineStart: number;
  lineEnd: number;
} {
  const lineStart = position.start.y + 1;
  return {
    lineStart,
    lineEnd: Math.max(lineStart, position.end.y + 1),
  };
}

export type TerminalContextMenuAction =
  | "add-to-chat"
  | "copy"
  | "paste"
  | "select-all"
  | "scroll-to-bottom";

function terminalSelectionMenuItems(options?: {
  canAddToChat?: boolean;
}): ContextMenuItem<"add-to-chat" | "copy">[] {
  return [
    ...(options?.canAddToChat === false
      ? []
      : ([
          { id: "add-to-chat", label: m(msg("Add to chat")) },
        ] satisfies ContextMenuItem<"add-to-chat">[])),
    { id: "copy", label: m(msg("Copy")) },
  ];
}

function terminalContextMenuItems(options: {
  hasSelection: boolean;
  canAddToChat?: boolean;
  readOnly?: boolean;
}): ContextMenuItem<TerminalContextMenuAction>[] {
  const { hasSelection, canAddToChat = true } = options;
  return [
    ...terminalSelectionMenuItems({ canAddToChat }).map((item) => ({
      ...item,
      disabled: !hasSelection,
    })),
    { id: "paste", label: m(msg("Paste")), ...(options.readOnly ? { disabled: true } : {}) },
    { id: "select-all", label: m(msg("Select all", { $context: "select all terminal text" })) },
    { id: "scroll-to-bottom", label: m(msg("Jump to latest")) },
  ];
}

/**
 * A writable session's output generation. A new one is a fresh PTY (or a
 * reconnect) that has not seen the surface's grid yet.
 */
function writableSessionGeneration(
  session: TerminalSessionState,
  canOperate: boolean,
): number | null {
  return canOperate && session.version > 0 && session.status === "running"
    ? session.output.generation
    : null;
}

interface AsyncTerminalMountLifecycle {
  readonly isCancelled: () => boolean;
  readonly setSetupTerminal: (terminal: GhosttyTerminalSurface | null) => void;
  readonly addCleanup: (cleanup: () => void) => void;
  readonly takeCleanups: () => Array<() => void>;
}

function mountAsyncTerminalSurface(input: {
  readonly setup: (lifecycle: AsyncTerminalMountLifecycle) => Promise<(() => void) | null>;
  readonly clearTerminalRefIfCurrent: (terminal: GhosttyTerminalSurface | null) => void;
  readonly onSetupError: (error: unknown) => void;
  readonly onDispose: (runTeardown: () => void) => void;
}): () => void {
  let cancelled = false;
  let teardown: (() => void) | null = null;
  let setupTerminal: GhosttyTerminalSurface | null = null;
  let setupCleanups: Array<() => void> = [];

  void input
    .setup({
      isCancelled: () => cancelled,
      setSetupTerminal: (terminal) => {
        setupTerminal = terminal;
      },
      addCleanup: (cleanup) => {
        setupCleanups.push(cleanup);
      },
      takeCleanups: () => {
        const cleanups = setupCleanups;
        setupCleanups = [];
        setupTerminal = null;
        return cleanups;
      },
    })
    .then((nextTeardown) => {
      if (cancelled) {
        nextTeardown?.();
        return;
      }
      teardown = nextTeardown;
    })
    .catch((error: unknown) => {
      for (const cleanup of setupCleanups.toReversed()) cleanup();
      setupCleanups = [];
      input.clearTerminalRefIfCurrent(setupTerminal);
      setupTerminal?.dispose();
      setupTerminal = null;
      if (cancelled) return;
      input.onSetupError(error);
    });

  return () => {
    cancelled = true;
    input.onDispose(() => {
      teardown?.();
    });
  };
}

function observeTerminalSession(input: {
  readonly initialSession: TerminalSessionState;
  readonly subscribe: (listener: (session: TerminalSessionState) => void) => () => void;
  readonly hasWriteAccess: () => boolean;
  readonly terminal: GhosttyTerminalSurface;
  readonly synchronizeStatus: (
    terminal: GhosttyTerminalSurface,
    status: TerminalSessionState["status"],
    version: number,
  ) => void;
  readonly outputCursorRef: { current: TerminalOutputCursor };
}): () => void {
  let previousSession = input.initialSession;
  let resizeGeneration = writableSessionGeneration(input.initialSession, input.hasWriteAccess());
  return input.subscribe((session) => {
    const nextResizeGeneration = writableSessionGeneration(session, input.hasWriteAccess());
    if (nextResizeGeneration !== resizeGeneration) {
      resizeGeneration = nextResizeGeneration;
      // The first fit can precede authorization/attach; replay the grid for each writable session, including
      // reconnects.
      if (nextResizeGeneration !== null) input.terminal.resendSize();
    }
    const previous = previousSession;
    previousSession = session;
    input.terminal.setSharedGrid(session.grid);
    input.synchronizeStatus(input.terminal, session.status, session.version);
    input.outputCursorRef.current = synchronizeTerminalSession(
      input.terminal,
      previous,
      session,
      input.outputCursorRef.current,
    );
  });
}

function createOnceTerminalReporter(
  isActive: () => boolean,
  terminal: GhosttyTerminalSurface,
): (message: string) => void {
  let reported = false;
  return (message: string) => {
    if (reported || !isActive()) return;
    reported = true;
    writeSystemMessage(terminal, message);
  };
}

export function shouldHandleTerminalExit(
  current: TerminalSessionState["status"],
  synchronized: TerminalSessionState["status"],
  alreadyHandled: boolean,
  version: number,
): boolean {
  return (
    version > 0 &&
    (current === "closed" || current === "exited") &&
    current !== synchronized &&
    !alreadyHandled
  );
}

function observeTerminalActivity(
  atom: ReturnType<typeof attachedTerminalSessionAtom>,
  listener: (session: TerminalSessionState) => void,
): () => void {
  let previous = appAtomRegistry.get(atom);
  listener(previous);
  return appAtomRegistry.subscribe(atom, (session) => {
    // Don't read DOM focus or write to a persisted store on each stdout chunk.
    const changed =
      session.activity !== previous.activity ||
      session.status !== previous.status ||
      session.activityRevision !== previous.activityRevision ||
      (session.activityRevision === undefined && session.updatedAt !== previous.updatedAt);
    previous = session;
    if (changed) listener(session);
  });
}

function isTerminalViewportActivelyFocused(mount: HTMLElement | null, visible: boolean): boolean {
  if (!visible || !mount) return false;
  const doc = mount.ownerDocument;
  if (doc.visibilityState !== "visible" || !doc.hasFocus()) return false;
  const activeElement = doc.activeElement;
  return activeElement !== null && mount.contains(activeElement);
}

interface TerminalViewportProps {
  advancedTypography: boolean;
  threadRef: ScopedThreadRef;
  threadId: ThreadId;
  terminalId: string;
  terminalLabel: string;
  cwd: string;
  worktreePath?: string | null;
  runtimeEnv?: Record<string, string>;
  providerInstanceId?: ProviderInstanceId;
  onSessionExited: () => void;
  onAddTerminalContext?: (selection: TerminalContextSelection) => void;
  /** Focuses the viewport when it mounts; otherwise focus arrives through `focusTerminal`. */
  autoFocus?: boolean;
  visible: boolean;
  keybindings: ResolvedKeybindingsConfig;
}

interface TerminalLaunchLocation {
  readonly cwd: string;
  readonly worktreePath?: string | null;
  readonly runtimeEnv?: Record<string, string>;
}

export function TerminalViewport(props: TerminalViewportProps) {
  const sessionKey = JSON.stringify([
    props.threadRef.environmentId,
    props.threadId,
    props.terminalId,
    props.cwd,
    props.worktreePath ?? null,
    runtimeEnvSignature(props.runtimeEnv),
  ]);
  return <TerminalSessionViewport key={sessionKey} {...props} />;
}

function TerminalSessionViewport({
  advancedTypography,
  threadRef,
  threadId,
  terminalId,
  terminalLabel,
  cwd,
  worktreePath,
  runtimeEnv,
  providerInstanceId,
  onSessionExited,
  onAddTerminalContext,
  autoFocus = false,
  visible,
  keybindings,
}: TerminalViewportProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const autoFocusedRef = useRef(false);
  const terminalRef = useRef<GhosttyTerminalSurface | null>(null);
  const visibleRef = useRef(visible);
  const environmentId = threadRef.environmentId;
  const canOperateTerminal = useEnvironmentScope(environmentId, AuthTerminalOperateScope);
  const hasTerminalWriteAccess = useEffectEvent(() =>
    readEnvironmentScope(environmentId, AuthTerminalOperateScope),
  );
  const canOpenHostEditor = useEnvironmentScope(environmentId, AuthOrchestrationOperateScope);
  const canReadFilesystem = useEnvironmentScope(environmentId, AuthFilesystemReadScope);
  const [linkPath, setLinkPath] = useState<string | null>(null);
  const metadataThreadRef = useContext(FileMetadataThreadContext);
  const serverConfig = useAtomValue(serverEnvironment.configValueAtom(environmentId));
  const hostname = serverConfig?.hostname;
  const readHostname = useEffectEvent(() => hostname);
  const linkMetadataQuery =
    linkPath !== null && canOpenHostEditor && canReadFilesystem
      ? getFileMetadataQueryAtom(
          environmentId,
          resolveTerminalLinkTarget(linkPath, cwd, hostname),
          cwd,
          metadataThreadRef,
        )
      : null;
  const canActivateTerminalLink = useEffectEvent((text: string) => {
    if (isTerminalUrl(text)) return true;
    if (!readEnvironmentScope(environmentId, AuthOrchestrationOperateScope)) return false;
    if (text !== linkPath || !linkMetadataQuery) return false;
    const metadata = AsyncResult.getOrElse(appAtomRegistry.get(linkMetadataQuery), () => null);
    return metadata?.kind === "file" || metadata?.kind === "directory";
  });
  const validateTerminalLink = useEffectEvent(async (text: string) => {
    if (isTerminalUrl(text)) return true;
    if (
      !readEnvironmentScope(environmentId, AuthOrchestrationOperateScope) ||
      !readEnvironmentScope(environmentId, AuthFilesystemReadScope)
    )
      return false;
    const query = getFileMetadataQueryAtom(
      environmentId,
      resolveTerminalLinkTarget(text, cwd, hostname),
      cwd,
      metadataThreadRef,
    );
    if (!query) return false;
    const result = await executeAtomQuery(appAtomRegistry, query, { reportFailure: false });
    return (
      result._tag === "Success" &&
      (result.value?.kind === "file" || result.value?.kind === "directory")
    );
  });
  const openInPreferredEditor = useOpenInPreferredEditor(
    environmentId,
    serverConfig?.availableEditors ?? [],
    worktreePath ?? cwd,
  );
  const openTerminalPath = useEffectEvent((target: string) => openInPreferredEditor(target));
  const openPreview = useAtomCommand(previewEnvironment.open, {
    reportFailure: false,
  });
  const runTerminalWrite = useAtomCommand(terminalEnvironment.write, {
    reportFailure: false,
  });
  // Recovery keeps the original registry-bound command after this viewport unmounts.
  const retainedTerminalWrite = useRef(runTerminalWrite);
  const runTerminalResize = useAtomCommand(terminalEnvironment.resize, {
    reportFailure: false,
  });
  const hasHandledExitRef = useRef(false);
  const selectionActionRequestIdRef = useRef(0);
  const readKeybindings = useEffectEvent(() => keybindings);
  const readThreadShortcutContext = useEffectEvent(() => threadShortcutContext(threadRef));
  const handleSessionExited = useEffectEvent(() => {
    if (hasTerminalWriteAccess()) onSessionExited();
  });
  const handleAddTerminalContext = useEffectEvent((selection: TerminalContextSelection) => {
    onAddTerminalContext?.(selection);
  });
  const canAddSelectionToChat = useEffectEvent(() => onAddTerminalContext !== undefined);
  const readTerminalLabel = useEffectEvent(() => terminalLabel);
  const terminalFontFamily = useClientSettings((settings) =>
    resolveTerminalFontPreference({
      advanced: advancedTypography,
      code: settings.fontFamilyCode,
      terminal: settings.fontFamilyTerminal,
    }),
  );
  const terminalFontSize = useClientSettings((settings) =>
    resolveTerminalFontSizePreference({
      advanced: advancedTypography,
      code: settings.fontSizeCode,
      terminal: settings.fontSizeTerminal,
    }),
  );
  const terminalFontRef = useRef({ family: terminalFontFamily, size: terminalFontSize });
  // Keyed by the launch (see TerminalViewport), so the atom is fixed for this surface.
  const terminalSessionAtom = attachedTerminalSessionAtom(environmentId, {
    threadId,
    terminalId,
    cwd,
    ...(worktreePath !== undefined ? { worktreePath } : {}),
    ...(runtimeEnv ? { env: runtimeEnv } : {}),
    ...(providerInstanceId ? { providerInstanceId } : {}),
  });
  // Attaching starts with the viewport, while the WASM surface is still loading;
  // the surface reads the session itself, so output chunks never re-render here.
  useAtomMount(terminalSessionAtom);
  const readTerminalSession = useEffectEvent(() => appAtomRegistry.get(terminalSessionAtom));
  const subscribeTerminalSession = useEffectEvent(
    (listener: (session: TerminalSessionState) => void) =>
      appAtomRegistry.subscribe(terminalSessionAtom, listener),
  );
  // The surface reports a resent grid like any other, so the next report is the retry.
  const resizeRetryGenerationRef = useRef<number | null>(null);
  const resizeTerminal = useEffectEvent(async (cols: number, rows: number) => {
    const generation = writableSessionGeneration(readTerminalSession(), hasTerminalWriteAccess());
    const retry = generation !== null && generation === resizeRetryGenerationRef.current;
    resizeRetryGenerationRef.current = null;
    if (generation === null) return;
    const result = await runTerminalResize({
      environmentId,
      input: { threadId, terminalId, cols, rows },
    });
    // Resend the current grid, not this one: a newer resize may already be queued behind it.
    if (!retry && result._tag === "Failure" && !isAtomCommandInterrupted(result)) {
      resizeRetryGenerationRef.current = generation;
      terminalRef.current?.resendSize();
    }
  });
  const outputCursorRef = useRef<TerminalOutputCursor>(INITIAL_TERMINAL_OUTPUT_CURSOR);
  const synchronizedStatusRef = useRef<TerminalSessionState["status"]>("closed");
  const synchronizeTerminalStatus = useEffectEvent(
    (terminal: GhosttyTerminalSurface, status: TerminalSessionState["status"], version: number) => {
      const synchronized = synchronizedStatusRef.current;
      if (version > 0 && status === "running") {
        hasHandledExitRef.current = false;
      } else if (
        shouldHandleTerminalExit(status, synchronized, hasHandledExitRef.current, version)
      ) {
        hasHandledExitRef.current = true;
        writeSystemMessage(
          terminal,
          status === "closed" ? m(msg("Terminal closed")) : m(msg("Process exited")),
        );
        window.setTimeout(() => {
          if (hasHandledExitRef.current) {
            handleSessionExited();
          }
        }, 0);
      }
      if (version > 0) synchronizedStatusRef.current = status;
    },
  );
  const openLinkInPreview = useEffectEvent(
    (url: string, forceBrowser: boolean, fallbackToBrowser: () => void) =>
      openTerminalLinkInPreview({ url, threadRef, openPreview, fallbackToBrowser, forceBrowser }),
  );

  useLayoutEffect(() => {
    if (terminalRef.current) terminalRef.current.input.readOnly = !canOperateTerminal;
    if (canOperateTerminal && visibleRef.current)
      consumePendingTerminalFocus(threadRef, terminalId);
  }, [canOperateTerminal, terminalId, threadRef]);

  useEffect(() => {
    if (!linkMetadataQuery) {
      terminalRef.current?.refreshLinkActivation();
      return;
    }
    return appAtomRegistry.subscribe(
      linkMetadataQuery,
      () => terminalRef.current?.refreshLinkActivation(),
      { immediate: true },
    );
  }, [linkMetadataQuery]);

  const syncTerminalActivityDismissal = useEffectEvent((session: TerminalSessionState) => {
    if (session.status === "closed" && session.version === 0) return;
    const effective = resolveEffectiveTerminalActivity(session);
    const store = useTerminalUiStateStore.getState();
    if (!isDismissibleTerminalActivity(effective)) {
      store.clearDismissedTerminalActivity(threadRef, terminalId);
      return;
    }
    if (isTerminalViewportActivelyFocused(containerRef.current, visibleRef.current)) {
      store.acknowledgeTerminalActivity(
        threadRef,
        terminalId,
        effective,
        session.updatedAt,
        session.activityRevision,
      );
    }
  });

  useEffect(() => {
    const syncCurrent = () =>
      syncTerminalActivityDismissal(appAtomRegistry.get(terminalSessionAtom));
    const unsubscribeSession = observeTerminalActivity(
      terminalSessionAtom,
      syncTerminalActivityDismissal,
    );
    const mount = containerRef.current;
    const doc = mount?.ownerDocument;
    const win = doc?.defaultView;
    mount?.addEventListener("focusin", syncCurrent);
    const unsubscribeReturn = doc === document ? subscribeDocumentReturn(syncCurrent) : undefined;
    const handlePopoutVisibility = () => {
      if (doc?.visibilityState === "visible") syncCurrent();
    };
    if (doc && doc !== document) {
      doc.addEventListener("visibilitychange", handlePopoutVisibility);
      win?.addEventListener("focus", syncCurrent);
    }
    return () => {
      unsubscribeSession();
      unsubscribeReturn?.();
      mount?.removeEventListener("focusin", syncCurrent);
      if (doc && doc !== document) {
        doc.removeEventListener("visibilitychange", handlePopoutVisibility);
        win?.removeEventListener("focus", syncCurrent);
      }
    };
  }, [terminalSessionAtom]);

  useLayoutEffect(() => {
    visibleRef.current = visible;
    terminalRef.current?.setVisible(visible);
    // A request made while this viewport was hidden could not focus it.
    if (visible) {
      consumePendingTerminalFocus(threadRef, terminalId);
      syncTerminalActivityDismissal(readTerminalSession());
    }
  }, [terminalId, threadRef, visible]);

  useEffect(() => {
    const current = terminalFontRef.current;
    if (current.family === terminalFontFamily && current.size === terminalFontSize) return;
    terminalFontRef.current = { family: terminalFontFamily, size: terminalFontSize };
    void terminalRef.current?.setFont(terminalFontOptions(terminalFontFamily, terminalFontSize));
  }, [terminalFontFamily, terminalFontSize]);

  useEffect(() => {
    const mount = containerRef.current;
    if (!mount) return;

    const localApi = readLocalApi();

    const setup = async (lifecycle: AsyncTerminalMountLifecycle): Promise<(() => void) | null> => {
      let inputTerminal: GhosttyTerminalSurface | null = null;
      const setupFont = terminalFontRef.current;
      const terminalOptions = withLiveVisibility(visibleRef, {
        theme: terminalThemeFromApp(mount),
        font: terminalFontOptions(setupFont.family, setupFont.size),
        capturePasteTarget: () => {
          const session = readTerminalSession();
          const generation = writableSessionGeneration(session, hasTerminalWriteAccess());
          const lifecycleVersion = session.lifecycleVersion;
          return () => {
            if (
              generation === null ||
              inputTerminal === null ||
              terminalRef.current !== inputTerminal
            )
              return false;
            const current = readTerminalSession();
            return (
              current.lifecycleVersion === lifecycleVersion &&
              writableSessionGeneration(current, hasTerminalWriteAccess()) === generation
            );
          };
        },
        onData: (data) => handleData(data),
        onBinary: (data) => void sendTerminalInput(data, m(msg("Terminal write failed")), "binary"),
        onReply: (data) => void sendTerminalInput(data, m(msg("Terminal write failed")), "reply"),
        onResize: (cols, rows) => void resizeTerminal(cols, rows),
        onSelectionChange: () => {},
        beforeKey: (event) => handleBeforeKey(event),
        onLinkActivate: (text, event) => handleLinkActivate(text, event),
        canActivateLink: (text) => canActivateTerminalLink(text),
        validateLink: (text) => validateTerminalLink(text),
        onLinkHover: (text) => setLinkPath(text !== null && !isTerminalUrl(text) ? text : null),
        // Surface listeners start before WASM loading finishes and the terminal handler exists.
        onContextMenu: (event) => {
          if (terminalRef.current) void showTerminalContextMenu(event);
        },
      });
      const terminal = await GhosttyTerminalSurface.create(mount, terminalOptions);
      if (lifecycle.isCancelled()) {
        terminal.dispose();
        return null;
      }
      lifecycle.setSetupTerminal(terminal);
      terminalRef.current = terminal;
      inputTerminal = terminal;
      terminal.setVisible(visibleRef.current);
      // Re-read theme changes during WASM loading, before the observer was installed.
      terminal.setTheme(terminalThemeFromApp(mount));
      terminal.input.setAttribute("data-workspace-focus-default", "");
      terminal.input.readOnly = !hasTerminalWriteAccess();
      // Reapply font settings hydrated during loading, when terminalRef was null.
      const currentFont = terminalFontRef.current;
      if (currentFont.family !== setupFont.family || currentFont.size !== setupFont.size) {
        void terminal.setFont(terminalFontOptions(currentFont.family, currentFont.size));
      }
      const latestSession = readTerminalSession();
      terminal.setSharedGrid(latestSession.grid);
      const initialOutput = readTerminalOutputUpdate(
        latestSession.output,
        INITIAL_TERMINAL_OUTPUT_CURSOR,
      );
      if (initialOutput.type === "reset" && initialOutput.data.length > 0) {
        writeTerminalOutputUpdate(terminal, initialOutput);
      }
      outputCursorRef.current = initialOutput.cursor;
      if (latestSession.error !== null) writeSystemMessage(terminal, latestSession.error);
      synchronizedStatusRef.current = "closed";
      synchronizeTerminalStatus(terminal, latestSession.status, latestSession.version);
      // Read and subscribe in one synchronous step so no output lands between them.
      lifecycle.addCleanup(
        observeTerminalSession({
          initialSession: latestSession,
          subscribe: subscribeTerminalSession,
          hasWriteAccess: hasTerminalWriteAccess,
          terminal,
          synchronizeStatus: synchronizeTerminalStatus,
          outputCursorRef,
        }),
      );
      if (
        hasTerminalWriteAccess() &&
        visibleRef.current &&
        mount.contains(document.activeElement)
      ) {
        terminal.focus();
      }

      const clearSelectionAction = () => {
        selectionActionRequestIdRef.current += 1;
      };
      lifecycle.addCleanup(clearSelectionAction);

      const readSelectionAction = (): {
        clipboardText: string;
        selection: TerminalContextSelection;
      } | null => {
        const activeTerminal = terminalRef.current;
        if (!activeTerminal || !activeTerminal.hasSelection()) {
          return null;
        }
        const selectionText = activeTerminal.getSelection();
        const selectionPosition = activeTerminal.getSelectionPosition();
        const normalizedText = selectionText.replace(/\r\n/g, "\n").replace(/^\n+|\n+$/g, "");
        if (!selectionPosition || normalizedText.length === 0) {
          return null;
        }
        const { lineStart, lineEnd } = terminalSelectionLineRange(selectionPosition);
        return {
          clipboardText: selectionText,
          selection: {
            terminalId,
            terminalLabel: readTerminalLabel(),
            lineStart,
            lineEnd,
            text: normalizedText,
          },
        };
      };

      const addSelectionToChat = (clipboardText: string) => {
        // Output keeps moving the selected rows while a menu is open, so take
        // the line numbers now, and only if the same text is still selected.
        const current = readSelectionAction();
        if (current?.clipboardText !== clipboardText) return;
        handleAddTerminalContext(current.selection);
        terminalRef.current?.clearSelection();
        terminalRef.current?.focus();
      };

      const reportIfCurrent = (requestId: number, error: unknown, fallback: string) => {
        if (requestId !== selectionActionRequestIdRef.current) return;
        const activeTerminal = terminalRef.current;
        if (activeTerminal) {
          writeSystemMessage(activeTerminal, thrownErrorMessage(error, m) ?? fallback);
        }
      };

      const focusIfCurrent = (requestId: number) => {
        if (requestId === selectionActionRequestIdRef.current) {
          terminalRef.current?.focus();
        }
      };

      const copySelection = async (text: string, requestId: number) => {
        try {
          await writeTextToClipboard(text, {
            target: "terminal selection",
            unavailableMessage: msg(
              "Clipboard API is unavailable while copying terminal selection.",
            ),
            failureMessage: msg("Failed to copy terminal selection to the clipboard."),
          });
        } catch (error) {
          reportIfCurrent(requestId, error, m(msg("Unable to copy terminal selection")));
        }
        focusIfCurrent(requestId);
      };

      const pasteFromClipboard = async (requestId: number) => {
        if (!hasTerminalWriteAccess()) return;
        const activeTerminal = terminalRef.current;
        if (!activeTerminal) return;
        try {
          // Let the surface own clipboard reads so paste shortcuts can supersede an in-flight menu paste.
          await activeTerminal.pasteFromClipboard(
            () =>
              readTextFromClipboard({
                target: "terminal input",
                unavailableMessage: msg(
                  "Clipboard API is unavailable while reading terminal input.",
                ),
                failureMessage: msg("Failed to read terminal input from the clipboard."),
              }),
            () => requestId === selectionActionRequestIdRef.current,
          );
        } catch (error) {
          reportIfCurrent(requestId, error, m(msg("Unable to read the clipboard")));
          return;
        }
        focusIfCurrent(requestId);
      };

      const showTerminalContextMenu = async (event: MouseEvent) => {
        if (!localApi || !terminalRef.current) return;
        // Prevent default before awaits; native menus offer a permanently disabled Paste over the canvas.
        event.preventDefault();
        clearSelectionAction();
        const selectionAction = readSelectionAction();
        const requestId = selectionActionRequestIdRef.current;
        let clicked: TerminalContextMenuAction | null;
        try {
          clicked = await localApi.contextMenu.show(
            terminalContextMenuItems({
              hasSelection: selectionAction !== null,
              canAddToChat: canAddSelectionToChat(),
              readOnly: !hasTerminalWriteAccess(),
            }),
            { x: event.clientX, y: event.clientY },
          );
        } catch (error) {
          reportIfCurrent(requestId, error, m(msg("Unable to open the terminal context menu")));
          focusIfCurrent(requestId);
          return;
        }
        if (requestId !== selectionActionRequestIdRef.current || clicked === null) {
          return;
        }
        switch (clicked) {
          case "add-to-chat":
            if (selectionAction && canAddSelectionToChat()) {
              addSelectionToChat(selectionAction.clipboardText);
            }
            return;
          case "copy":
            if (selectionAction) await copySelection(selectionAction.clipboardText, requestId);
            return;
          case "paste":
            await pasteFromClipboard(requestId);
            return;
          case "select-all":
            terminalRef.current?.selectAll();
            focusIfCurrent(requestId);
            return;
          case "scroll-to-bottom":
            terminalRef.current?.scrollToBottom();
            focusIfCurrent(requestId);
            return;
        }
      };

      function sendTerminalInput(data: string, fallbackError: string, kind?: "binary" | "reply") {
        // Ghostty can report focus synchronously as the surface is attached.
        const terminal = inputTerminal;
        if (terminal === null || terminalRef.current !== terminal) return;
        const readInputSession = () => appAtomRegistry.get(terminalSessionAtom);
        const canWriteInput = () => readEnvironmentScope(environmentId, AuthTerminalOperateScope);
        const writeInputChunk = (data: string, kind?: "binary" | "reply") =>
          retainedTerminalWrite.current({
            environmentId,
            input: kind
              ? { threadId, terminalId, data, [kind]: true }
              : { threadId, terminalId, data },
          });
        // The server rejects input until the shell runs, and each rejection would print an error.
        // Input belongs to the shell and surface it was typed into; a restart the client has seen drops what is left.
        const session = readTerminalSession();
        const generation = writableSessionGeneration(session, hasTerminalWriteAccess());
        const lifecycleVersion = session.lifecycleVersion;
        if (generation === null) return;
        const writeInput = terminalInputWriter(
          JSON.stringify([environmentId, threadId, terminalId]),
          () => appAtomRegistry.mount(terminalSessionAtom),
        );
        const report = createOnceTerminalReporter(() => terminalRef.current === terminal, terminal);
        return writeInput(
          data,
          async (chunk) => {
            const currentSession = readInputSession();
            if (
              terminalRef.current !== terminal ||
              currentSession.lifecycleVersion !== lifecycleVersion ||
              writableSessionGeneration(currentSession, canWriteInput()) !== generation
            ) {
              return "not-dispatched";
            }
            const result = await writeInputChunk(chunk, kind);
            if (result._tag === "Success") return true;
            if (terminalRef.current === terminal && !isAtomCommandInterrupted(result)) {
              const error = squashAtomCommandFailure(result);
              report(thrownErrorMessage(error, m) ?? fallbackError);
            }
            return false;
          },
          // Close the bracket only for the process that saw it open; wait while its pid is unknown.
          async () => {
            const pid = session.summary?.pid ?? null;
            const current = readInputSession();
            const currentPid = current.summary?.pid ?? null;
            if (currentPid === null) return false;
            if (pid !== null && currentPid !== pid) return true;
            if (writableSessionGeneration(current, canWriteInput()) === null) return false;
            const result = await writeInputChunk("\x1b[201~");
            if (result._tag === "Success") return true;
            if (!isAtomCommandInterrupted(result)) {
              const error = squashAtomCommandFailure(result);
              report(thrownErrorMessage(error, m) ?? m(msg("Failed to close interrupted paste")));
            }
            return false;
          },
          () =>
            report(m(msg("Terminal paste interrupted. Paste again when the terminal is ready."))),
        );
      }

      function handleBeforeKey(event: KeyboardEvent): boolean {
        const currentKeybindings = readKeybindings();
        const options = { context: { terminalFocus: true, terminalOpen: true } };
        if (preventTerminalCloseShortcut(event, currentKeybindings)) {
          return false;
        }
        if (
          isTerminalToggleShortcut(event, currentKeybindings, options) ||
          isTerminalSplitShortcut(event, currentKeybindings, options) ||
          isTerminalSplitVerticalShortcut(event, currentKeybindings, options) ||
          isTerminalNewShortcut(event, currentKeybindings, options) ||
          isDiffToggleShortcut(event, currentKeybindings, options) ||
          // Match Sidebar's context, or a key it will reject skips the shell.
          isThreadNavigationShortcut(event, currentKeybindings, {
            context: { ...readThreadShortcutContext(), terminalFocus: true },
          })
        ) {
          return false;
        }

        const navigationData = terminalNavigationShortcutData(event);
        if (navigationData !== null) {
          event.preventDefault();
          event.stopPropagation();
          void sendTerminalInput(navigationData, m(msg("Failed to move cursor")));
          return false;
        }

        const deleteData = terminalDeleteShortcutData(event);
        if (deleteData !== null) {
          event.preventDefault();
          event.stopPropagation();
          void sendTerminalInput(deleteData, m(msg("Failed to delete terminal input")));
          return false;
        }

        if (!isTerminalClearShortcut(event)) return true;
        event.preventDefault();
        event.stopPropagation();
        void sendTerminalInput("\u000c", m(msg("Failed to clear terminal")));
        return false;
      }

      function handleLinkActivate(text: string, event: MouseEvent): void {
        if (
          !isTerminalUrl(text) &&
          !readEnvironmentScope(environmentId, AuthOrchestrationOperateScope)
        )
          return;
        const latestTerminal = terminalRef.current;
        if (!latestTerminal) return;
        if (isTerminalUrl(text)) {
          if (!localApi) {
            writeSystemMessage(
              latestTerminal,
              m(msg("Opening links is unavailable in this browser.")),
            );
            return;
          }
          const fallbackToBrowser = () => {
            void localApi.shell.openExternal(text).catch((error: unknown) => {
              writeSystemMessage(
                latestTerminal,
                thrownErrorMessage(error, m) ?? m(msg("Unable to open link")),
              );
            });
          };
          if (!readEnvironmentScope(environmentId, AuthPreviewOperateScope)) {
            fallbackToBrowser();
            return;
          }
          void openLinkInPreview(text, event.metaKey || event.ctrlKey, fallbackToBrowser).catch(
            (error: unknown) => {
              toastManager.add(
                stackedThreadToast({
                  type: "error",
                  title: m(msg("Unable to open link")),
                  description: thrownErrorMessage(error, m) ?? m(msg("An error occurred.")),
                }),
              );
            },
          );
          return;
        }
        const target = resolveTerminalLinkTarget(text, cwd, readHostname());
        void (async () => {
          const result = await openTerminalPath(target);
          if (result._tag === "Success" || isAtomCommandInterrupted(result)) {
            return;
          }
          const error = squashAtomCommandFailure(result);
          writeSystemMessage(
            latestTerminal,
            thrownErrorMessage(error, m) ?? m(msg("Unable to open path")),
          );
        })();
      }

      function handleData(data: string): void {
        void sendTerminalInput(data, m(msg("Terminal write failed")));
      }

      const themeObserver = new MutationObserver(() => {
        const activeTerminal = terminalRef.current;
        if (!activeTerminal) return;
        activeTerminal.setTheme(terminalThemeFromApp(containerRef.current));
      });
      themeObserver.observe(document.documentElement, {
        attributes: true,
        attributeFilter: ["class", "style"],
      });
      lifecycle.addCleanup(() => themeObserver.disconnect());

      const fitTimer = window.setTimeout(() => {
        const activeTerminal = terminalRef.current;
        if (!activeTerminal) return;
        const wasAtBottom = activeTerminal.isAtBottom();
        activeTerminal.fit();
        if (wasAtBottom) {
          activeTerminal.scrollToBottom();
        }
      }, 30);
      lifecycle.addCleanup(() => window.clearTimeout(fitTimer));

      const cleanups = lifecycle.takeCleanups();
      return () => {
        for (const cleanup of cleanups.toReversed()) cleanup();
        if (terminalRef.current === terminal) terminalRef.current = null;
        terminal.dispose();
      };
    };

    return mountAsyncTerminalSurface({
      setup,
      clearTerminalRefIfCurrent: (setupTerminal) => {
        if (terminalRef.current === setupTerminal) terminalRef.current = null;
      },
      onSetupError: (error) => {
        const message =
          thrownErrorMessage(error, m) ?? m(msg("Unable to initialize libghostty-vt"));
        mount.textContent = m(
          msg("{message}. Close and reopen the terminal to retry.", { message }),
        );
      },
      onDispose: (runTeardown) => {
        const hadFocus = mount.contains(document.activeElement);
        runTeardown();
        if (hasTerminalWriteAccess() && hadFocus && mount.isConnected) {
          mount.focus({ preventScroll: true });
        }
      },
    });
  }, [cwd, environmentId, terminalId, terminalSessionAtom, threadId]);

  const attachContainer = (mount: HTMLDivElement) => {
    containerRef.current = mount;
    const focus = () =>
      focusTerminalViewport({
        mount,
        surface: terminalRef.current,
        canOperate: readEnvironmentScope(environmentId, AuthTerminalOperateScope),
        visible: visibleRef.current,
      });
    // Once per viewport: a re-attached ref (a fresh callback identity) must not
    // pull focus back on every render of a chatty terminal. As a request, it
    // waits for the grant or for the viewport to show when it cannot focus yet.
    if (autoFocus && !autoFocusedRef.current) {
      autoFocusedRef.current = true;
      focusTerminal(threadRef, terminalId);
    }
    const unregister = registerTerminalFocusTarget({
      threadRef,
      terminalId,
      element: mount,
      focus,
    });
    return () => {
      unregister();
      containerRef.current = null;
    };
  };
  return (
    <div
      ref={attachContainer}
      tabIndex={-1}
      className="relative h-full w-full overflow-hidden bg-(--terminal-background)"
    />
  );
}

interface ThreadTerminalDrawerProps {
  mode?: "drawer" | "panel";
  threadRef: ScopedThreadRef;
  threadId: ThreadId;
  cwd: string;
  worktreePath?: string | null;
  runtimeEnv?: Record<string, string>;
  visible?: boolean;
  height: number;
  /** Space the chat column keeps for the composer overlay; only read in drawer mode. */
  composerHeight?: number;
  terminalIds: string[];
  activeTerminalId: string;
  terminalGroups: ThreadTerminalGroup[];
  activeTerminalGroupId: string;
  onSplitTerminal: () => void;
  onSplitTerminalVertical: () => void;
  onNewTerminal: () => void;
  splitShortcutLabel?: string | undefined;
  splitVerticalShortcutLabel?: string | undefined;
  newShortcutLabel?: string | undefined;
  closeShortcutLabel?: string | undefined;
  onActiveTerminalChange: (terminalId: string) => void;
  onCloseTerminal: (terminalId: string, threadRef?: ScopedThreadRef) => void;
  onHeightChange: (height: number) => void;
  onAddTerminalContext: (selection: TerminalContextSelection) => void;
  keybindings: ResolvedKeybindingsConfig;
  terminalLabelsById?: ReadonlyMap<string, string>;
  terminalActivitiesById?: ReadonlyMap<string, TerminalActivity> | undefined;
  terminalLaunchLocationsById?: ReadonlyMap<string, TerminalLaunchLocation>;
}

interface TerminalActionButtonProps {
  label: string;
  muted?: boolean;
  onClick: () => void;
  children: ReactNode;
  disabled?: boolean;
}

function TerminalActionButton({
  label,
  muted,
  onClick,
  children,
  disabled,
}: TerminalActionButtonProps) {
  return (
    <Popover>
      <PopoverTrigger
        openOnHover
        render={
          <button
            type="button"
            className={cn(
              "inline-flex size-6 shrink-0 items-center justify-center rounded-full p-0 text-text-secondary transition-colors hover:bg-track hover:text-text-primary active:bg-track-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring [&_svg]:size-3.5 [&_svg]:shrink-0",
              (disabled || muted) &&
                "cursor-not-allowed text-text-muted opacity-50 hover:bg-transparent hover:text-text-muted active:bg-transparent",
            )}
            onClick={disabled ? undefined : onClick}
            aria-label={label}
            aria-disabled={disabled}
          />
        }
      >
        {children}
      </PopoverTrigger>
      <PopoverPopup
        tooltipStyle
        side="bottom"
        sideOffset={6}
        align="center"
        className="pointer-events-none select-none"
      >
        {label}
      </PopoverPopup>
    </Popover>
  );
}

function TerminalSplitPanes({
  terminalIds,
  splitDirection,
  activeTerminalId,
  terminalLabelById,
  resolveLaunchLocation,
  onActiveTerminalChange,
  onCloseTerminal,
  advancedTypography,
  threadRef,
  threadId,
  onAddTerminalContext,
  visible,
  keybindings,
}: {
  terminalIds: readonly string[];
  splitDirection: "horizontal" | "vertical";
  activeTerminalId: string;
  terminalLabelById: ReadonlyMap<string, string>;
  resolveLaunchLocation: (terminalId: string) => TerminalLaunchLocation;
  onActiveTerminalChange: (terminalId: string) => void;
  onCloseTerminal: (terminalId: string, threadRef?: ScopedThreadRef) => void;
  advancedTypography: boolean;
  threadRef: ScopedThreadRef;
  threadId: ThreadId;
  onAddTerminalContext: (selection: TerminalContextSelection) => void;
  visible: boolean;
  keybindings: ResolvedKeybindingsConfig;
}) {
  const gt = useGT();
  return (
    <div
      className="grid h-full w-full min-w-0 gap-0 overflow-hidden"
      style={
        splitDirection === "vertical"
          ? {
              gridTemplateRows: `repeat(${terminalIds.length}, minmax(0, 1fr))`,
            }
          : {
              gridTemplateColumns: `repeat(${terminalIds.length}, minmax(0, 1fr))`,
            }
      }
    >
      {terminalIds.map((terminalId) => {
        const terminalLaunchLocation = resolveLaunchLocation(terminalId);
        return (
          <div
            key={terminalId}
            className={`min-h-0 min-w-0 ${
              splitDirection === "vertical"
                ? "border-t first:border-t-0"
                : "border-l first:border-l-0"
            } ${terminalId === activeTerminalId ? "border-border-strong" : "border-hairline"}`}
            onPointerDown={() => {
              if (terminalId !== activeTerminalId) {
                onActiveTerminalChange(terminalId);
              }
            }}
          >
            <div className="h-full bg-(--terminal-background) px-2 py-1 text-(--terminal-foreground)">
              <TerminalViewport
                advancedTypography={advancedTypography}
                threadRef={threadRef}
                threadId={threadId}
                terminalId={terminalId}
                terminalLabel={terminalLabelById.get(terminalId) ?? gt("Terminal")}
                cwd={terminalLaunchLocation.cwd}
                {...(terminalLaunchLocation.worktreePath !== undefined
                  ? { worktreePath: terminalLaunchLocation.worktreePath }
                  : {})}
                {...(terminalLaunchLocation.runtimeEnv
                  ? { runtimeEnv: terminalLaunchLocation.runtimeEnv }
                  : {})}
                onSessionExited={() => onCloseTerminal(terminalId, threadRef)}
                onAddTerminalContext={onAddTerminalContext}
                visible={visible}
                keybindings={keybindings}
              />
            </div>
          </div>
        );
      })}
    </div>
  );
}

function TerminalSidebarGroup({
  terminalGroup,
  activeTerminalId,
  showHeader,
  terminalLabelById,
  terminalActivitiesById,
  closeShortcutLabel,
  canOperateTerminal,
  onActiveTerminalChange,
  onCloseTerminal,
}: {
  terminalGroup: ThreadTerminalGroup;
  activeTerminalId: string;
  showHeader: boolean;
  terminalLabelById: ReadonlyMap<string, string>;
  terminalActivitiesById?: ReadonlyMap<string, TerminalActivity> | undefined;
  closeShortcutLabel: string | undefined;
  canOperateTerminal: boolean;
  onActiveTerminalChange: (terminalId: string) => void;
  onCloseTerminal: (terminalId: string) => void;
}) {
  const gt = useGT();
  const isGroupActive = terminalGroup.terminalIds.includes(activeTerminalId);
  const groupActiveTerminalId = isGroupActive
    ? activeTerminalId
    : (terminalGroup.terminalIds[0] ?? activeTerminalId);
  const terminalCount = terminalGroup.terminalIds.length;
  const isSplitGroup = terminalCount > 1;
  const groupLabel = !isSplitGroup
    ? gt("Single", { $context: "terminal group with one terminal" })
    : terminalGroup.splitDirection === "vertical"
      ? gt("Stacked", { $context: "terminals split vertically" })
      : gt("Side by side", { $context: "terminals split horizontally" });
  const GroupIcon = !isSplitGroup
    ? Square
    : terminalGroup.splitDirection === "vertical"
      ? SquareSplitVertical
      : SquareSplitHorizontal;

  return (
    <div className="pb-0.5">
      {showHeader && (
        <button
          type="button"
          className={cn(
            "flex h-6 w-full cursor-pointer items-center gap-1 rounded-lg px-1.5 text-xs transition-colors",
            isGroupActive
              ? "bg-track text-text-primary"
              : "text-text-muted hover:bg-track hover:text-text-primary",
          )}
          onClick={() => onActiveTerminalChange(groupActiveTerminalId)}
        >
          <GroupIcon className="size-3 shrink-0" />
          <span className="min-w-0 flex-1 truncate text-left">{groupLabel}</span>
          <span className="text-xs tabular-nums text-text-faint">{terminalCount}</span>
        </button>
      )}

      <div className="flex flex-col gap-0.5">
        {terminalGroup.terminalIds.map((terminalId) => {
          const isActive = terminalId === activeTerminalId;
          const terminalLabel = terminalLabelById.get(terminalId) ?? gt("Terminal");
          const terminalActivity = terminalActivitiesById?.get(terminalId) ?? null;
          const closeTerminalLabel =
            isActive && closeShortcutLabel
              ? gt("Close {terminal} ({shortcut})", {
                  terminal: terminalLabel,
                  shortcut: closeShortcutLabel,
                })
              : gt("Close {terminal}", { terminal: terminalLabel });
          return (
            <div
              key={terminalId}
              className={cn(
                "group/tab flex h-6 w-full items-center gap-0.5 rounded-lg pr-2 pl-1.5 text-xs transition-colors",
                isActive
                  ? "bg-sidebar-row-active text-text-primary"
                  : "text-text-muted hover:bg-sidebar-row-hover hover:text-text-primary",
              )}
            >
              {canOperateTerminal ? (
                <PanelTabCloseButton
                  label={closeTerminalLabel}
                  onClick={() => onCloseTerminal(terminalId)}
                  tooltip={closeTerminalLabel}
                >
                  <TerminalSquare className="size-3 shrink-0" />
                </PanelTabCloseButton>
              ) : (
                <TerminalSquare className="size-3 shrink-0" />
              )}
              <button
                type="button"
                className="flex min-w-0 flex-1 cursor-pointer items-center gap-1 text-left"
                onClick={() => onActiveTerminalChange(terminalId)}
              >
                <span className="truncate">{terminalLabel}</span>
              </button>
              {terminalActivity ? (
                <TerminalActivityDot activity={terminalActivity} terminalId={terminalId} />
              ) : null}
            </div>
          );
        })}
      </div>
    </div>
  );
}

export default function ThreadTerminalDrawer({
  mode = "drawer",
  threadRef,
  threadId,
  cwd,
  worktreePath,
  runtimeEnv,
  visible = true,
  height,
  composerHeight = 0,
  terminalIds,
  activeTerminalId,
  terminalGroups,
  activeTerminalGroupId,
  onSplitTerminal,
  onSplitTerminalVertical,
  onNewTerminal,
  splitShortcutLabel,
  splitVerticalShortcutLabel,
  newShortcutLabel,
  closeShortcutLabel,
  onActiveTerminalChange,
  onCloseTerminal,
  onHeightChange,
  onAddTerminalContext,
  keybindings,
  terminalLabelsById,
  terminalActivitiesById,
  terminalLaunchLocationsById,
}: ThreadTerminalDrawerProps) {
  const gt = useGT();
  const messages = useMessages();
  const canOperateTerminal = useEnvironmentScope(threadRef.environmentId, AuthTerminalOperateScope);
  const terminalArea = workspaceAreaProps("terminal", 5, gt("Terminal"));
  const isPanel = mode === "panel";
  const [advancedTypography] = useLocalStorage(
    TYPOGRAPHY_ADVANCED_STORAGE_KEY,
    false,
    Schema.Boolean,
  );
  const drawerRef = useRef<HTMLElement | null>(null);
  const [isResizing, setIsResizing] = useState(false);
  const [drawerLayout, setDrawerLayout] = useState(() => readDrawerLayout(null));
  const maxDrawerHeight = resolveTerminalDrawerMaxHeight({ ...drawerLayout, composerHeight });
  const drawerHeight = clampDrawerHeight(height, maxDrawerHeight);
  // A drag only writes the drawer's style; the store hears the height once, at
  // pointerup. The custom property outranks the rendered height while it is set.
  const resizeStateRef = useRef<{
    pointerId: number;
    startY: number;
    startHeight: number;
    height: number;
    drawer: HTMLElement | null;
  } | null>(null);

  const normalizedTerminalIds = (() => {
    const normalizedIds: string[] = [];
    const seen = new Set<string>();
    for (const id of terminalIds) {
      const trimmedId = id.trim();
      if (trimmedId.length === 0 || seen.has(trimmedId)) continue;
      seen.add(trimmedId);
      normalizedIds.push(trimmedId);
    }
    return normalizedIds;
  })();
  const resolvedTerminalGroups = (() => {
    if (normalizedTerminalIds.length === 0) {
      return [];
    }
    const validTerminalIdSet = new Set(normalizedTerminalIds);
    const assignedTerminalIds = new Set<string>();
    const usedGroupIds = new Set<string>();
    const nextGroups: ThreadTerminalGroup[] = [];

    const assignUniqueGroupId = (groupId: string): string => {
      if (!usedGroupIds.has(groupId)) {
        usedGroupIds.add(groupId);
        return groupId;
      }
      let suffix = 2;
      while (usedGroupIds.has(`${groupId}-${suffix}`)) {
        suffix += 1;
      }
      const uniqueGroupId = `${groupId}-${suffix}`;
      usedGroupIds.add(uniqueGroupId);
      return uniqueGroupId;
    };

    for (const terminalGroup of terminalGroups) {
      const nextTerminalIds: string[] = [];
      const seenGroupTerminalIds = new Set<string>();
      for (const id of terminalGroup.terminalIds) {
        const terminalId = id.trim();
        if (terminalId.length === 0) continue;
        if (seenGroupTerminalIds.has(terminalId)) continue;
        seenGroupTerminalIds.add(terminalId);
        if (!validTerminalIdSet.has(terminalId)) continue;
        if (assignedTerminalIds.has(terminalId)) continue;
        nextTerminalIds.push(terminalId);
      }
      if (nextTerminalIds.length === 0) continue;

      for (const terminalId of nextTerminalIds) {
        assignedTerminalIds.add(terminalId);
      }

      const baseGroupId =
        terminalGroup.id.trim().length > 0
          ? terminalGroup.id.trim()
          : `group-${nextTerminalIds[0] ?? normalizedTerminalIds[0] ?? ""}`;
      nextGroups.push({
        id: assignUniqueGroupId(baseGroupId),
        terminalIds: nextTerminalIds,
        ...(terminalGroup.splitDirection === "vertical"
          ? { splitDirection: "vertical" as const }
          : {}),
      });
    }

    for (const terminalId of normalizedTerminalIds) {
      if (assignedTerminalIds.has(terminalId)) continue;
      nextGroups.push({
        id: assignUniqueGroupId(`group-${terminalId}`),
        terminalIds: [terminalId],
      });
    }

    const terminalOrderIndex = new Map(
      normalizedTerminalIds.map((id, index) => [id, index] as const),
    );
    nextGroups.sort((left, right) => {
      const rank = (ids: readonly string[]) =>
        Math.min(...ids.map((id) => terminalOrderIndex.get(id) ?? Number.POSITIVE_INFINITY));
      return rank(left.terminalIds) - rank(right.terminalIds);
    });

    return nextGroups;
  })();
  const groupIndexByTerminalId = (() => {
    const next = new Map<string, number>();
    for (const [index, terminalGroup] of resolvedTerminalGroups.entries()) {
      for (const terminalId of terminalGroup.terminalIds) next.set(terminalId, index);
    }
    return next;
  })();
  const terminalLabelById = (() => {
    const next = new Map<string, string>();
    for (const terminalId of normalizedTerminalIds) {
      next.set(
        terminalId,
        terminalLabelsById?.get(terminalId) ?? getTerminalLabel(terminalId, messages),
      );
    }
    return next;
  })();

  const resolvedActiveTerminalId =
    normalizedTerminalIds.length === 0
      ? ""
      : normalizedTerminalIds.includes(activeTerminalId)
        ? activeTerminalId
        : (normalizedTerminalIds[0] ?? "");
  const activeTerminalActivity = resolvedActiveTerminalId
    ? (terminalActivitiesById?.get(resolvedActiveTerminalId) ?? null)
    : null;

  const groupIndexById = resolvedTerminalGroups.findIndex(
    (terminalGroup) => terminalGroup.id === activeTerminalGroupId,
  );
  const resolvedActiveGroupIndex =
    groupIndexById >= 0
      ? groupIndexById
      : (groupIndexByTerminalId.get(resolvedActiveTerminalId) ?? 0);

  const visibleTerminalIds =
    resolvedTerminalGroups[resolvedActiveGroupIndex]?.terminalIds ??
    (normalizedTerminalIds.length > 0 ? [resolvedActiveTerminalId] : []);
  const splitDirection =
    resolvedTerminalGroups[resolvedActiveGroupIndex]?.splitDirection ?? "horizontal";
  const hasTerminalSidebar = normalizedTerminalIds.length > 1;
  const showGroupHeaders =
    resolvedTerminalGroups.length > 1 ||
    resolvedTerminalGroups.some((terminalGroup) => terminalGroup.terminalIds.length > 1);
  const hasReachedSplitLimit = visibleTerminalIds.length >= MAX_TERMINALS_PER_GROUP;
  const resolveTerminalLaunchLocation = (terminalId: string): TerminalLaunchLocation =>
    terminalLaunchLocationsById?.get(terminalId) ?? {
      cwd,
      ...(worktreePath !== undefined ? { worktreePath } : {}),
      ...(runtimeEnv ? { runtimeEnv } : {}),
    };
  const splitTerminalActionLabel = hasReachedSplitLimit
    ? gt("Split Terminal Horizontally (max {max} per group)", { max: MAX_TERMINALS_PER_GROUP })
    : splitShortcutLabel
      ? gt("Split Terminal Horizontally ({shortcut})", { shortcut: splitShortcutLabel })
      : gt("Split Terminal Horizontally");
  const splitTerminalVerticalActionLabel = hasReachedSplitLimit
    ? gt("Split Terminal Vertically (max {max} per group)", { max: MAX_TERMINALS_PER_GROUP })
    : splitVerticalShortcutLabel
      ? gt("Split Terminal Vertically ({shortcut})", { shortcut: splitVerticalShortcutLabel })
      : gt("Split Terminal Vertically");
  const newTerminalActionLabel = newShortcutLabel
    ? gt("New Terminal ({shortcut})", { shortcut: newShortcutLabel })
    : gt("New Terminal");
  const closeTerminalActionLabel = closeShortcutLabel
    ? gt("Close Terminal ({shortcut})", { shortcut: closeShortcutLabel })
    : gt("Close Terminal");
  const onSplitTerminalAction = () => {
    if (!canOperateTerminal || hasReachedSplitLimit) return;
    onSplitTerminal();
  };
  const onSplitTerminalVerticalAction = () => {
    if (!canOperateTerminal || hasReachedSplitLimit) return;
    onSplitTerminalVertical();
  };
  const onNewTerminalAction = () => {
    if (!canOperateTerminal) return;
    onNewTerminal();
  };
  const confirmCloseTerminal = (terminalId: string) => {
    if (!canOperateTerminal) return;
    const label = terminalLabelById.get(terminalId) ?? getTerminalLabel(terminalId, m);
    void confirmTerminalClose([label]).then((confirmed) => {
      if (confirmed && readEnvironmentScope(threadRef.environmentId, AuthTerminalOperateScope)) {
        onCloseTerminal(terminalId, threadRef);
      }
    });
  };

  const handleResizePointerDown = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    setIsResizing(true);
    resizeStateRef.current = {
      pointerId: event.pointerId,
      startY: event.clientY,
      startHeight: drawerHeight,
      height: drawerHeight,
      drawer: event.currentTarget.parentElement,
    };
  };

  const handleResizePointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const resizeState = resizeStateRef.current;
    if (!resizeState || resizeState.pointerId !== event.pointerId) return;
    event.preventDefault();
    const clampedHeight = clampDrawerHeight(
      resizeState.startHeight + (resizeState.startY - event.clientY),
      maxDrawerHeight,
    );
    if (clampedHeight === resizeState.height) {
      return;
    }
    resizeState.height = clampedHeight;
    resizeState.drawer?.style.setProperty(DRAG_HEIGHT_PROPERTY, `${clampedHeight}px`);
  };

  const handleResizePointerEnd = (event: ReactPointerEvent<HTMLDivElement>) => {
    const resizeState = resizeStateRef.current;
    if (!resizeState || resizeState.pointerId !== event.pointerId) return;
    resizeStateRef.current = null;
    setIsResizing(false);
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    resizeState.drawer?.style.removeProperty(DRAG_HEIGHT_PROPERTY);
    // A drag that ends where it started keeps the stored preference, which may
    // be taller than the capped height the drag started from.
    if (resizeState.height === resizeState.startHeight || resizeState.height === height) return;
    onHeightChange(resizeState.height);
  };

  const drawerLayoutRef = useRef(drawerLayout);
  const updateDrawerLayout = useEffectEvent(
    (column: HTMLElement | null, source: "window" | "column") => {
      const layout = readDrawerLayout(column);
      const previous = drawerLayoutRef.current;
      const heightBudgetChanged =
        layout.viewportHeight !== previous.viewportHeight ||
        layout.chatColumnHeight !== previous.chatColumnHeight ||
        layout.headerHeight !== previous.headerHeight;
      // The column also reports width-only changes, such as every frame of a
      // right panel drag; the surface refits itself for those.
      if (!heightBudgetChanged && source === "column") return;
      drawerLayoutRef.current = layout;
      const resizeState = resizeStateRef.current;
      if (resizeState) {
        const liveHeight = clampDrawerHeight(
          resizeState.height,
          resolveTerminalDrawerMaxHeight({ ...layout, composerHeight }),
        );
        if (liveHeight !== resizeState.height) {
          resizeState.height = liveHeight;
          resizeState.drawer?.style.setProperty(DRAG_HEIGHT_PROPERTY, `${liveHeight}px`);
        }
      }
      if (heightBudgetChanged) setDrawerLayout(layout);
    },
  );
  useLayoutEffect(() => {
    if (!visible) {
      return;
    }
    // The column and window may have resized while the drawer was hidden and
    // not listening, so measure before the first visible paint.
    const column = isPanel ? null : chatColumnOf(drawerRef.current);
    const onWindowResize = () => updateDrawerLayout(column, "window");
    onWindowResize();
    const header = column?.querySelector<HTMLElement>("[data-chat-header]");
    const stopObserving = column
      ? observeResize(header ? [column, header] : column, () =>
          updateDrawerLayout(column, "column"),
        )
      : undefined;
    window.addEventListener("resize", onWindowResize);
    return () => {
      stopObserving?.();
      window.removeEventListener("resize", onWindowResize);
    };
  }, [isPanel, visible]);

  const resizeHandle = isPanel ? null : (
    <div
      className="group/resize absolute inset-x-0 top-0 z-20 flex h-2 cursor-row-resize touch-none items-center justify-center any-pointer-coarse:h-4"
      onPointerDown={handleResizePointerDown}
      onPointerMove={handleResizePointerMove}
      onPointerUp={handleResizePointerEnd}
      onPointerCancel={handleResizePointerEnd}
      onLostPointerCapture={handleResizePointerEnd}
    >
      <span
        aria-hidden="true"
        className={cn(
          "h-1 w-10 rounded-full transition-colors duration-150",
          isResizing ? "bg-emerald-accent" : "bg-transparent group-hover/resize:bg-border-strong",
        )}
      />
    </div>
  );

  if (normalizedTerminalIds.length === 0) {
    return (
      <aside
        ref={drawerRef}
        {...(!isPanel && visible ? terminalArea : {})}
        data-thread-terminal-drawer
        data-terminal-owner={isPanel ? "right-panel" : "drawer"}
        className={cn(
          "relative flex min-w-0 flex-col overflow-hidden bg-canvas",
          isPanel ? "h-full flex-1" : "z-45 shrink-0 px-2 pb-2 pt-1",
        )}
        style={isPanel ? undefined : { height: `var(${DRAG_HEIGHT_PROPERTY}, ${drawerHeight}px)` }}
      >
        {resizeHandle}
        <div
          className={cn(
            "flex min-h-0 flex-1 flex-col items-center justify-center gap-3 px-4 py-6 text-center text-sm text-text-muted",
            !isPanel && "overflow-hidden rounded-xl border border-hairline bg-subcard",
          )}
        >
          <p>
            <T>No terminal sessions for this thread yet.</T>
          </p>
          <Button
            size="xs"
            variant="outline"
            onClick={onNewTerminalAction}
            disabled={!canOperateTerminal}
          >
            {newTerminalActionLabel}
          </Button>
        </div>
      </aside>
    );
  }

  return (
    <aside
      ref={drawerRef}
      {...(!isPanel && visible ? terminalArea : {})}
      data-thread-terminal-drawer
      data-terminal-owner={isPanel ? "right-panel" : "drawer"}
      className={cn(
        "relative flex min-w-0 flex-col overflow-hidden bg-canvas",
        isPanel ? "h-full flex-1" : "z-45 shrink-0 px-2 pb-2 pt-1",
      )}
      style={isPanel ? undefined : { height: `var(${DRAG_HEIGHT_PROPERTY}, ${drawerHeight}px)` }}
    >
      {resizeHandle}

      <div
        className={cn(
          "relative flex min-h-0 w-full flex-1 flex-col overflow-hidden bg-(--terminal-background)",
          !isPanel && "rounded-xl border border-hairline bg-subcard",
        )}
      >
        {!hasTerminalSidebar && (
          <div
            className={cn(
              "flex shrink-0 items-center gap-2 border-b border-hairline bg-(--terminal-background) px-2 py-1",
              isPanel ? "justify-end" : "justify-between",
            )}
          >
            {!isPanel && (
              <div className="flex min-w-0 items-center gap-1.5 pl-0.5 text-xs font-medium text-text-secondary select-none">
                <TerminalSquare className="size-3.5 shrink-0 text-text-muted" />
                <span className="truncate">
                  {terminalLabelById.get(resolvedActiveTerminalId) ?? gt("Terminal")}
                </span>
                {activeTerminalActivity ? (
                  <TerminalActivityDot
                    activity={activeTerminalActivity}
                    terminalId={resolvedActiveTerminalId}
                  />
                ) : null}
              </div>
            )}
            {/* Sits above the taller touch resize handle so its buttons keep their taps. */}
            <div className="inline-flex shrink-0 items-center gap-0.5 any-pointer-coarse:relative any-pointer-coarse:z-30">
              <TerminalActionButton
                disabled={!canOperateTerminal}
                muted={hasReachedSplitLimit}
                onClick={onSplitTerminalAction}
                label={splitTerminalActionLabel}
              >
                <SquareSplitHorizontal />
              </TerminalActionButton>
              <TerminalActionButton
                disabled={!canOperateTerminal}
                muted={hasReachedSplitLimit}
                onClick={onSplitTerminalVerticalAction}
                label={splitTerminalVerticalActionLabel}
              >
                <SquareSplitVertical />
              </TerminalActionButton>
              <TerminalActionButton
                disabled={!canOperateTerminal}
                onClick={onNewTerminalAction}
                label={newTerminalActionLabel}
              >
                <Plus />
              </TerminalActionButton>
              <TerminalActionButton
                disabled={!canOperateTerminal}
                onClick={() => confirmCloseTerminal(resolvedActiveTerminalId)}
                label={closeTerminalActionLabel}
              >
                <Trash2 />
              </TerminalActionButton>
            </div>
          </div>
        )}

        <div
          className={cn(
            "flex min-h-0 flex-1 bg-(--terminal-background)",
            hasTerminalSidebar && "gap-1.5",
          )}
        >
          <div className="min-h-0 min-w-0 flex-1">
            <TerminalSplitPanes
              terminalIds={visibleTerminalIds}
              splitDirection={splitDirection}
              activeTerminalId={resolvedActiveTerminalId}
              terminalLabelById={terminalLabelById}
              resolveLaunchLocation={resolveTerminalLaunchLocation}
              onActiveTerminalChange={onActiveTerminalChange}
              onCloseTerminal={onCloseTerminal}
              advancedTypography={advancedTypography}
              threadRef={threadRef}
              threadId={threadId}
              onAddTerminalContext={onAddTerminalContext}
              visible={visible}
              keybindings={keybindings}
            />
          </div>

          {hasTerminalSidebar && (
            <aside className="m-1.5 ml-0 flex w-36 min-w-36 flex-col overflow-hidden rounded-xl border border-hairline bg-canvas">
              <div className="flex shrink-0 items-center justify-end border-b border-hairline px-1 py-1">
                {/* Sits above the taller touch resize handle so its buttons keep their taps. */}
                <div className="inline-flex items-center gap-0.5 any-pointer-coarse:relative any-pointer-coarse:z-30">
                  <TerminalActionButton
                    disabled={!canOperateTerminal}
                    muted={hasReachedSplitLimit}
                    onClick={onSplitTerminalAction}
                    label={splitTerminalActionLabel}
                  >
                    <SquareSplitHorizontal />
                  </TerminalActionButton>
                  <TerminalActionButton
                    disabled={!canOperateTerminal}
                    muted={hasReachedSplitLimit}
                    onClick={onSplitTerminalVerticalAction}
                    label={splitTerminalVerticalActionLabel}
                  >
                    <SquareSplitVertical />
                  </TerminalActionButton>
                  <TerminalActionButton
                    disabled={!canOperateTerminal}
                    onClick={onNewTerminalAction}
                    label={newTerminalActionLabel}
                  >
                    <Plus />
                  </TerminalActionButton>
                  <TerminalActionButton
                    disabled={!canOperateTerminal}
                    onClick={() => confirmCloseTerminal(resolvedActiveTerminalId)}
                    label={closeTerminalActionLabel}
                  >
                    <Trash2 />
                  </TerminalActionButton>
                </div>
              </div>

              <div className="min-h-0 flex-1 overflow-y-auto px-1 py-1">
                {resolvedTerminalGroups.map((terminalGroup) => (
                  <TerminalSidebarGroup
                    key={terminalGroup.id}
                    terminalGroup={terminalGroup}
                    activeTerminalId={resolvedActiveTerminalId}
                    showHeader={showGroupHeaders}
                    terminalLabelById={terminalLabelById}
                    terminalActivitiesById={terminalActivitiesById}
                    closeShortcutLabel={closeShortcutLabel}
                    canOperateTerminal={canOperateTerminal}
                    onActiveTerminalChange={onActiveTerminalChange}
                    onCloseTerminal={confirmCloseTerminal}
                  />
                ))}
              </div>
            </aside>
          )}
        </div>
      </div>
    </aside>
  );
}
