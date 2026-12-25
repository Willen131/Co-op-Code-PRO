import type { ComponentProps, ReactNode } from "react";

import { cn } from "../../lib/utils";
import { type InspectorSectionId, useInspectorSectionOpen } from "./inspectorSectionState";

export interface InspectorSectionProps extends Omit<
  ComponentProps<"section">,
  "id" | "className" | "style" | "title" | "aria-labelledby"
> {
  readonly id: InspectorSectionId;
  readonly headingId: string;
  readonly title: string;
  readonly defaultOpen?: boolean;
  readonly separated?: boolean;
  readonly collapsedSummary?: ReactNode;
  readonly headerRightExtra?: ReactNode;
  readonly children: ReactNode;
}

export function InspectorSection({
  id,
  headingId,
  title,
  defaultOpen = true,
  separated: _separated = true,
  collapsedSummary,
  headerRightExtra,
  children,
  ...props
}: InspectorSectionProps) {
  const [open, toggle] = useInspectorSectionOpen(id, defaultOpen);
  const contentId = `${headingId}-content`;

  return (
    <section
      {...props}
      data-inspector-section={id}
      aria-labelledby={headingId}
      className="rounded-xl bg-subcard p-3"
    >
      <div className="flex min-w-0 items-center justify-between gap-1">
        <button
          type="button"
          aria-expanded={open}
          aria-controls={contentId}
          onClick={toggle}
          className="group flex w-full min-w-0 flex-1 cursor-pointer select-none items-center justify-between gap-2 px-1 py-0.5 text-left"
        >
          <span className="flex min-w-0 items-center">
            <span id={headingId} className="truncate text-xs font-semibold text-text-primary">
              {title}
            </span>
            <svg
              width="8"
              height="8"
              viewBox="0 0 8 8"
              aria-hidden="true"
              className={cn(
                "ml-1.5 shrink-0 text-text-muted transition-transform duration-150 group-hover:text-text-primary",
                open ? "rotate-90" : "rotate-0",
              )}
            >
              <path
                d="M2.2 1.35a.6.6 0 0 1 .93-.5l3.7 2.65a.6.6 0 0 1 0 .98l-3.7 2.65a.6.6 0 0 1-.93-.5V1.35Z"
                fill="currentColor"
              />
            </svg>
          </span>
          {!open && collapsedSummary ? (
            <span className="flex shrink-0 items-center">{collapsedSummary}</span>
          ) : null}
        </button>
        {headerRightExtra ? (
          <div className="flex shrink-0 items-center gap-1">{headerRightExtra}</div>
        ) : null}
      </div>
      {open ? (
        <div id={contentId} className="pt-2">
          {children}
        </div>
      ) : null}
    </section>
  );
}
