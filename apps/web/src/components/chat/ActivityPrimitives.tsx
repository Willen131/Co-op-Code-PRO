import { ChevronDownIcon } from "lucide-react";
import type { KeyboardEvent } from "react";

import { cn } from "~/lib/utils";

import { ActivityStatusDot } from "./TimelineRowParts";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import type {
  ActivityInnerWellProps,
  ActivityNestedCardProps,
  ActivityRowTriggerProps,
} from "./ActivityPrimitives.types";
import "./claudeToolCards.css";

export function ActivityRowTrigger(props: ActivityRowTriggerProps) {
  const isExpandable = props.canExpand ?? props.onToggle !== undefined;
  const isExpanded = isExpandable && Boolean(props.expanded);
  const resolvedAriaLabel =
    props.accessibleLabel ?? (typeof props.label === "string" ? props.label : undefined);

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!isExpandable || !props.onToggle) return;
    if (event.target === event.currentTarget && (event.key === "Enter" || event.key === " ")) {
      event.preventDefault();
      props.onToggle();
    }
  };

  const interactiveProps =
    isExpandable && props.onToggle
      ? {
          role: "button" as const,
          tabIndex: 0 as const,
          "aria-expanded": isExpanded,
          ...(resolvedAriaLabel ? { "aria-label": resolvedAriaLabel } : {}),
          onClick: props.onToggle,
          onKeyDown: handleKeyDown,
        }
      : {};

  const triggerChip = (
    <div
      data-claude-trigger
      data-expanded={isExpanded ? "true" : "false"}
      data-failed={props.failed ? "true" : undefined}
      data-warning={props.warning ? "true" : undefined}
      className="flex w-fit max-w-full min-w-0 items-center gap-1.5 text-(length:--activity-label-size) leading-4.5 tabular-nums select-none"
    >
      {props.running ? <ActivityStatusDot /> : null}
      <span className="min-w-0 truncate">{props.label}</span>
      {props.badges}
      {isExpandable ? (
        <ChevronDownIcon
          aria-hidden
          className={cn(
            "size-3.5 shrink-0 opacity-75 motion-safe:transition-transform",
            isExpanded ? "rotate-0" : "-rotate-90",
          )}
        />
      ) : null}
    </div>
  );

  return (
    <div
      data-work-entry-id={props.workEntryId}
      data-v2-item-type={props.v2ItemType}
      data-v2-item-visibility={props.v2ItemVisibility}
      {...interactiveProps}
      className={cn(
        "group/activity min-w-0 rounded-md py-0.5 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
        isExpandable && "cursor-pointer",
      )}
    >
      <div className="flex min-h-6 min-w-0 items-center gap-2">
        {props.tooltip ? (
          <Tooltip>
            <TooltipTrigger render={triggerChip} />
            <TooltipPopup>{props.tooltip}</TooltipPopup>
          </Tooltip>
        ) : (
          triggerChip
        )}
        {props.actions ? (
          <div
            className="flex shrink-0 items-center gap-1.5"
            onClick={(event) => event.stopPropagation()}
            onKeyDown={(event) => event.stopPropagation()}
          >
            {props.actions}
          </div>
        ) : null}
      </div>
      {props.children}
    </div>
  );
}

export function ActivityNestedCard(props: ActivityNestedCardProps) {
  const hasHeader = props.headerLeft !== undefined || props.headerRight !== undefined;
  return (
    <div
      data-claude-card
      data-error={props.failed ? "true" : undefined}
      className={cn("mt-1.5 cursor-default select-text", props.className)}
      onClick={(event) => event.stopPropagation()}
      onPointerDown={(event) => event.stopPropagation()}
    >
      {hasHeader ? (
        <div className="mb-2 flex items-center justify-between gap-2">
          <div
            className="flex min-w-0 items-center gap-2 font-sans text-xs"
            style={{ color: "var(--cmd-header-text)" }}
          >
            {props.headerLeft}
          </div>
          {props.headerRight ? (
            <div className="flex shrink-0 items-center gap-1.5">{props.headerRight}</div>
          ) : null}
        </div>
      ) : null}
      {props.children}
      {props.footer}
    </div>
  );
}

export function ActivityInnerWell(props: ActivityInnerWellProps) {
  return (
    <div data-claude-well className={cn(props.flush && "p-0", props.className)}>
      {props.children}
    </div>
  );
}
