import {
  turnItemDetailRevision,
  turnItemNeedsDetailFetch,
  turnItemOutputText,
} from "@coop-code/client-runtime/work-log/item-detail";
import type { OrchestrationV2TurnItem } from "@coop-code/contracts";
import {
  collectToolFilePaths,
  dedupeToolFilePaths,
  parseSkillFilePath,
} from "@coop-code/shared/toolActivity";
import * as DateTime from "effect/DateTime";
import { useGT } from "gt-react";
import { use } from "react";

import { workEntryDisplayIndicatesToolFailure } from "../../session-logic";
import { useReasoningText } from "../../state/entities";
import { useTurnItemDetail } from "../../state/queries";
import { ClaudeFileReadCard } from "./ClaudeFileReadCard";
import { ClaudeThinkingBlock } from "./ClaudeThinkingBlock";
import { deriveFileReadFailureDetails } from "./fileReadDisplay.logic";
import {
  TimelineRowCtx,
  useInitialOutputReady,
  type TimelineWorkEntry,
} from "./timelineRowContext";

function asObject(value: unknown): Record<string, unknown> | undefined {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

function positiveInt(value: unknown): number | undefined {
  return typeof value === "number" && Number.isInteger(value) && value >= 1 ? value : undefined;
}

function extractReadRange(input: unknown): {
  readonly startLine: number | undefined;
  readonly endLine: number | undefined;
} {
  const outer = asObject(input);
  if (!outer) return { startLine: undefined, endLine: undefined };
  const nested = asObject(outer.rawInput) ?? asObject(outer.input);
  const rec = nested && Object.keys(nested).length > 0 ? nested : outer;
  const range = Array.isArray(rec.view_range) ? rec.view_range : undefined;
  const startLine =
    positiveInt(rec.start_line) ??
    positiveInt(rec.startLine) ??
    positiveInt(rec.StartLine) ??
    positiveInt(rec.offset) ??
    positiveInt(range?.[0]);
  const explicitEnd =
    positiveInt(rec.end_line) ??
    positiveInt(rec.endLine) ??
    positiveInt(rec.EndLine) ??
    positiveInt(range?.[1]);
  const limit = positiveInt(rec.limit);
  const endLine =
    explicitEnd ??
    (startLine !== undefined && limit !== undefined ? startLine + limit - 1 : undefined);
  return { startLine, endLine };
}

export function TimelineThinkingEntryRow(props: {
  readonly workEntry: TimelineWorkEntry;
  readonly tooltip?: string | undefined;
  readonly expanded: boolean;
  readonly onToggle: () => void;
}) {
  const ctx = use(TimelineRowCtx);
  const item = props.workEntry.projectedItem?.item;
  const streamingReasoningId = item?.type === "reasoning" && item.streaming ? item.id : undefined;
  const liveText = useReasoningText(
    streamingReasoningId !== undefined ? ctx.threadRef : null,
    streamingReasoningId,
  );
  const workEntry =
    liveText !== null && liveText !== props.workEntry.detail
      ? { ...props.workEntry, detail: liveText }
      : props.workEntry;
  const durationSeconds =
    item?.startedAt && item.completedAt
      ? (DateTime.toEpochMillis(item.completedAt) - DateTime.toEpochMillis(item.startedAt)) / 1000
      : null;

  return (
    <ClaudeThinkingBlock
      entries={[workEntry]}
      durationSeconds={durationSeconds}
      tooltip={props.tooltip}
      expanded={props.expanded}
      onToggle={props.onToggle}
      workEntryId={props.workEntry.id}
      v2ItemType={item?.type ?? props.workEntry.itemType}
      v2ItemVisibility={props.workEntry.projectedItem?.visibility}
      liveResolved={streamingReasoningId !== undefined}
    />
  );
}

function itemOutputOmitted(item: OrchestrationV2TurnItem | undefined): boolean {
  return (
    item !== undefined &&
    (item.type === "dynamic_tool" || item.type === "command_execution") &&
    item.outputOmitted === true
  );
}

export function TimelineFileReadEntryRow(props: {
  readonly workEntry: TimelineWorkEntry;
  readonly workspaceRoot: string | undefined;
  readonly tooltip?: string | undefined;
  readonly expanded: boolean;
  readonly onToggle: () => void;
  readonly onInitialOutputReady: () => void;
}) {
  const ctx = use(TimelineRowCtx);
  const gt = useGT();
  const projectedItem = props.workEntry.projectedItem;
  const wireItem = projectedItem?.item;
  const fetchesDetail = Boolean(
    props.expanded && projectedItem && wireItem && turnItemNeedsDetailFetch(wireItem),
  );
  const detail = useTurnItemDetail(
    fetchesDetail && projectedItem && wireItem
      ? {
          environmentId: ctx.activeThreadEnvironmentId,
          threadId: projectedItem.sourceThreadId,
          itemId: projectedItem.sourceItemId,
          revision: turnItemDetailRevision(wireItem),
        }
      : null,
    ctx.turnItemSource?.detail,
  );
  const resolvedItem =
    wireItem && detail.data?.item?.type === wireItem.type ? detail.data.item : wireItem;
  const pendingOutput = Boolean(fetchesDetail && resolvedItem === wireItem && detail.isPending);
  useInitialOutputReady(props.expanded && pendingOutput, props.onInitialOutputReady);

  const toolData = asObject(props.workEntry.toolData);
  const rawInput =
    resolvedItem?.type === "dynamic_tool"
      ? resolvedItem.input
      : props.workEntry.structuredPayload?.type === "dynamic_tool"
        ? props.workEntry.structuredPayload.input
        : (toolData?.rawInput ?? toolData?.input);
  const pathOptions = { workspaceRoot: props.workspaceRoot };
  const readPaths =
    props.workEntry.changedFiles && props.workEntry.changedFiles.length > 0
      ? dedupeToolFilePaths(props.workEntry.changedFiles, pathOptions)
      : rawInput !== undefined
        ? collectToolFilePaths(
            toolData?.locations !== undefined
              ? { input: rawInput, locations: toolData.locations }
              : { input: rawInput },
            pathOptions,
          )
        : collectToolFilePaths(toolData, pathOptions);
  const parsedSkillRead =
    readPaths.length === 1 && readPaths[0] ? parseSkillFilePath(readPaths[0]) : undefined;
  const skillDisplayTitle = parsedSkillRead?.isKnownSkillsLayout
    ? gt("Skill: {name}", { name: parsedSkillRead.inferredName })
    : undefined;
  const { startLine, endLine } = extractReadRange(rawInput);
  const rawText = resolvedItem
    ? turnItemOutputText(resolvedItem)
    : props.workEntry.detail?.trim() || null;
  const outputError =
    resolvedItem !== wireItem
      ? null
      : detail.data?.item === null
        ? gt("Output is no longer available.")
        : detail.error;
  const failed = workEntryDisplayIndicatesToolFailure(props.workEntry);
  const needsDetailFetch = Boolean(wireItem && turnItemNeedsDetailFetch(wireItem));
  const outputOmitted =
    itemOutputOmitted(wireItem) ||
    itemOutputOmitted(resolvedItem) ||
    itemOutputOmitted(props.workEntry.structuredPayload) ||
    toolData?.outputOmitted === true;
  const failureDetails = deriveFileReadFailureDetails({
    filePath: readPaths[0],
    filePaths: readPaths,
    workspaceRoot: props.workspaceRoot,
    startLine,
    endLine,
    rawInput,
  });
  const canExpand = Boolean(
    needsDetailFetch ||
    outputOmitted ||
    pendingOutput ||
    rawText ||
    outputError ||
    (failed && failureDetails.hasContext),
  );

  return (
    <ClaudeFileReadCard
      rawText={rawText}
      filePath={readPaths[0]}
      filePaths={readPaths}
      rawInput={rawInput}
      displayTitle={skillDisplayTitle}
      workspaceRoot={props.workspaceRoot}
      startLine={startLine}
      endLine={endLine}
      extraFileCount={Math.max(0, readPaths.length - 1)}
      expanded={props.expanded}
      canExpand={canExpand}
      onToggle={props.onToggle}
      running={props.workEntry.toolLifecycleStatus === "inProgress"}
      failed={failed}
      pendingOutput={pendingOutput}
      outputError={outputError}
      emptyOutput={Boolean(fetchesDetail && resolvedItem !== wireItem && !rawText)}
      tooltip={props.tooltip}
      workEntryId={props.workEntry.id}
      v2ItemType={wireItem?.type ?? props.workEntry.itemType}
      v2ItemVisibility={projectedItem?.visibility}
    />
  );
}
