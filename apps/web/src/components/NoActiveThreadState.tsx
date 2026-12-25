import { T } from "gt-react";
import { Empty, EmptyDescription, EmptyHeader, EmptyTitle } from "./ui/empty";
import { SidebarInset } from "./ui/sidebar";
import { isElectron } from "../env";
import { WorkspacePageHeader } from "./WorkspacePageHeader";

export function NoActiveThreadState() {
  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden overscroll-y-none">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden rounded-2xl border border-hairline bg-canvas">
        <WorkspacePageHeader electron={isElectron} className="border-b border-hairline">
          {isElectron ? (
            <span className="text-xs text-text-muted">
              <T>No active thread</T>
            </span>
          ) : (
            <div className="flex items-center gap-2">
              <span className="text-sm font-medium text-text-primary md:text-text-muted">
                <T>No active thread</T>
              </span>
            </div>
          )}
        </WorkspacePageHeader>

        <Empty className="flex-1">
          <div className="w-full max-w-lg px-8 py-12">
            <EmptyHeader className="max-w-none">
              <EmptyTitle>
                <span className="block animate-surface-in">
                  <T>Pick a thread to continue</T>
                </span>
              </EmptyTitle>
              <EmptyDescription>
                <span className="block animate-surface-in" style={{ animationDelay: "40ms" }}>
                  <T>Select an existing thread or create a new one to get started.</T>
                </span>
              </EmptyDescription>
            </EmptyHeader>
          </div>
        </Empty>
      </div>
    </SidebarInset>
  );
}
