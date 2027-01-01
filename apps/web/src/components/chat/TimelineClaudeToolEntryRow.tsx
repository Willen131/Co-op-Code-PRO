import { notificationChildThreadId } from "@coop-code/client-runtime/state/thread-execution";
import {
  turnItemDetailRevision,
  turnItemHasDetail,
  turnItemNeedsDetailFetch,
  turnItemOutputImages,
  turnItemOutputText,
} from "@coop-code/client-runtime/work-log/item-detail";
import {
  resolveViewedImageAsset,
  workEntryViewedImagePath,
} from "@coop-code/client-runtime/work-log/presentation";
import type { OrchestrationV2TurnItem } from "@coop-code/contracts";
import { MCP_APP_OUTPUT_KEY } from "@coop-code/shared/mcpApp";
import { detectSkillToolInvocation } from "@coop-code/shared/toolActivity";
import { T, useGT, useLocale, useMessages } from "gt-react";
import { use, type ReactNode } from "react";

import { workEntryDisplayIndicatesToolFailure } from "../../session-logic";
import { useTurnItemDetail } from "../../state/queries";
import { InlineButton } from "../ui/button";
import { localizeBuiltinToolLabel } from "./activityGroup.logic";
import { ChatMarkdownAssetImage } from "./ChatMarkdownMedia";
import { ClaudeToolCallCard } from "./ClaudeToolCallCard";
import { isGatewayPlaceholderTitle, unwrapDynamicToolFields } from "./coopGatewayTool.logic";
import type { ExpandedImagePreview } from "./ExpandedImagePreview";
import { workGroupImageGallery } from "./markdownImageGallery";
import { workEntryDisplayLabel } from "./MessagesTimeline.logic";
import {
  TimelineRowCtx,
  useInitialOutputReady,
  WorkGroupViewCtx,
  type TimelineWorkEntry,
} from "./timelineRowContext";

function asRecord(value: unknown): Record<string, unknown> | undefined {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

function formatExpertContextPreviewOutput(output: unknown): unknown {
  if (typeof output !== "string") return output;
  const trimmed = output.trim();
  const match =
    /^Context:\s*(\d+)\s+chars;\s*files:\s*(\d+);\s*diffs:\s*(\d+);\s*history:\s*(\d+);\s*images:\s*(\d+);\s*sources:\s*(\d+)\.(?:\s*Requested lines:\s*([^.(]+)\.)?(?:\s*\((\d+\s*ms)\))?$/u.exec(
      trimmed,
    );
  if (!match) return output;
  const [, chars, files, diffs, history, images, sources, lines, elapsed] = match;
  const parts: string[] = [];
  if (Number(chars) > 0) parts.push(`上下文 ${chars} 字符`);
  const counts: ReadonlyArray<readonly [string, string | undefined]> = [
    ["文件", files],
    ["差异", diffs],
    ["历史", history],
    ["图片", images],
    ["来源", sources],
  ];
  for (const [label, value] of counts) {
    if (Number(value) > 0) parts.push(`${label} ${value}`);
  }
  if (lines?.trim()) parts.push(`指定行 ${lines.trim()}`);
  if (elapsed?.trim()) parts.push(elapsed.trim());
  return parts.length > 0 ? parts.join(" · ") : "上下文 0 字符";
}

function resolveToolRawInput(
  workEntry: TimelineWorkEntry,
  resolvedItem: OrchestrationV2TurnItem | undefined,
  toolName: string | null,
): unknown {
  if (toolName === "expert_api_activity") return undefined;
  const candidate =
    resolvedItem?.type === "dynamic_tool"
      ? resolvedItem.input
      : workEntry.structuredPayload?.type === "dynamic_tool"
        ? workEntry.structuredPayload.input
        : undefined;
  if (
    toolName === "expert_context_preview" &&
    ((typeof candidate === "string" && candidate.trim() === "context_preview") ||
      (candidate === undefined &&
        typeof workEntry.toolData === "string" &&
        workEntry.toolData.trim() === "context_preview"))
  ) {
    return undefined;
  }
  const dataRecord = asRecord(workEntry.toolData);
  const rawCandidate =
    candidate !== undefined
      ? candidate
      : dataRecord && "input" in dataRecord
        ? dataRecord.input
        : workEntry.toolData;
  const skill = detectSkillToolInvocation({
    toolName,
    input: rawCandidate,
    changedFiles: workEntry.changedFiles ?? null,
    title: resolvedItem?.title ?? workEntry.toolTitle,
  });
  if (skill?.kind === "tool") return skill.args ? { args: skill.args } : undefined;
  return rawCandidate;
}

function resolveToolRawOutput(
  workEntry: TimelineWorkEntry,
  resolvedItem: OrchestrationV2TurnItem | undefined,
  viewedImagePath: string | null | undefined,
): unknown {
  if (resolvedItem?.type === "dynamic_tool") {
    const out = resolvedItem.output;
    const outRecord = asRecord(out);
    if (outRecord && MCP_APP_OUTPUT_KEY in outRecord) return turnItemOutputText(resolvedItem);
    return out !== undefined ? out : turnItemOutputText(resolvedItem);
  }
  if (resolvedItem?.type === "todo_list") {
    return resolvedItem.steps
      .map(
        (step) =>
          `${step.status === "completed" ? "✓" : step.status === "running" ? "◉" : step.status === "failed" ? "✕" : "○"} ${step.text}`,
      )
      .join("\n");
  }
  if (resolvedItem?.type === "system_notice") return resolvedItem.message;
  if (resolvedItem?.type === "notification") return resolvedItem.detail ?? null;
  if (resolvedItem?.type === "approval_request") return resolvedItem.prompt ?? null;
  if (resolvedItem) return turnItemOutputText(resolvedItem);
  const detail = workEntry.detail?.trim();
  if (detail && detail !== viewedImagePath?.trim()) return detail;
  return null;
}

export function TimelineClaudeToolEntryRow(props: {
  readonly workEntry: TimelineWorkEntry;
  readonly pollCount?: number | undefined;
  readonly workspaceRoot: string | undefined;
  readonly displayLabel?: string | undefined;
  readonly labelNode?: ReactNode | undefined;
  readonly labelTextOverride?: string | undefined;
  readonly tooltip?: string | undefined;
  readonly expanded: boolean;
  readonly onToggle: () => void;
  readonly onInitialOutputReady: () => void;
}) {
  const ctx = use(TimelineRowCtx);
  const groupView = use(WorkGroupViewCtx);
  const gt = useGT();
  const m = useMessages();
  const locale = useLocale();
  const preferCjk = /^zh\b/i.test(locale);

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

  const rawToolName =
    resolvedItem?.type === "dynamic_tool"
      ? resolvedItem.toolName
      : props.workEntry.structuredPayload?.type === "dynamic_tool"
        ? props.workEntry.structuredPayload.toolName
        : (props.workEntry.toolTitle ?? null);

  const viewedImagePath = workEntryViewedImagePath(props.workEntry);
  const viewedImage =
    viewedImagePath && ctx.threadRef
      ? resolveViewedImageAsset(viewedImagePath, {
          threadId: ctx.threadRef.threadId,
          workspaceRoot: props.workspaceRoot,
        })
      : null;
  const expandImage =
    viewedImage && viewedImagePath && groupView?.viewedImages
      ? (preview: ExpandedImagePreview) =>
          ctx.onImageExpand(workGroupImageGallery(groupView.viewedImages, viewedImagePath, preview))
      : ctx.onImageExpand;

  const rawToolInput = resolveToolRawInput(props.workEntry, resolvedItem, rawToolName);
  const unwrapped = unwrapDynamicToolFields(
    rawToolName,
    rawToolInput,
    resolvedItem?.title ?? props.workEntry.toolTitle,
  );
  const toolName = unwrapped.toolName;
  const rawInput = unwrapped.input;
  const resolvedRawOutput = resolveToolRawOutput(props.workEntry, resolvedItem, viewedImagePath);
  const rawOutput =
    toolName === "expert_context_preview"
      ? formatExpertContextPreviewOutput(resolvedRawOutput)
      : resolvedRawOutput;
  const outputSourceItem = resolvedItem ?? props.workEntry.structuredPayload;
  const outputImages = outputSourceItem ? turnItemOutputImages(outputSourceItem) : [];
  const fetchError =
    resolvedItem !== wireItem
      ? null
      : detail.data?.item === null
        ? gt("Output is no longer available.")
        : detail.error;

  const effectiveDisplayLabel =
    props.displayLabel &&
    !(unwrapped.isUnwrappedCall && isGatewayPlaceholderTitle(props.displayLabel, rawToolName))
      ? props.displayLabel
      : undefined;
  const skillInputCandidate =
    resolvedItem?.type === "dynamic_tool"
      ? resolvedItem.input
      : props.workEntry.structuredPayload?.type === "dynamic_tool"
        ? props.workEntry.structuredPayload.input
        : (asRecord(props.workEntry.toolData)?.input ?? props.workEntry.toolData);
  const detectedSkill =
    detectSkillToolInvocation({
      toolName: rawToolName,
      input: skillInputCandidate,
      changedFiles: props.workEntry.changedFiles ?? null,
      title: resolvedItem?.title ?? props.workEntry.toolTitle,
    }) ??
    (unwrapped.isUnwrappedCall
      ? detectSkillToolInvocation({
          toolName,
          input: rawInput,
          changedFiles: props.workEntry.changedFiles ?? null,
          title: resolvedItem?.title ?? props.workEntry.toolTitle,
        })
      : undefined);
  const rawHeading =
    props.labelTextOverride ??
    (toolName === "expert_context_preview"
      ? [gt("Expert context preview"), resolvedItem?.title].filter(Boolean).join(" · ")
      : toolName === "expert_api_activity"
        ? (resolvedItem?.title ?? gt("API delegation"))
        : (effectiveDisplayLabel ??
          (detectedSkill
            ? gt("Skill: {name}", { name: detectedSkill.name })
            : workEntryDisplayLabel(props.workEntry, props.workspaceRoot, m))));
  const localizedTitle = localizeBuiltinToolLabel(rawHeading, props.workspaceRoot, preferCjk);

  const showWarning =
    props.workEntry.sourceActivityKind === "runtime.warning" ||
    (resolvedItem?.type === "system_notice" && resolvedItem.level !== "info");
  const failed = !showWarning && workEntryDisplayIndicatesToolFailure(props.workEntry);
  const running = props.workEntry.toolLifecycleStatus === "inProgress";
  const canExpand =
    wireItem !== undefined
      ? Boolean(
          viewedImage ||
          outputImages.length > 0 ||
          rawOutput !== null ||
          turnItemHasDetail(wireItem),
        )
      : undefined;

  const createdThread = wireItem?.type === "thread_created" ? wireItem : undefined;
  const notifiedSubagentId =
    wireItem?.type === "notification" ? notificationChildThreadId(wireItem.source) : undefined;
  const actions =
    createdThread || notifiedSubagentId ? (
      <>
        {createdThread ? (
          <button
            type="button"
            className="shrink-0 rounded-sm text-xs text-primary hover:underline focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
            aria-label={
              createdThread.title != null
                ? gt("Open {title}", { title: createdThread.title })
                : gt("Open created thread")
            }
            onClick={() => ctx.onOpenThread(createdThread.targetThreadId)}
          >
            <T>Open chat</T>
          </button>
        ) : null}
        {notifiedSubagentId ? (
          <InlineButton
            aria-label={gt("Open subagent thread")}
            onClick={() => ctx.onOpenThread(notifiedSubagentId)}
          >
            <T>Open subagent</T>
          </InlineButton>
        ) : null}
      </>
    ) : undefined;

  const hasMedia = Boolean((viewedImage && ctx.threadRef) || outputImages.length > 0);
  const mediaSlot = hasMedia ? (
    <div className="space-y-2">
      {viewedImage && ctx.threadRef ? (
        <ChatMarkdownAssetImage
          environmentId={ctx.threadRef.environmentId}
          resource={viewedImage.resource}
          alt={viewedImage.alt}
          srcFragment={viewedImage.srcFragment}
          workspaceRoot={props.workspaceRoot}
          maxHeightRem={16}
          onImageExpand={expandImage}
        />
      ) : null}
      {outputImages.map((resource) => (
        <ChatMarkdownAssetImage
          key={resource.index}
          environmentId={ctx.activeThreadEnvironmentId}
          resource={resource}
          alt={gt("Tool output image")}
          maxHeightRem={16}
          onImageExpand={expandImage}
        />
      ))}
    </div>
  ) : undefined;

  return (
    <ClaudeToolCallCard
      toolName={toolName}
      title={localizedTitle}
      labelNode={props.labelNode}
      rawInput={rawInput}
      rawOutput={rawOutput}
      explicitError={fetchError}
      pollCount={props.pollCount}
      workspaceRoot={props.workspaceRoot}
      fileSearchPattern={resolvedItem?.type === "file_search" ? resolvedItem.pattern : undefined}
      fileSearchResults={resolvedItem?.type === "file_search" ? resolvedItem.results : undefined}
      webSearchPatterns={resolvedItem?.type === "web_search" ? resolvedItem.patterns : undefined}
      webSearchResults={resolvedItem?.type === "web_search" ? resolvedItem.results : undefined}
      expanded={props.expanded}
      canExpand={canExpand}
      onToggle={props.onToggle}
      running={running}
      failed={failed}
      warning={showWarning}
      pendingOutput={pendingOutput}
      mediaSlot={mediaSlot}
      actions={actions}
      tooltip={props.tooltip}
      accessibleLabel={
        failed ? gt("{label}, tool call failed", { label: localizedTitle }) : localizedTitle
      }
      workEntryId={props.workEntry.id}
      v2ItemType={wireItem?.type ?? props.workEntry.itemType}
      v2ItemVisibility={projectedItem?.visibility}
    />
  );
}
