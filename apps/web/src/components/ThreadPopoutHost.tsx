import type { ScopedThreadRef } from "@coop-code/contracts";
import { useNavigate } from "@tanstack/react-router";
import { T } from "gt-react";
import { lazy, Suspense, useEffect, useState } from "react";
import { createPortal } from "react-dom";

import { ComposerHandleContext } from "../composerHandleContext";
import { useDiffPanelStore } from "../diffPanelStore";
import { useStableCallback } from "../hooks/useStableCallback";
import { OwnerWindowContext } from "../lib/ownerWindow";
import type { SideChatParentPanel } from "../lib/sideChatPane";
import { useRightPanelStore } from "../rightPanelStore";
import { useQuietThreadShell } from "../state/entities";
import { useEnvironmentShellStatus } from "../state/shell";
import { useEnvironmentThread } from "../state/threads";
import {
  closeAllThreadPopouts,
  closeThreadPopout,
  revealThreadPopout,
  useThreadPopoutStore,
  type ThreadPopout,
} from "../threadPopoutStore";
import {
  buildThreadRouteParams,
  isThreadRouteSnapshotAuthoritative,
  resolveThreadRouteRenderState,
} from "../threadRoutes";
import { BackgroundThreadContext } from "./chat/backgroundThread";
import { Button } from "./ui/button";
import { Empty, EmptyContent, EmptyHeader, EmptyTitle } from "./ui/empty";
import { TooltipProvider } from "./ui/tooltip";

import { ThreadPopoutPortalContainerContext } from "./threadPopoutPortalContainerContext";

// Loaded with the first pop-out, so pages without a chat do not download it.
const ChatView = lazy(() => import("./ChatView"));

function ThreadPopoutWindow({ popout }: { readonly popout: ThreadPopout }) {
  const navigate = useNavigate();
  const { threadRef } = popout;
  const shell = useQuietThreadShell(threadRef);
  const shellStatus = useEnvironmentShellStatus(threadRef.environmentId);
  const unlistedDetail = useEnvironmentThread(
    shell === null ? threadRef.environmentId : null,
    shell === null ? threadRef.threadId : null,
  );
  const gone =
    resolveThreadRouteRenderState({
      bootstrapComplete: isThreadRouteSnapshotAuthoritative(shellStatus),
      serverThreadExists: shell !== null,
      serverThreadDeleted: shell?.deletedAt != null,
      unlistedThreadDetail: unlistedDetail,
      draftThreadExists: false,
    }) === "missing";
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- closes the native window once its thread is deleted or archived
  useEffect(() => {
    if (gone) closeThreadPopout(threadRef);
  }, [gone, threadRef]);

  const returnToMainWindow = useStableCallback(() => {
    closeThreadPopout(threadRef);
    void window.desktopBridge?.revealWindow();
    void navigate({ to: "/$environmentId/$threadId", params: buildThreadRouteParams(threadRef) });
  });
  const panelOpen = useRightPanelStore((state) => state.byThreadKey[popout.key]?.isOpen === true);
  const panelActions = useRightPanelStore(
    (state) => state.userActionRevisionByThreadKey[popout.key] ?? 0,
  );
  const [panelActionsAtOpen] = useState(panelActions);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- returns the thread to the main window when the pop-out opens something in the right panel
  useEffect(() => {
    if (panelOpen && panelActions !== panelActionsAtOpen) returnToMainWindow();
  }, [panelActions, panelActionsAtOpen, panelOpen, returnToMainWindow]);

  if (gone) return null;
  const panel: SideChatParentPanel = {
    openToolDiff: (target) => {
      useDiffPanelStore.getState().selectToolCall(threadRef, target);
      useRightPanelStore.getState().open(threadRef, "diff");
    },
    runShellCommand: returnToMainWindow,
  };
  return createPortal(
    <div data-side-chat-pane className="flex h-dvh min-h-0 flex-col bg-background text-foreground">
      <title>{shell?.title}</title>
      <OwnerWindowContext value={popout.window}>
        <ThreadPopoutPortalContainerContext value={popout.popups}>
          <TooltipProvider>
            <BackgroundThreadContext value>
              <ComposerHandleContext value={null}>
                <Suspense fallback={null}>
                  <ChatView
                    environmentId={threadRef.environmentId}
                    threadId={threadRef.threadId}
                    routeKind="server"
                    embedded={panel}
                  />
                </Suspense>
              </ComposerHandleContext>
            </BackgroundThreadContext>
          </TooltipProvider>
        </ThreadPopoutPortalContainerContext>
      </OwnerWindowContext>
    </div>,
    popout.chat,
  );
}

/** Draws each popped-out thread into its window. */
export function ThreadPopoutHost() {
  const popouts = useThreadPopoutStore((state) => state.popouts);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- closes the native windows when a route without the app shell unmounts this host
  useEffect(() => closeAllThreadPopouts, []);
  return popouts.map((popout) => <ThreadPopoutWindow key={popout.key} popout={popout} />);
}

/** What the main window shows for a thread that is open in its own window. */
export function PoppedOutThreadState({ threadRef }: { readonly threadRef: ScopedThreadRef }) {
  return (
    <Empty className="flex-1">
      <EmptyHeader>
        <EmptyTitle>
          <T>This thread is in its own window</T>
        </EmptyTitle>
      </EmptyHeader>
      <EmptyContent className="flex-row justify-center">
        <Button size="sm" onClick={() => closeThreadPopout(threadRef)}>
          <T>Bring back here</T>
        </Button>
        <Button size="sm" variant="outline" onClick={() => revealThreadPopout(threadRef)}>
          <T>Show window</T>
        </Button>
      </EmptyContent>
    </Empty>
  );
}
