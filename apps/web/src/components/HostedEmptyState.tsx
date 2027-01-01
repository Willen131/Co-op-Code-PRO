import { T } from "gt-react";
import { APP_DISPLAY_NAME } from "~/branding";
import { isElectron } from "../env";
import { isLocalEnvironmentDisabled } from "../localEnvironment";
import { Empty, EmptyDescription, EmptyHeader, EmptyTitle } from "./ui/empty";
import { SidebarInset } from "./ui/sidebar";
import { WorkspacePageHeader } from "./WorkspacePageHeader";

/** Home screen for the hosted app before any computer is added. */
export function HostedEmptyState() {
  const localEnvironmentOff = isLocalEnvironmentDisabled();

  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden overscroll-y-none">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden rounded-2xl border border-hairline bg-canvas">
        <WorkspacePageHeader electron={isElectron} className="border-b border-hairline">
          <div className="flex items-center gap-2">
            <span className="text-sm font-medium text-text-primary md:text-text-muted">
              {APP_DISPLAY_NAME}
            </span>
          </div>
        </WorkspacePageHeader>

        <Empty size="hero" className="flex-1">
          <div className="mx-auto w-full max-w-(--chat-content-max-width) px-6 pt-8 pb-20">
            <EmptyHeader className="max-w-none">
              <EmptyTitle>
                <h1 className="animate-surface-in text-2xl leading-tight sm:text-3xl font-semibold tracking-tight text-balance text-text-primary">
                  {localEnvironmentOff ? <T>This computer is off</T> : <T>No computer connected</T>}
                </h1>
              </EmptyTitle>
              <EmptyDescription>
                <span
                  className="block animate-surface-in text-sm text-text-muted"
                  style={{ animationDelay: "40ms" }}
                >
                  <T>Your agents run on your computer. Start Co-op Code there first.</T>
                </span>
              </EmptyDescription>
            </EmptyHeader>
          </div>
        </Empty>
      </div>
    </SidebarInset>
  );
}
