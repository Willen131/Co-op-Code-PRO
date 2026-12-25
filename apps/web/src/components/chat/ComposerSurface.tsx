import type { ComponentProps } from "react";

import { cn } from "~/lib/utils";

function Shell({
  contextRow = false,
  className,
  ...props
}: ComponentProps<"div"> & { contextRow?: boolean }) {
  return (
    <div
      data-slot="composer-shell"
      data-context-row={contextRow || undefined}
      className={cn(
        "composer-tray-shell @container/composer-surface group/composer-surface relative isolate mx-auto w-full max-w-(--chat-content-max-width) border bg-tray p-1",
        contextRow ? "border-hairline" : "border-transparent",
        className,
      )}
      {...props}
    />
  );
}

function Host({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="composer-host"
      className={cn("composer-tray-host relative z-10 w-full rounded-2xl", className)}
      {...props}
    />
  );
}

function Main({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-chat-composer-main-surface="true"
      className={cn(
        "group relative z-10 rounded-2xl border border-hairline bg-composer shadow-composer-card transition-colors duration-150 ease-snappy focus-within:border-foreground/22 motion-reduce:transition-none",
        className,
      )}
      {...props}
    />
  );
}

/** Bottom lip of the outer tray (environment, worktree, branch, permissions). */
function ContextStrip({ className, ...props }: ComponentProps<"div">) {
  return (
    <div
      data-slot="composer-context-strip"
      className={cn(
        "group/composer-context relative flex w-full items-center gap-1.5 overflow-x-clip bg-transparent px-3 py-1.5 text-text-muted",
        className,
      )}
      {...props}
    />
  );
}

export const ComposerSurface = { Shell, Host, Main, ContextStrip };
