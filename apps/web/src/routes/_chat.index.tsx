import { workspaceAreaProps } from "../lib/workspaceFocus";
import { RefreshIcon } from "~/components/ui/refresh-icon";
import { scopeProjectRef } from "@coop-code/client-runtime/environment";
import { useAtomValue } from "@effect/atom-react";
import { createFileRoute, useRouter } from "@tanstack/react-router";
import { T, useGT } from "gt-react";
import { useEffect, useEffectEvent, useRef, useState } from "react";

import { isElectron } from "../env";
import { NoProjectsHero } from "../components/NoProjectsHero";
import { sortScopedProjectsForSidebar } from "../components/Sidebar.logic";
import { Button } from "../components/ui/button";
import { HostedEmptyState } from "../components/HostedEmptyState";
import { Empty, EmptyDescription, EmptyHeader, EmptyTitle } from "../components/ui/empty";
import { SidebarInset } from "../components/ui/sidebar";
import { WorkspacePageHeader } from "../components/WorkspacePageHeader";
import { useNewThreadHandler } from "../hooks/useHandleNewThread";
import { useScratchProject } from "../hooks/useScratchProject";
import { folderlessDraftProjectRef } from "../lib/folderlessDraft";
import {
  readProject,
  useAllEnvironmentShellsBootstrapped,
  useProjects,
  useVisibleThreadShells,
} from "../state/entities";
import { useEnvironments, usePrimaryEnvironmentId } from "../state/environments";
import { handledBootstrapThreadAtom, primaryServerWelcomeAtom } from "../state/server";
import { isScratchProject } from "@coop-code/client-runtime/state/projects";

const MAX_AUTOMATIC_START_RETRIES = 2;

function ChatIndexRouteView() {
  const { authGateState } = Route.useRouteContext();
  const { environments, isReady } = useEnvironments();

  if (authGateState.status === "hosted-static") {
    if (!isReady) return null;
    if (environments.length === 0) return <HostedEmptyState />;
  }

  return <IndexDraftLanding />;
}

function IndexDraftLanding() {
  const projects = useProjects();
  const threads = useVisibleThreadShells();
  const bootstrapped = useAllEnvironmentShellsBootstrapped();
  const serverWelcome = useAtomValue(primaryServerWelcomeAtom);
  const handledBootstrapThread = useAtomValue(handledBootstrapThreadAtom);
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const { scratchEnvironmentId, scratchWorkspaceRootFor } = useScratchProject();
  const handleNewThread = useNewThreadHandler();
  const router = useRouter();
  // Read at effect time; this page can stay mounted while the router is already navigating away.
  const isStillOnIndex = useEffectEvent(() => router.state.location.pathname === "/");
  const startedAttemptRef = useRef<string | null>(null);
  const [startState, setStartState] = useState({
    failed: false,
    retryRequest: 0,
    autoRetries: 0,
    targetKey: null as string | null,
  });

  const mostRecentProject =
    sortScopedProjectsForSidebar(
      projects.filter(
        (project) =>
          project.archivedAt == null &&
          !isScratchProject(project, scratchWorkspaceRootFor(project.environmentId)),
      ),
      threads,
      "updated_at",
    )[0] ?? null;
  const hasBootstrapNavigation = Boolean(
    serverWelcome?.bootstrapProjectId &&
    serverWelcome.bootstrapThreadId &&
    serverWelcome.bootstrapThreadId !== handledBootstrapThread,
  );
  const folderlessTargetEnvId =
    mostRecentProject === null && bootstrapped && !hasBootstrapNavigation
      ? scratchEnvironmentId(primaryEnvironmentId)
      : null;

  const startTargetKind =
    mostRecentProject !== null ? "project" : folderlessTargetEnvId !== null ? "folderless" : null;
  const startTargetEnvironmentId =
    mostRecentProject?.environmentId ?? folderlessTargetEnvId ?? null;
  const startTargetProjectId = mostRecentProject?.id ?? null;
  const startTargetKey =
    startTargetKind === "project" &&
    startTargetEnvironmentId !== null &&
    startTargetProjectId !== null
      ? `project:${startTargetEnvironmentId}:${startTargetProjectId}`
      : startTargetKind === "folderless" && startTargetEnvironmentId !== null
        ? `folderless:${startTargetEnvironmentId}`
        : null;
  const isCurrentTargetState = startState.targetKey === startTargetKey;
  const failed = isCurrentTargetState && startState.failed;
  const retryRequest = isCurrentTargetState ? startState.retryRequest : 0;
  const attemptKey = startTargetKey === null ? null : `${startTargetKey}#${retryRequest}`;

  useEffect(() => {
    // Starting a draft after the user has left would replace the page they picked.
    if (
      startTargetKind === null ||
      startTargetEnvironmentId === null ||
      startTargetKey === null ||
      attemptKey === null ||
      failed ||
      startedAttemptRef.current === attemptKey ||
      !isStillOnIndex()
    ) {
      return;
    }
    const projectRef =
      startTargetKind === "folderless"
        ? folderlessDraftProjectRef(startTargetEnvironmentId)
        : startTargetProjectId !== null
          ? scopeProjectRef(startTargetEnvironmentId, startTargetProjectId)
          : null;
    if (projectRef === null) {
      return;
    }
    if (startTargetKind === "project" && readProject(projectRef) === null) {
      return;
    }
    startedAttemptRef.current = attemptKey;
    const openPromise =
      startTargetKind === "folderless"
        ? handleNewThread(projectRef, { envMode: "local", replace: true })
        : handleNewThread(projectRef, { replace: true });
    void openPromise
      .then((opened) => {
        if (opened !== null || !isStillOnIndex()) {
          return;
        }
        setStartState((state) => {
          const sameTarget = state.targetKey === startTargetKey;
          const nextAutoRetries = (sameTarget ? state.autoRetries : 0) + 1;
          const nextRetryRequest = (sameTarget ? state.retryRequest : 0) + 1;
          return {
            targetKey: startTargetKey,
            failed: nextAutoRetries > MAX_AUTOMATIC_START_RETRIES,
            retryRequest: nextRetryRequest,
            autoRetries: nextAutoRetries,
          };
        });
      })
      .catch(() => {
        setStartState((state) => ({
          targetKey: startTargetKey,
          failed: true,
          retryRequest: state.targetKey === startTargetKey ? state.retryRequest : 0,
          autoRetries: state.targetKey === startTargetKey ? state.autoRetries : 0,
        }));
      });
  }, [
    attemptKey,
    failed,
    handleNewThread,
    startTargetEnvironmentId,
    startTargetKey,
    startTargetKind,
    startTargetProjectId,
  ]);

  if (mostRecentProject !== null || folderlessTargetEnvId !== null) {
    return failed ? (
      <DraftStartError
        onRetry={() => {
          setStartState((state) => ({
            targetKey: startTargetKey,
            failed: false,
            retryRequest: (state.targetKey === startTargetKey ? state.retryRequest : 0) + 1,
            autoRetries: 0,
          }));
        }}
      />
    ) : null;
  }
  // A pending environment or bootstrap navigation cannot prove the workspace is empty.
  if (!bootstrapped || hasBootstrapNavigation) {
    return null;
  }
  return <NoProjectsHero />;
}

function DraftStartError({ onRetry }: { readonly onRetry: () => void }) {
  const gt = useGT();
  const contentArea = workspaceAreaProps("home", 1, gt("Home", { $context: "the home screen" }));
  return (
    <SidebarInset
      {...contentArea}
      role="main"
      className="h-dvh min-h-0 overflow-hidden overscroll-y-none"
    >
      {isElectron ? <WorkspacePageHeader electron /> : null}
      <Empty className="flex-1">
        <EmptyHeader className="max-w-md">
          <EmptyTitle>
            <T>Couldn’t start a new thread</T>
          </EmptyTitle>
          <EmptyDescription>
            <T>The project is still available. Try opening the draft again.</T>
          </EmptyDescription>
          <div className="mt-5 flex justify-center">
            <Button size="sm" onClick={onRetry}>
              <RefreshIcon size="md" />
              <T>Try again</T>
            </Button>
          </div>
        </EmptyHeader>
      </Empty>
    </SidebarInset>
  );
}

export const Route = createFileRoute("/_chat/")({
  component: ChatIndexRouteView,
});
