import { TimelinePendingApprovalRow } from "./TimelinePendingApprovalRow";
import { WorkLogButton, WorkLogList, WorkLogRow } from "./WorkLog";
import type { TurnItemId, WorktreeSetupSnapshot } from "@coop-code/contracts";
import { type ToolActivityIcon } from "@coop-code/contracts";
import {
  liveThoughtLine,
  resolveViewedImageAsset,
  workEntriesViewedImagePaths,
} from "@coop-code/client-runtime/work-log/presentation";
import { resolveWorkGroupScrollAnchor } from "@coop-code/client-runtime/work-log/scroll-anchor";
import { useAssetUrls } from "~/assets/assetUrls";
import { observeResize } from "~/lib/observeResize";
import { tickTextContent } from "~/lib/tickTextContent";
import { msg, T, useGT, useLocale, useMessages } from "gt-react";
import { memo, use, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { LegendList, type LegendListRef } from "@legendapp/list/react";
import { workEntryDisplayIndicatesToolFailure } from "../../session-logic";
import { useAssistantMessageText, useReasoningText } from "../../state/entities";
import ChatMarkdown from "../ChatMarkdown";
import { assetMediaActionsSource } from "./ChatMarkdownMedia";
import { ChevronDownIcon, Minimize2Icon } from "lucide-react";
import { Button } from "../ui/button";
import { getVirtualizedScrollFadeClassName } from "../ui/scroll-area";
import {
  liveWorkEntryLabel,
  resolveWorkGroupScrollIndex,
  shouldFollowWorkGroupAppend,
  workEntryDisplayLabel,
  workEntryIsVisibleInGroup,
  type LiveAnswerPreviewTarget,
  type MessagesTimelineRow,
} from "./MessagesTimeline.logic";
import { Popover, PopoverPopup, PopoverTrigger } from "../ui/popover";
import { WorktreeSetupCard } from "./WorktreeSetupCard";
import { cn } from "~/lib/utils";
import {
  TimelineRowCtx,
  TimelineRowActivityCtx,
  WorkGroupViewCtx,
  type WorkGroupViewedImage,
  type TimelineWorkEntry,
  type TimelineRow,
} from "./timelineRowContext";
import { ActivityStatusDot } from "./TimelineRowParts";
import { type WorkEntryIconName, ToolActivityIconView } from "./TimelineToolActivityIcon";
import {
  useThreadReadTarget,
  threadReadLabel,
  ThreadReadLabel,
  SimpleWorkEntryRow,
} from "./TimelineWorkEntryRow";
import {
  thoughtPreviewPlugins,
  THOUGHT_PREVIEW_SOURCE_MAX_LENGTH,
  toolGroupSummaryIconName,
} from "./TimelineWorkEntryRow.logic";
import {
  collapsePollingWorkEntries,
  dedupeBilingualLabel,
  localizeBuiltinToolLabel,
  type CollapsedActivityEntry,
} from "./activityGroup.logic";
import { ClaudeThinkingBody } from "./ClaudeThinkingBlock";
import { unwrapCoopGatewayWorkEntry } from "./coopGatewayTool.logic";
import { isApiDelegateTool, parseApiDelegateData } from "./toolCallDisplay.logic";
import { formatWorkingTimerNow } from "./TimelineWorkGroupRows.logic";

const CANCELLED_REQUEST_LABEL = msg("Cancelled");

function cancelledRequestDisplayLabel(
  entry: TimelineWorkEntry,
  workspaceRoot: string | undefined,
  m: ReturnType<typeof useMessages>,
  baseLabel?: string,
): string | undefined {
  const item = entry.projectedItem?.item;
  if (
    (item?.type !== "approval_request" && item?.type !== "user_input_request") ||
    item.status !== "cancelled"
  ) {
    return undefined;
  }
  const heading = baseLabel ?? workEntryDisplayLabel(entry, workspaceRoot, m);
  return `${heading} · ${m(CANCELLED_REQUEST_LABEL)}`;
}

export const WorkGroupSection = memo(function WorkGroupSection({
  anchorKey,
  disclosureAnchorKey = anchorKey,
  groupedEntries,
  isExpandedToolGroup,
  displayLabel,
}: {
  anchorKey: string;
  disclosureAnchorKey?: string;
  groupedEntries: Extract<MessagesTimelineRow, { kind: "work" }>["groupedEntries"];
  isExpandedToolGroup: boolean;
  displayLabel?: string | undefined;
}) {
  const {
    workspaceRoot,
    routeThreadKey,
    onToggleWorkEntry,
    onWorkEntryContentReady,
    pendingApprovals,
  } = use(TimelineRowCtx);
  const gt = useGT();
  const m = useMessages();
  const nonEmptyEntries = groupedEntries.filter((entry) => {
    const item = entry.projectedItem?.item;
    return (
      (item?.type === "approval_request" && pendingApprovals.has(item.requestId)) ||
      workEntryIsVisibleInGroup(entry, isExpandedToolGroup)
    );
  });

  const collapsedEntries = collapsePollingWorkEntries(nonEmptyEntries);

  if (collapsedEntries.length === 0) return null;
  if (isExpandedToolGroup && collapsedEntries.every((entry) => entry.itemType === "reasoning")) {
    return <ClaudeThinkingBody entries={collapsedEntries} />;
  }
  if (isExpandedToolGroup) {
    return (
      <ExpandedWorkGroupEntries
        key={`${routeThreadKey}:${anchorKey}`}
        anchorKey={anchorKey}
        disclosureAnchorKey={disclosureAnchorKey}
        entries={collapsedEntries}
        groupedEntries={groupedEntries}
        workspaceRoot={workspaceRoot}
      />
    );
  }

  return (
    <section aria-label={gt("Activity")}>
      {collapsedEntries.map((workEntry) => {
        const item = workEntry.projectedItem?.item;
        const cancelledLabel =
          item?.type === "approval_request" && pendingApprovals.has(item.requestId)
            ? undefined
            : cancelledRequestDisplayLabel(workEntry, workspaceRoot, m, displayLabel);
        return (
          <SimpleWorkEntryRow
            key={workEntry.id}
            workEntry={workEntry}
            pollCount={workEntry.pollCount}
            workspaceRoot={workspaceRoot}
            displayLabel={cancelledLabel ?? displayLabel}
            onToggleEntry={(collapsed) =>
              onToggleWorkEntry(disclosureAnchorKey, collapsed, workEntry.id)
            }
            onContentReady={() => onWorkEntryContentReady?.(disclosureAnchorKey, workEntry.id)}
          />
        );
      })}
    </section>
  );
});

function WorkingTimer({ createdAt }: { createdAt: string }) {
  const { activeThreadEnvironmentId } = use(TimelineRowCtx);
  return (
    <span
      ref={tickTextContent(() => formatWorkingTimerNow(createdAt, activeThreadEnvironmentId), true)}
      className="tabular-nums"
    />
  );
}

const compactWorkEntryHeight = 24;

// The thumbnail strip below the group is its own virtualized row, so the gallery an expanded
// entry opens is built from the same entries rather than from the strip's mounted images.
function useWorkGroupViewedImages(
  groupedEntries: ReadonlyArray<TimelineWorkEntry>,
): ReadonlyArray<WorkGroupViewedImage> {
  const { threadRef, workspaceRoot, activeThreadEnvironmentId } = use(TimelineRowCtx);
  const gt = useGT();
  const fallbackName = gt("image", { $context: "fallback name of an image without alt text" });
  const viewed = threadRef
    ? workEntriesViewedImagePaths(groupedEntries).flatMap((path) => {
        const asset = resolveViewedImageAsset(path, {
          threadId: threadRef.threadId,
          workspaceRoot,
        });
        return asset ? [{ path, asset }] : [];
      })
    : [];
  const environmentId = threadRef?.environmentId ?? activeThreadEnvironmentId;
  const urls = useAssetUrls(
    environmentId,
    viewed.map(({ asset }) => asset.resource),
  );
  return viewed.map(({ path, asset }, index) => {
    const url = urls[index];
    if (!url) return { path, item: null };
    const src = url + asset.srcFragment;
    const name = asset.alt.trim() || fallbackName;
    return {
      path,
      item: {
        src,
        name,
        actionsSource: assetMediaActionsSource({
          environmentId,
          resource: asset.resource,
          kind: "image",
          name: asset.alt || fallbackName,
          src,
          workspaceRoot,
        }),
      },
    };
  });
}

function ExpandedWorkGroupEntries({
  anchorKey,
  disclosureAnchorKey,
  entries,
  groupedEntries,
  workspaceRoot,
}: {
  anchorKey: string;
  disclosureAnchorKey: string;
  entries: CollapsedActivityEntry<TimelineWorkEntry>[];
  groupedEntries: ReadonlyArray<TimelineWorkEntry>;
  workspaceRoot: string | undefined;
}) {
  const {
    workGroupViewState: viewState,
    onToggleWorkEntry,
    onWorkEntryContentReady,
    pendingApprovals,
  } = use(TimelineRowCtx);
  const gt = useGT();
  const m = useMessages();
  const [initialScrollIndex] = useState(() =>
    resolveWorkGroupScrollIndex(entries, viewState.scrollPositions.get(anchorKey)),
  );
  const [restoringPosition, setRestoringPosition] = useState(initialScrollIndex !== undefined);
  const listRef = useRef<LegendListRef>(null);
  const [expandedContentHeight, setExpandedContentHeight] = useState(0);
  const [fades, setFades] = useState({ top: false, bottom: false, viewportHeight: 0 });
  const [appendState, setAppendState] = useState({ entries, follow: false });
  // Capture the pre-change edge once per incoming array, before new layout
  // metrics arrive. Edge/viewport changes never turn a status update into a follow.
  if (appendState.entries !== entries) {
    setAppendState({
      entries,
      follow:
        fades.viewportHeight > 0 &&
        shouldFollowWorkGroupAppend(appendState.entries, entries, fades.bottom ? Infinity : 0),
    });
  }

  const viewedImages = useWorkGroupViewedImages(groupedEntries);
  const groupView = {
    state: viewState,
    viewedImages,
    onToggleEntry: (collapsed: boolean, entryId: string) =>
      onToggleWorkEntry(disclosureAnchorKey, collapsed, entryId),
    onContentReady: (entryId: string) => onWorkEntryContentReady?.(disclosureAnchorKey, entryId),
  };
  const updateScrollFades = () => {
    const element = listRef.current?.getScrollableNode();
    if (!element) return;
    const distanceFromEnd = element.scrollHeight - element.clientHeight - element.scrollTop;
    const viewportHeight = element.clientHeight;
    const top = element.scrollTop > 1;
    const bottom = distanceFromEnd > 1;
    setFades((previous) =>
      previous.top === top &&
      previous.bottom === bottom &&
      previous.viewportHeight === viewportHeight
        ? previous
        : { top, bottom, viewportHeight },
    );
  };

  const handleScroll = () => {
    const state = listRef.current?.getState();
    const position = state && resolveWorkGroupScrollAnchor(state);
    if (position) {
      viewState.scrollPositions.set(anchorKey, {
        entryId: position.rowId,
        offset: position.offsetWithinRow,
      });
    }
    updateScrollFades();
  };

  const handleLoad = () => {
    const list = listRef.current;
    const element = list?.getScrollableNode();
    if (initialScrollIndex && list && element) {
      // Bootstrap can report the restored target before the DOM has applied it.
      // Reconcile once at load, before releasing the measured anchor row.
      const offset = Math.max(
        0,
        Math.min(list.getState().scroll, element.scrollHeight - element.clientHeight),
      );
      if (Math.abs(element.scrollTop - offset) > 1) {
        void list.scrollToOffset({ offset, animated: false });
      }
    }
    setRestoringPosition(false);
  };

  useLayoutEffect(() => {
    const element = listRef.current?.getScrollableNode();
    if (!element) return;
    updateScrollFades();
    const content = element.firstElementChild;
    return observeResize(content ? [element, content] : element, updateScrollFades);
  }, [updateScrollFades]);

  const renderEntry = ({ item }: { item: CollapsedActivityEntry<TimelineWorkEntry> }) => {
    const projected = item.projectedItem?.item;
    const cancelledLabel =
      projected?.type === "approval_request" && pendingApprovals.has(projected.requestId)
        ? undefined
        : cancelledRequestDisplayLabel(item, workspaceRoot, m);
    return (
      <SimpleWorkEntryRow
        key={item.id}
        workEntry={item}
        pollCount={item.pollCount}
        workspaceRoot={workspaceRoot}
        displayLabel={cancelledLabel}
      />
    );
  };

  const updateExpandedContentHeight = () => {
    const state = listRef.current?.getState();
    let height = 0;
    for (const entryId of viewState.expandedEntries) {
      if (state?.indexByKey(entryId) === undefined) continue;
      height += Math.max(
        0,
        (state.sizes.get(entryId) ?? compactWorkEntryHeight) - compactWorkEntryHeight,
      );
    }
    setExpandedContentHeight(height);
  };

  useLayoutEffect(updateExpandedContentHeight, [entries, updateExpandedContentHeight]);

  return (
    <WorkGroupViewCtx value={groupView}>
      <WorkLogList>
        <LegendList
          ref={listRef}
          data={entries}
          extraData={workspaceRoot}
          keyExtractor={workEntryKey}
          renderItem={renderEntry}
          estimatedItemSize={compactWorkEntryHeight}
          drawDistance={240}
          recycleItems
          {...(initialScrollIndex ? { initialScrollIndex } : {})}
          maintainScrollAtEnd={
            appendState.follow ? { animated: false, on: { dataChange: true } } : false
          }
          maintainScrollAtEndThreshold={1 / Math.max(1, fades.viewportHeight)}
          // Measure the restored row even when an intra-row offset puts its
          // estimated bounds outside the list's small bootstrap render window.
          {...(restoringPosition && initialScrollIndex
            ? { alwaysRender: { indices: [initialScrollIndex.index] } }
            : {})}
          maintainVisibleContentPosition
          onLoad={handleLoad}
          onScroll={handleScroll}
          onLayout={updateScrollFades}
          onItemSizeChanged={updateExpandedContentHeight}
          tabIndex={0}
          role="region"
          aria-label={gt("Tool calls")}
          data-tool-group-scroll
          style={{ maxHeight: `calc(min(18rem, 50dvh) + ${expandedContentHeight}px)` }}
          className={cn(
            "scrollbar-gutter-stable scroll-py-6 overflow-x-hidden rounded-xl focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
            getVirtualizedScrollFadeClassName(fades),
          )}
        />
      </WorkLogList>
    </WorkGroupViewCtx>
  );
}

const workEntryKey = (entry: TimelineWorkEntry) => entry.id;

export function WorkingTimelineRow({ row }: { row: Extract<TimelineRow, { kind: "working" }> }) {
  const { isCompacting, isPreparingWorktree, backgroundWorktreeSetup } =
    use(TimelineRowActivityCtx);
  const compacting = row.compacting === true || isCompacting;
  const label = isPreparingWorktree ? (
    <T>Setting up worktree…</T>
  ) : compacting ? (
    <CompactingLabel createdAt={row.createdAt} />
  ) : row.createdAt ? (
    <T>
      Working for <WorkingTimer createdAt={row.createdAt} />
    </T>
  ) : (
    <T>Working...</T>
  );
  return (
    <div className="border-b border-hairline pb-2 pt-1">
      <div className="flex min-h-6 min-w-0 items-center gap-2 text-(length:--activity-label-size) leading-4.5 text-text-muted tabular-nums">
        <ActivityStatusDot />
        <span className="min-w-0 truncate">{label}</span>
        {backgroundWorktreeSetup ? (
          <BackgroundWorktreeSetupChip snapshot={backgroundWorktreeSetup} />
        ) : null}
      </div>
    </div>
  );
}

function BackgroundWorktreeSetupChip({ snapshot }: { snapshot: WorktreeSetupSnapshot }) {
  const ctx = use(TimelineRowCtx);
  const gt = useGT();
  const script = snapshot.setupScript;
  const terminalId = typeof script === "string" ? null : script?.terminalId;
  const openTerminal = ctx.onOpenWorktreeSetupTerminal;
  const onOpenTerminal = openTerminal && terminalId ? () => openTerminal(terminalId) : null;
  const scriptName = typeof script === "string" ? script : (script?.name ?? gt("Setup script"));
  return (
    <Popover>
      <PopoverTrigger
        render={
          <Button
            variant="ghost-muted"
            size="micro"
            className="ml-auto min-w-0 shrink-0"
            aria-label={gt(
              "Background setup is still running: {scriptName}. Show setup progress.",
              { scriptName },
            )}
          />
        }
      >
        <ActivityStatusDot />
        <span className="truncate">
          <T>Background setup</T>
        </span>
      </PopoverTrigger>
      <PopoverPopup side="bottom" align="end" width="lg" padding="compact">
        <WorktreeSetupCard
          snapshot={snapshot}
          embedded
          onCancel={null}
          onWorkLocally={null}
          onOpenTerminal={onOpenTerminal}
        />
      </PopoverPopup>
    </Popover>
  );
}

function CompactingLabel({ createdAt }: { createdAt: string | null }) {
  return (
    <span className="inline-flex items-center gap-1.5 tabular-nums">
      <Minimize2Icon aria-hidden="true" className="size-3" />
      {createdAt ? (
        <span>
          <T>
            Compacting for <WorkingTimer createdAt={createdAt} />
          </T>
        </span>
      ) : (
        <T>Compacting…</T>
      )}
    </span>
  );
}

function LiveThinkingActivityLabel({
  target,
  fallback,
}: {
  readonly target: LiveAnswerPreviewTarget | null;
  readonly fallback: string;
}) {
  const ctx = use(TimelineRowCtx);
  const assistantText = useAssistantMessageText(
    target?.kind === "assistant_message" ? ctx.threadRef : null,
    target?.kind === "assistant_message" ? target.itemId : undefined,
  );
  const reasoningText = useReasoningText(
    target?.kind === "reasoning" ? ctx.threadRef : null,
    target?.kind === "reasoning" ? target.itemId : undefined,
  );
  if (target === null) return fallback;
  if (target.kind === "static") return target.text;
  const raw =
    target.kind === "assistant_message"
      ? (assistantText ?? target.fallbackText)
      : (reasoningText ?? target.fallbackText);
  return liveThoughtLine(raw) || fallback;
}

export function ThinkingTimelineRow({ row }: { row: Extract<TimelineRow, { kind: "thinking" }> }) {
  const ctx = use(TimelineRowCtx);
  const gt = useGT();
  const m = useMessages();
  const {
    isCompacting,
    isPreparingWorktree,
    awaitingUser,
    liveAnswerPreviewTarget,
    providerStartingLabel,
  } = use(TimelineRowActivityCtx);
  if (isPreparingWorktree || isCompacting) return <WorkLogRow label="" />;
  // A failed group keeps this disclosure while an approval or question waits, but nothing is thinking then.
  const live = !awaitingUser && ctx.pendingApprovals.size === 0;
  const staticLabel =
    (providerStartingLabel === null ? null : m(providerStartingLabel)) ?? row.label ?? null;
  const activity = (
    <LiveActivityRow
      label={
        staticLabel ?? (
          <LiveThinkingActivityLabel target={liveAnswerPreviewTarget} fallback={gt("Thinking")} />
        )
      }
      active={live}
    />
  );
  const { groupId } = row;
  if (groupId === undefined) return activity;
  return (
    <button
      type="button"
      className="group/live-work flex min-h-6 w-full max-w-full cursor-pointer items-center rounded-xl text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
      aria-expanded={row.expanded === true}
      onClick={() => ctx.onToggleWorkGroup(groupId, row.id)}
    >
      {activity}
      <ChevronDownIcon
        aria-hidden
        className="ms-1 size-3.5 shrink-0 text-text-muted group-aria-expanded/live-work:rotate-180"
      />
    </button>
  );
}

function LiveActivityRow({
  label,
  failed = false,
  active = false,
}: {
  label: ReactNode;
  failed?: boolean;
  active?: boolean;
}) {
  return (
    <div
      className={cn(
        "flex min-h-6 min-w-0 max-w-full items-center gap-1.5 text-(length:--activity-label-size) leading-4.5 tabular-nums",
        failed
          ? "text-destructive-foreground"
          : "text-text-muted group-hover/live-work:text-text-primary group-focus-visible/live-work:text-text-primary",
      )}
    >
      {active && !failed && <ActivityStatusDot />}
      <span className="min-w-0 truncate">{label}</span>
    </div>
  );
}

function LiveWorkEntryButton({
  row,
  displayLabel,
  label,
  threadLabel,
  failed,
  streamingThoughtId,
  streamingEntryId,
}: {
  readonly row: Extract<TimelineRow, { kind: "work-live" }>;
  readonly displayLabel: string;
  readonly label: string;
  readonly threadLabel: ReturnType<typeof threadReadLabel>;
  readonly failed: boolean;
  readonly streamingThoughtId: TurnItemId | undefined;
  readonly streamingEntryId: TurnItemId | undefined;
}) {
  const ctx = use(TimelineRowCtx);
  const gt = useGT();
  const liveThoughtText = useReasoningText(
    streamingThoughtId !== undefined ? ctx.threadRef : null,
    streamingThoughtId,
  );
  const distinctEntryId =
    streamingEntryId !== undefined && streamingEntryId !== streamingThoughtId
      ? streamingEntryId
      : undefined;
  const liveEntryText = useReasoningText(
    distinctEntryId !== undefined ? ctx.threadRef : null,
    distinctEntryId,
  );
  const thoughtDetail = liveThoughtText ?? row.thought?.detail ?? "";
  const entryDetail =
    (streamingEntryId !== undefined && streamingEntryId === streamingThoughtId
      ? liveThoughtText
      : liveEntryText) ?? row.entry.detail;
  const thoughtLine =
    row.thought && !row.expanded
      ? liveThoughtLine(thoughtDetail.slice(0, THOUGHT_PREVIEW_SOURCE_MAX_LENGTH))
      : "";
  const thoughtIsStatus = thoughtLine !== "" && row.entry === row.thought;

  return (
    <button
      type="button"
      className={cn(
        "group/live-work flex w-full max-w-full cursor-pointer rounded-xl text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
        thoughtLine ? "flex-col items-start" : "min-h-6 items-center",
      )}
      aria-label={
        failed
          ? gt("{label}, tool call failed", {
              label: `${thoughtLine ? `${thoughtLine} ` : ""}${threadLabel?.text ?? displayLabel}`,
            })
          : undefined
      }
      aria-expanded={row.expanded}
      onClick={() => ctx.onToggleWorkGroup(row.groupId, row.id)}
    >
      {thoughtLine ? (
        <span className="my-1.5 line-clamp-4 w-full rounded-xl border border-hairline bg-subcard px-3 py-2 text-(length:--activity-label-size) leading-relaxed text-text-muted">
          <ChatMarkdown
            inline
            text={thoughtLine}
            cwd={ctx.markdownCwd}
            parseRawHtml={false}
            extraRemarkPlugins={thoughtPreviewPlugins(gt("Thought"))}
          />
        </span>
      ) : null}
      <div className="flex max-w-full min-w-0 items-center gap-1">
        <LiveActivityRow
          label={
            thoughtIsStatus ? (
              row.active ? (
                gt("Thinking")
              ) : (
                gt("Thought")
              )
            ) : row.entry.itemType === "reasoning" ? (
              <ChatMarkdown
                inline
                text={(entryDetail ?? label).slice(0, THOUGHT_PREVIEW_SOURCE_MAX_LENGTH)}
                cwd={ctx.markdownCwd}
                parseRawHtml={false}
                extraRemarkPlugins={
                  row.active
                    ? thoughtPreviewPlugins(gt("Thinking"))
                    : thoughtPreviewPlugins(gt("Thought"))
                }
              />
            ) : threadLabel ? (
              <ThreadReadLabel
                label={threadLabel}
                environmentId={ctx.activeThreadEnvironmentId}
                linked={false}
              />
            ) : (
              displayLabel
            )
          }
          failed={failed}
          active={row.active}
        />
        <ChevronDownIcon
          aria-hidden
          className="size-3.5 shrink-0 text-text-muted group-aria-expanded/live-work:rotate-180"
        />
      </div>
    </button>
  );
}

export function LiveWorkEntryTimelineRow({
  row,
}: {
  row: Extract<TimelineRow, { kind: "work-live" }>;
}) {
  const ctx = use(TimelineRowCtx);
  const m = useMessages();
  const locale = useLocale();
  const preferCjk = /^zh\b/i.test(locale);
  const normalizedEntry = unwrapCoopGatewayWorkEntry(row.entry);
  const threadTarget = useThreadReadTarget(normalizedEntry, ctx.activeThreadEnvironmentId);
  const rawLabel = liveWorkEntryLabel(normalizedEntry, ctx.workspaceRoot, row.active, m);
  const threadLabel = threadReadLabel(rawLabel, normalizedEntry, threadTarget, m);
  const liveToolName =
    normalizedEntry.structuredPayload?.type === "dynamic_tool"
      ? normalizedEntry.structuredPayload.toolName
      : (normalizedEntry.toolTitle ?? null);
  const liveDelegate =
    isApiDelegateTool(liveToolName) && normalizedEntry.structuredPayload?.type === "dynamic_tool"
      ? parseApiDelegateData(
          normalizedEntry.structuredPayload.input,
          normalizedEntry.structuredPayload.output,
          {
            workspaceRoot: ctx.workspaceRoot,
          },
        )
      : null;
  const label = liveDelegate?.hasSpecificTitle
    ? liveDelegate.collapsedTitle
    : localizeBuiltinToolLabel(rawLabel, ctx.workspaceRoot, preferCjk);

  const item = row.entry.projectedItem?.item;
  const pendingApproval =
    item?.type === "approval_request" ? ctx.pendingApprovals.get(item.requestId) : undefined;
  if (pendingApproval) return <TimelinePendingApprovalRow approval={pendingApproval} />;

  const displayLabel =
    cancelledRequestDisplayLabel(row.entry, ctx.workspaceRoot, m, label) ?? label;
  const failed = workEntryDisplayIndicatesToolFailure(row.entry);
  const thoughtItem = row.thought?.projectedItem?.item;
  const streamingThoughtId =
    !row.expanded && thoughtItem?.type === "reasoning" && thoughtItem.streaming
      ? thoughtItem.id
      : undefined;
  const streamingEntryId = item?.type === "reasoning" && item.streaming ? item.id : undefined;

  return (
    <LiveWorkEntryButton
      row={row}
      displayLabel={displayLabel}
      label={label}
      threadLabel={threadLabel}
      failed={failed}
      streamingThoughtId={streamingThoughtId}
      streamingEntryId={streamingEntryId}
    />
  );
}

export function WorkGroupToggleTimelineRow({
  row,
}: {
  row: Extract<TimelineRow, { kind: "work-toggle" }>;
}) {
  const ctx = use(TimelineRowCtx);
  return (
    <WorkGroupHeader
      label={row.summary}
      iconName={row.toolSurface ?? toolGroupSummaryIconName(row.summaryKind)}
      toolIcon={row.toolIcon}
      failed={row.hasFailure}
      expanded={row.expanded}
      onToggle={() => ctx.onToggleWorkGroup(row.groupId, row.id)}
    />
  );
}

function WorkGroupHeader(props: {
  label: string;
  iconName: WorkEntryIconName;
  toolIcon?: ToolActivityIcon | undefined;
  failed?: boolean | undefined;
  expanded: boolean;
  onToggle: () => void;
}) {
  const gt = useGT();
  const locale = useLocale();
  const displayLabel = dedupeBilingualLabel(props.label, /^zh\b/i.test(locale));
  return (
    <WorkLogButton
      aria-label={
        props.failed ? gt("{label}, tool call failed", { label: displayLabel }) : displayLabel
      }
      aria-expanded={props.expanded}
      onClick={props.onToggle}
      icon={
        <ToolActivityIconView
          icon={props.toolIcon}
          fallbackName={props.iconName}
          strokeWidth={1.5}
          className="size-3.5 shrink-0 text-text-muted"
          muted
        />
      }
      label={
        <span
          style={props.failed ? { color: "var(--cmd-trigger-error)" } : undefined}
          className="flex w-fit max-w-full min-w-0 items-center gap-1.5 text-(length:--activity-label-size) leading-4.5 tabular-nums group-hover/timeline-row:text-text-primary group-focus-visible/timeline-row:text-text-primary"
        >
          <span className="min-w-0 truncate">{displayLabel}</span>
          <ChevronDownIcon
            aria-hidden
            className={cn(
              "size-3.5 shrink-0 opacity-75 motion-safe:transition-transform",
              !props.expanded && "-rotate-90",
            )}
          />
        </span>
      }
    />
  );
}
