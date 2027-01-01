import type { TurnItemId } from "@coop-code/contracts";
import { use, useLayoutEffect, useRef, useState } from "react";

import { cn } from "~/lib/utils";
import { useReasoningText } from "../../state/entities";

import ChatMarkdown from "../ChatMarkdown";
import { ActivityRowTrigger } from "./ActivityPrimitives";
import "./claudeToolCards.css";
import { deriveThinkingSummary } from "./fileReadDisplay.logic";
import {
  TimelineRowActivityCtx,
  TimelineRowCtx,
  type TimelineRowActivityState,
  type TimelineRowSharedState,
  type TimelineWorkEntry,
} from "./timelineRowContext";
import { MESSAGE_HEADING_LEVEL } from "./TimelineRowParts";

export interface ClaudeThinkingSegment {
  readonly id: string;
  readonly markdown: string;
  readonly streaming?: boolean | undefined;
  readonly reasoningItemId?: TurnItemId | undefined;
}

export interface ClaudeThinkingBlockProps {
  readonly entries?: ReadonlyArray<TimelineWorkEntry> | undefined;
  readonly segments?: ReadonlyArray<ClaudeThinkingSegment> | undefined;
  readonly markdown?: string | null | undefined;
  readonly title?: string | undefined;
  readonly active?: boolean | undefined;
  readonly durationSeconds?: number | null | undefined;
  readonly followLive?: boolean | undefined;
  readonly expanded?: boolean | undefined;
  readonly defaultExpanded?: boolean | undefined;
  readonly canExpand?: boolean | undefined;
  readonly onToggle?: (() => void) | undefined;
  readonly tooltip?: string | undefined;
  readonly accessibleLabel?: string | undefined;
  readonly workEntryId?: string | undefined;
  readonly v2ItemType?: string | undefined;
  readonly v2ItemVisibility?: string | undefined;
  /** Caller already resolved live reasoning text for streaming entries. */
  readonly liveResolved?: boolean | undefined;
}

const LIVE_EDGE_PX = 4;

const THINKING_BODY_CLASS_NAME =
  "my-1.5 max-h-96 cursor-auto space-y-2 overflow-y-auto rounded-xl border border-hairline bg-subcard px-3.5 py-2.5 select-text [&_strong]:font-normal [&_strong]:text-inherit [&_b]:font-normal [&_b]:text-inherit [&_h1]:text-xs [&_h1]:font-normal [&_h1]:text-inherit [&_h2]:text-xs [&_h2]:font-normal [&_h2]:text-inherit [&_h3]:text-xs [&_h3]:font-normal [&_h3]:text-inherit [&_h4]:text-xs [&_h4]:font-normal [&_h4]:text-inherit [&_h5]:font-normal [&_h5]:text-inherit [&_h6]:font-normal [&_h6]:text-inherit [&_p]:text-inherit [&_li]:text-inherit [&_blockquote]:text-inherit [&_code]:text-inherit";

function resolveSegments(
  entries: ReadonlyArray<TimelineWorkEntry> | undefined,
  segments: ReadonlyArray<ClaudeThinkingSegment> | undefined,
  markdown: string | null | undefined,
  active: boolean | undefined,
  activityCtx: TimelineRowActivityState | null,
  liveResolved = false,
): ReadonlyArray<ClaudeThinkingSegment> {
  if (segments && segments.length > 0) return segments;
  if (entries && entries.length > 0) {
    return entries.map((entry) => {
      const item = entry.projectedItem?.item;
      const reasoningItemId =
        !liveResolved && item?.type === "reasoning" && item.streaming ? item.id : undefined;
      return {
        id: entry.id,
        markdown: (entry.detail ?? "").trim(),
        streaming: Boolean(
          (item?.type === "reasoning" && item.streaming) ||
          (activityCtx?.isWorking &&
            entry.runId === activityCtx.latestRunId &&
            entry.toolLifecycleStatus === "inProgress"),
        ),
        ...(reasoningItemId !== undefined ? { reasoningItemId } : {}),
      };
    });
  }
  const trimmed = (markdown ?? "").trim();
  return trimmed ? [{ id: "thinking-0", markdown: trimmed, streaming: Boolean(active) }] : [];
}

function ClaudeThinkingSegmentMarkdown({
  segment,
  onLiveTextUpdate,
}: {
  readonly segment: ClaudeThinkingSegment;
  readonly onLiveTextUpdate: () => void;
}) {
  const ctx = use(TimelineRowCtx) as TimelineRowSharedState | null;
  const liveText = useReasoningText(
    segment.reasoningItemId !== undefined ? (ctx?.threadRef ?? null) : null,
    segment.reasoningItemId,
  );
  const text = (liveText ?? segment.markdown).trim();
  useLayoutEffect(() => {
    if (segment.reasoningItemId !== undefined) onLiveTextUpdate();
  });
  if (text.length === 0) return null;

  return (
    <ChatMarkdown
      className="text-inherit"
      text={text}
      cwd={ctx?.markdownCwd}
      threadRef={ctx?.threadRef ?? undefined}
      {...(ctx?.skills ? { skills: ctx.skills } : {})}
      isStreaming={Boolean(segment.streaming)}
      headingLevelOffset={MESSAGE_HEADING_LEVEL}
      onUseArtifactTemplate={ctx?.onUseArtifactTemplate}
      onImageExpand={ctx?.onImageExpand}
      lineBreaks
    />
  );
}

export function ClaudeThinkingBody(props: {
  readonly entries?: ReadonlyArray<TimelineWorkEntry> | undefined;
  readonly segments?: ReadonlyArray<ClaudeThinkingSegment> | undefined;
  readonly markdown?: string | null | undefined;
  readonly active?: boolean | undefined;
  readonly followLive?: boolean | undefined;
  readonly className?: string | undefined;
}) {
  const activityCtx = use(TimelineRowActivityCtx) as TimelineRowActivityState | null;
  const resolved = resolveSegments(
    props.entries,
    props.segments,
    props.markdown,
    props.active,
    activityCtx,
  ).filter((segment) => segment.markdown.length > 0 || segment.reasoningItemId !== undefined);
  const shouldFollowLive = props.followLive ?? resolved.some((segment) => segment.streaming);

  const scrollerRef = useRef<HTMLDivElement>(null);
  const atLiveEdgeRef = useRef(true);
  const scrollToLiveEdge = () => {
    const scroller = scrollerRef.current;
    if (shouldFollowLive && atLiveEdgeRef.current && scroller) {
      scroller.scrollTop = scroller.scrollHeight;
    }
  };
  useLayoutEffect(scrollToLiveEdge);

  if (resolved.length === 0) return null;

  return (
    <div
      ref={scrollerRef}
      data-claude-thinking-body
      onScroll={(event) => {
        const { scrollHeight, scrollTop, clientHeight } = event.currentTarget;
        atLiveEdgeRef.current = scrollHeight - scrollTop - clientHeight <= LIVE_EDGE_PX;
      }}
      onClick={(event) => event.stopPropagation()}
      onPointerDown={(event) => event.stopPropagation()}
      className={cn(THINKING_BODY_CLASS_NAME, props.className)}
    >
      {resolved.map((segment) => (
        <ClaudeThinkingSegmentMarkdown
          key={segment.id}
          segment={segment}
          onLiveTextUpdate={scrollToLiveEdge}
        />
      ))}
    </div>
  );
}

export function ClaudeThinkingBlock(props: ClaudeThinkingBlockProps) {
  const activityCtx = use(TimelineRowActivityCtx) as TimelineRowActivityState | null;
  const [uncontrolledExpanded, setUncontrolledExpanded] = useState(props.defaultExpanded ?? false);
  const resolved = resolveSegments(
    props.entries,
    props.segments,
    props.markdown,
    props.active,
    activityCtx,
    props.liveResolved,
  );
  const nonEmpty = resolved.filter((segment) => segment.markdown.length > 0);
  const isActive =
    props.active ??
    (resolved.some((segment) => segment.streaming) ||
      Boolean(props.entries?.some((entry) => entry.toolLifecycleStatus === "inProgress")));
  const combinedMarkdown = nonEmpty.map((segment) => segment.markdown).join("\n\n");
  const summary = deriveThinkingSummary(combinedMarkdown, {
    active: isActive,
    durationSeconds: props.durationSeconds,
  });
  const displayTitle = props.title ?? summary.title;
  const isExpandable = props.canExpand ?? nonEmpty.length > 0;
  const isExpanded = isExpandable && (props.expanded ?? uncontrolledExpanded);

  const handleToggle = () => {
    if (!isExpandable) return;
    if (props.onToggle) {
      props.onToggle();
      return;
    }
    setUncontrolledExpanded((prev) => !prev);
  };

  return (
    <ActivityRowTrigger
      label={displayTitle}
      accessibleLabel={props.accessibleLabel ?? displayTitle}
      tooltip={props.tooltip}
      expanded={isExpanded}
      canExpand={isExpandable}
      running={isActive}
      onToggle={isExpandable ? handleToggle : undefined}
      workEntryId={props.workEntryId}
      v2ItemType={props.v2ItemType ?? "reasoning"}
      v2ItemVisibility={props.v2ItemVisibility}
    >
      {isExpanded ? (
        <ClaudeThinkingBody segments={nonEmpty} active={isActive} followLive={props.followLive} />
      ) : null}
    </ActivityRowTrigger>
  );
}
