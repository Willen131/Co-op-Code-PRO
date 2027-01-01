import type { ScopedThreadRef, TerminalActivity } from "@coop-code/contracts";
import { useMessages } from "gt-react";
import { TerminalIcon } from "lucide-react";
import type { AnimationEvent } from "react";

import { revealThreadTerminal } from "../../lib/revealThreadTerminal";
import { cn } from "../../lib/utils";
import { observeVisibleAnimation } from "../../lib/visibleAnimation";
import type { ThreadTerminalActivitySummary } from "../../state/terminalSessions";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import {
  resolveSidebarTerminalIndicatorState,
  terminalActivityPresentation,
  terminalActivitySummaryLabel,
} from "./terminalActivity";

export function synchronizeTerminalPulse(event: AnimationEvent<SVGSVGElement | HTMLSpanElement>) {
  if (event.animationName !== "status-pulse") return;

  for (const animation of event.currentTarget.getAnimations()) {
    if ("animationName" in animation && animation.animationName === "status-pulse") {
      animation.startTime = 0;
    }
  }
}

export function TerminalActivityDot({
  activity,
  terminalId,
  className,
}: {
  readonly activity: TerminalActivity;
  readonly terminalId?: string | undefined;
  readonly className?: string | undefined;
}) {
  const messages = useMessages();
  const presentation = terminalActivityPresentation(activity, messages);
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <span
            role="status"
            aria-label={presentation.label}
            data-terminal-activity={activity}
            data-testid={terminalId ? `terminal-activity-dot-${terminalId}` : undefined}
            ref={presentation.pulse ? observeVisibleAnimation : undefined}
            onAnimationStart={presentation.pulse ? synchronizeTerminalPulse : undefined}
            className={cn(
              "inline-block size-1.5 shrink-0 rounded-full",
              presentation.dotClass,
              presentation.pulse && "motion-safe:animate-status-pulse",
              className,
            )}
          />
        }
      />
      <TooltipPopup side="top">{presentation.label}</TooltipPopup>
    </Tooltip>
  );
}

export function SidebarTerminalIndicator({
  threadRef,
  summary,
  onThreadActivate,
}: {
  readonly threadRef: ScopedThreadRef;
  readonly summary: ThreadTerminalActivitySummary;
  readonly onThreadActivate: (threadRef: ScopedThreadRef) => void;
}) {
  const messages = useMessages();
  const resolved = resolveSidebarTerminalIndicatorState(summary, []);
  if (resolved === null) return null;

  const presentation = terminalActivityPresentation(resolved.activity, messages);
  const label = terminalActivitySummaryLabel(resolved.activity, resolved.count, messages, true);

  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            aria-label={label}
            data-testid={`sidebar-terminal-status-${threadRef.threadId}`}
            data-terminal-activity={resolved.activity}
            data-terminal-target={resolved.targetTerminalId}
            className={cn(
              "relative inline-flex shrink-0 cursor-pointer items-center justify-center rounded-sm outline-none hover:opacity-80 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
              presentation.colorClass,
            )}
            onPointerDown={(event) => event.stopPropagation()}
            onKeyDown={(event) => event.stopPropagation()}
            onClick={(event) => {
              event.preventDefault();
              event.stopPropagation();
              revealThreadTerminal(threadRef, resolved.targetTerminalId);
              onThreadActivate(threadRef);
            }}
          />
        }
      >
        <TerminalIcon
          ref={presentation.pulse ? observeVisibleAnimation : undefined}
          className={cn("size-3.5", presentation.pulse && "motion-safe:animate-status-pulse")}
          onAnimationStart={presentation.pulse ? synchronizeTerminalPulse : undefined}
        />
        {resolved.activity !== "running" ? (
          <span
            aria-hidden
            className={cn(
              "pointer-events-none absolute -top-0.5 -right-0.5 size-1.5 rounded-full ring-1 ring-sidebar",
              presentation.dotClass,
            )}
          />
        ) : null}
      </TooltipTrigger>
      <TooltipPopup side="top">{label}</TooltipPopup>
    </Tooltip>
  );
}
