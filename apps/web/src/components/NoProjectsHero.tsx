import { LocalImportNotice } from "./onboarding/LocalImportNotice";
import { workspaceAreaProps } from "../lib/workspaceFocus";
import { T, useGT } from "gt-react";
import { MessageSquareDashedIcon, PlusIcon } from "lucide-react";

import { openCommandPalette } from "../commandPaletteBus";
import { isElectron } from "../env";
import { useScratchProject } from "../hooks/useScratchProject";
import { usePrimaryEnvironmentId } from "../state/environments";
import { Button } from "./ui/button";
import { Empty, EmptyDescription, EmptyHeader, EmptyTitle } from "./ui/empty";
import { SidebarInset } from "./ui/sidebar";
import { WorkspacePageHeader } from "./WorkspacePageHeader";

export function NoProjectsHero() {
  const gt = useGT();
  const contentArea = workspaceAreaProps("home", 1, gt("Home"));
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const { scratchEnvironmentId, startScratchThread } = useScratchProject();
  const scratchTargetEnvironmentId = scratchEnvironmentId(primaryEnvironmentId);

  return (
    <SidebarInset
      {...contentArea}
      role="main"
      className="h-dvh min-h-0 overflow-hidden overscroll-y-none"
    >
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden rounded-2xl border border-hairline bg-canvas">
        {/* The desktop window only moves where CSS opts in, so keep a titlebar strip. */}
        {isElectron ? <WorkspacePageHeader electron className="wco:hidden" /> : null}
        <Empty size="hero" className="flex-1">
          <div className="mx-auto w-full max-w-(--chat-content-max-width) px-6 pt-8 pb-20">
            <EmptyHeader className="max-w-none">
              <EmptyTitle>
                <h1 className="animate-surface-in text-2xl leading-tight sm:text-3xl font-semibold tracking-tight text-balance text-text-primary">
                  <T>What should we work on?</T>
                </h1>
              </EmptyTitle>
              <EmptyDescription>
                <span
                  className="block animate-surface-in text-sm text-text-muted"
                  style={{ animationDelay: "40ms" }}
                >
                  {scratchTargetEnvironmentId === null
                    ? gt("Add a project to start your first thread.")
                    : gt("Add a project, or start without one.")}
                </span>
              </EmptyDescription>
              <div
                className="animate-surface-in mt-6 flex flex-wrap justify-center gap-2.5"
                style={{ animationDelay: "80ms" }}
              >
                <Button
                  size="touch-multiline"
                  variant="cta"
                  className="sm:min-h-11"
                  onClick={() => openCommandPalette({ open: "add-project" })}
                >
                  <PlusIcon className="size-4" />
                  <T>Add project</T>
                </Button>
                {scratchTargetEnvironmentId === null ? null : (
                  <Button
                    size="touch-multiline"
                    className="sm:min-h-11"
                    variant="outline"
                    onClick={() => void startScratchThread(scratchTargetEnvironmentId)}
                  >
                    <MessageSquareDashedIcon className="size-4" />
                    <T>Start without a project</T>
                  </Button>
                )}
              </div>
            </EmptyHeader>
            <LocalImportNotice />
          </div>
        </Empty>
      </div>
    </SidebarInset>
  );
}
