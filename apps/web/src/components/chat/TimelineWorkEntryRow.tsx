import { scopeThreadRef } from "@coop-code/client-runtime/environment";
import { coopToolResultIndicatesFailure } from "@coop-code/client-runtime/coopToolSummary";
import { notificationChildThreadId } from "@coop-code/client-runtime/state/thread-execution";
import { deriveResolvedApprovalAudits } from "@coop-code/client-runtime/state/thread-requests";
import {
  resolveViewedImageAsset,
  resolveWorkEntryToolPresentation,
  toolGroupAction,
  workEntryViewedImagePath,
} from "@coop-code/client-runtime/work-log/presentation";
import {
  getQuestionAnswerPreview,
  getQuestionAnswerText,
  getQuestionTextPreview,
  hasQuestionAnswer,
} from "@coop-code/client-runtime/work-log/user-input";
import {
  ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE,
  ThreadId,
  type EnvironmentId,
  type OrchestrationV2TurnItem,
  type UserInputAttachmentAnswerPayload,
} from "@coop-code/contracts";
import { Link } from "@tanstack/react-router";
import { msg, T, useGT, useMessages, Var } from "gt-react";
import { RotateCcwIcon } from "lucide-react";
import { memo, use, useState } from "react";

import type { MessageResolver } from "~/i18n/messages";
import { cn } from "~/lib/utils";

import { useAssetUrls } from "../../assets/assetUrls";
import { localizeProviderErrorMessage } from "../../session-logic";
import { useQuietThreadProjection, useThreadShell } from "../../state/entities";
import { formatChatTimestampTooltip, formatUpcomingTimestamp } from "../../timestampFormat";
import { Button } from "../ui/button";
import { ActivityInnerWell, ActivityNestedCard, ActivityRowTrigger } from "./ActivityPrimitives";
import { ChatMarkdownAssetImage } from "./ChatMarkdownMedia";
import { unwrapCoopGatewayWorkEntry } from "./coopGatewayTool.logic";
import {
  threadReadTargetId,
  threadReadTargetTitle,
  workEntryDisplayLabel,
} from "./MessagesTimeline.logic";
import { TimelineCommandEntryRow, TimelineFileChangeEntryRow } from "./TimelineClaudeEntryRows";
import {
  TimelineFileReadEntryRow,
  TimelineThinkingEntryRow,
} from "./TimelineClaudeReadAndThinkRows";
import { TimelineClaudeToolEntryRow } from "./TimelineClaudeToolEntryRow";
import { TimelinePendingApprovalRow } from "./TimelinePendingApprovalRow";
import {
  TimelineRowCtx,
  WorkGroupViewCtx,
  type TimelineRow,
  type TimelineWorkEntry,
} from "./timelineRowContext";
import { SubagentNotificationLink } from "./V2LifecycleRow";

export function useThreadReadTarget(entry: TimelineWorkEntry, environmentId: EnvironmentId) {
  const rawThreadId = threadReadTargetId(entry);
  const threadId = rawThreadId === null ? null : ThreadId.make(rawThreadId);
  const shell = useThreadShell(threadId ? scopeThreadRef(environmentId, threadId) : null);
  const title = threadReadTargetTitle(shell);
  return threadId && title ? { threadId, title } : null;
}

const THREAD_READ_STATUSES = ["inProgress", "completed", "failed", "declined", "stopped"] as const;
type ThreadReadStatus = (typeof THREAD_READ_STATUSES)[number];

// The label arrives resolved (or still English), so its status is found by resolving each one.
function threadReadStatus(
  label: string,
  rawEntry: TimelineWorkEntry,
  resolve: MessageResolver,
): ThreadReadStatus | null {
  const entry = unwrapCoopGatewayWorkEntry(rawEntry);
  const payload = entry.structuredPayload;
  if (payload?.type !== "dynamic_tool") return null;
  if (coopToolResultIndicatesFailure(payload.output)) return "failed";
  for (const resolver of [resolve, undefined]) {
    for (const status of THREAD_READ_STATUSES) {
      const presentation = resolveWorkEntryToolPresentation(
        { ...entry, toolLifecycleStatus: status },
        undefined,
        resolver,
      );
      if (presentation?.displayName === label) return status;
    }
  }
  return null;
}

export function threadReadLabel(
  label: string,
  entry: TimelineWorkEntry,
  target: ReturnType<typeof useThreadReadTarget>,
  resolve: MessageResolver,
) {
  const status = target && threadReadStatus(label, entry, resolve);
  if (!target || !status) return null;
  return {
    ...target,
    status,
    text: resolve(
      msg(
        "{status, select, inProgress {Reading thread “{title}”} completed {Read thread “{title}”} failed {Failed to read thread “{title}”} declined {Declined to read thread “{title}”} stopped {Stopped reading thread “{title}”} other {Reading thread “{title}”}}",
        { status, title: target.title },
      ),
    ),
  };
}

const stopRowToggle = (e: { stopPropagation: () => void }) => e.stopPropagation();

export function ThreadReadLabel({
  label,
  environmentId,
  linked,
}: {
  label: NonNullable<ReturnType<typeof threadReadLabel>>;
  environmentId: EnvironmentId;
  linked: boolean;
}) {
  const title = linked ? (
    <Link
      to="/$environmentId/$threadId"
      params={{ environmentId, threadId: label.threadId }}
      className="min-w-0 truncate rounded-sm text-foreground underline-offset-2 hover:underline focus-visible:outline-2 focus-visible:outline-ring"
      onClick={stopRowToggle}
      onKeyDown={stopRowToggle}
    >
      {label.title}
    </Link>
  ) : (
    <span className="min-w-0 truncate">{label.title}</span>
  );
  return (
    <span className="flex min-w-0">
      {label.status === "completed" ? (
        <T>
          <span className="shrink-0">Read thread “</span>
          <Var>{title}</Var>
          <span className="shrink-0">”</span>
        </T>
      ) : label.status === "failed" ? (
        <T>
          <span className="shrink-0">Failed to read thread “</span>
          <Var>{title}</Var>
          <span className="shrink-0">”</span>
        </T>
      ) : label.status === "declined" ? (
        <T>
          <span className="shrink-0">Declined to read thread “</span>
          <Var>{title}</Var>
          <span className="shrink-0">”</span>
        </T>
      ) : label.status === "stopped" ? (
        <T>
          <span className="shrink-0">Stopped reading thread “</span>
          <Var>{title}</Var>
          <span className="shrink-0">”</span>
        </T>
      ) : (
        <T>
          <span className="shrink-0">Reading thread “</span>
          <Var>{title}</Var>
          <span className="shrink-0">”</span>
        </T>
      )}
    </span>
  );
}

type WorkEntryRowProps = {
  workEntry: TimelineWorkEntry;
  pollCount?: number | undefined;
  workspaceRoot: string | undefined;
  displayLabel?: string | undefined;
  onToggleEntry?: ((collapsed: boolean) => void) | undefined;
  onContentReady?: (() => void) | undefined;
};

export const SimpleWorkEntryRow = memo(function SimpleWorkEntryRow(props: WorkEntryRowProps) {
  const ctx = use(TimelineRowCtx);
  const item = props.workEntry.projectedItem?.item;
  const childThreadId =
    item?.type === "notification" ? notificationChildThreadId(item.source) : undefined;
  if (item?.type !== "notification" || childThreadId === undefined) {
    return <WorkEntryLogRow {...props} />;
  }
  return (
    <SubagentNotificationLink
      parentRef={scopeThreadRef(ctx.activeThreadEnvironmentId, item.threadId)}
      childThreadId={childThreadId}
      taskIds={item.source.kind === "delegated_task" ? item.source.taskIds : undefined}
      outcome={item.outcome}
      createdAt={props.workEntry.createdAt}
      timestampFormat={ctx.timestampFormat}
      onOpenThread={ctx.onOpenThread}
      fallback={<WorkEntryLogRow {...props} />}
    />
  );
});

export function ViewedImagesTimelineRow({
  row,
}: {
  row: Extract<TimelineRow, { kind: "viewed-images" }>;
}) {
  const { threadRef, workspaceRoot, onImageExpand } = use(TimelineRowCtx);
  if (!threadRef) return null;
  return (
    <div className="flex flex-wrap items-start gap-2 px-0.5" data-image-gallery>
      {row.paths.map((path) => {
        const image = resolveViewedImageAsset(path, {
          threadId: threadRef.threadId,
          workspaceRoot,
        });
        return image ? (
          <ChatMarkdownAssetImage
            key={path}
            environmentId={threadRef.environmentId}
            resource={image.resource}
            alt={image.alt}
            srcFragment={image.srcFragment}
            workspaceRoot={workspaceRoot}
            maxHeightRem={10}
            onImageExpand={onImageExpand}
          />
        ) : null;
      })}
    </div>
  );
}

function WorkEntryLogRow(props: WorkEntryRowProps) {
  const { workEntry, workspaceRoot, displayLabel } = props;
  const ctx = use(TimelineRowCtx);
  const gt = useGT();
  const m = useMessages();
  const { timestampFormat, retryableWorkspacePreparationRunIds, onRetryWorkspacePreparation } = ctx;
  const threadTarget = useThreadReadTarget(workEntry, ctx.activeThreadEnvironmentId);
  const groupView = use(WorkGroupViewCtx);
  const [expanded, setExpanded] = useState(
    () => groupView?.state.expandedEntries.has(workEntry.id) ?? false,
  );

  const onInitialOutputReady = () => {
    if (groupView) groupView.onContentReady?.(workEntry.id);
    else props.onContentReady?.();
  };
  const toggleExpanded = () => {
    const next = !expanded;
    if (groupView) {
      groupView.onToggleEntry(!next, workEntry.id);
      if (next) groupView.state.expandedEntries.add(workEntry.id);
      else groupView.state.expandedEntries.delete(workEntry.id);
    } else {
      props.onToggleEntry?.(!next);
    }
    setExpanded(next);
  };

  const tooltip = formatChatTimestampTooltip(workEntry.createdAt, timestampFormat, m);
  const failureItem = workEntry.projectedItem?.item;
  const pendingApproval =
    failureItem?.type === "approval_request"
      ? ctx.pendingApprovals.get(failureItem.requestId)
      : undefined;
  if (pendingApproval) return <TimelinePendingApprovalRow approval={pendingApproval} />;
  if (failureItem?.type === "approval_request") {
    return (
      <ResolvedApprovalEntryRow
        item={failureItem}
        workEntry={workEntry}
        pollCount={props.pollCount}
        workspaceRoot={workspaceRoot}
        displayLabel={displayLabel}
        tooltip={tooltip}
        expanded={expanded}
        onToggle={toggleExpanded}
        onInitialOutputReady={onInitialOutputReady}
      />
    );
  }

  if (failureItem?.type === "error" && failureItem.status === "failed") {
    const warning = failureItem.failure.class === "usage_limit";
    const resetAt = failureItem.failure.resetAt;
    const timeZone = new Intl.DateTimeFormat().resolvedOptions().timeZone;
    const resetTime = resetAt
      ? `${formatUpcomingTimestamp(resetAt, timestampFormat, undefined, timeZone, m)} (${timeZone})`
      : null;
    const label = warning
      ? resetTime
        ? gt("Usage limit reached. Retry after {resetTime}.", { resetTime })
        : gt("Usage limit reached.")
      : workEntry.label;
    const retryRunId =
      failureItem.runId !== null &&
      retryableWorkspacePreparationRunIds.has(failureItem.runId) &&
      failureItem.failure.code === ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE
        ? failureItem.runId
        : null;
    return (
      <ActivityRowTrigger
        label={label}
        accessibleLabel={label}
        tooltip={tooltip}
        canExpand={false}
        failed={!warning}
        warning={warning}
        workEntryId={workEntry.id}
        v2ItemType="error"
        v2ItemVisibility={workEntry.projectedItem?.visibility}
      >
        {!warning && failureItem.failure.message.trim() ? (
          <div
            data-claude-error-well
            className="mt-1.5 cursor-auto text-xs leading-relaxed break-words whitespace-pre-wrap select-text"
          >
            {localizeProviderErrorMessage(failureItem.failure.message, m)}
          </div>
        ) : null}
        {retryRunId !== null && onRetryWorkspacePreparation ? (
          <div className="pt-1.5 opacity-0 motion-safe:transition-opacity pointer-coarse:opacity-100 [@media(hover:none)]:opacity-100 group-focus-within/activity:opacity-100 group-hover/activity:opacity-100">
            <Button
              type="button"
              size="xs"
              variant="outline"
              onClick={() => onRetryWorkspacePreparation(retryRunId)}
            >
              <RotateCcwIcon aria-hidden />
              <T>Retry</T>
            </Button>
          </div>
        ) : null}
      </ActivityRowTrigger>
    );
  }

  if (
    failureItem?.type === "command_execution" ||
    (Boolean(workEntry.command?.trim()) &&
      workEntry.itemType !== "dynamic_tool" &&
      workEntry.itemType !== "reasoning")
  ) {
    return (
      <TimelineCommandEntryRow
        workEntry={workEntry}
        tooltip={tooltip}
        expanded={expanded}
        onToggle={toggleExpanded}
        onInitialOutputReady={onInitialOutputReady}
      />
    );
  }

  if (failureItem?.type === "file_change") {
    return (
      <TimelineFileChangeEntryRow
        workEntry={workEntry}
        workspaceRoot={workspaceRoot}
        tooltip={tooltip}
        expanded={expanded}
        onToggle={toggleExpanded}
        onInitialOutputReady={onInitialOutputReady}
      />
    );
  }

  if (
    workEntry.itemType === "reasoning" ||
    failureItem?.type === "reasoning" ||
    workEntry.tone === "thinking"
  ) {
    return (
      <TimelineThinkingEntryRow
        workEntry={workEntry}
        tooltip={tooltip}
        expanded={expanded}
        onToggle={toggleExpanded}
      />
    );
  }

  if (workEntry.questionAnswer) {
    const questionHeading = getQuestionTextPreview(workEntry.questionAnswer);
    const answerPreview = hasQuestionAnswer(workEntry.questionAnswer)
      ? getQuestionAnswerPreview(workEntry.questionAnswer)
      : null;
    const accessibleLabel = [questionHeading, answerPreview].filter(Boolean).join(": ");
    return (
      <ActivityRowTrigger
        label={
          <span className="inline-flex min-w-0 items-baseline gap-1.5">
            <span className="min-w-0 truncate">{questionHeading}</span>
            {answerPreview ? (
              <span
                className={cn(
                  "min-w-0 truncate",
                  !expanded ? "text-foreground" : "text-muted-foreground",
                )}
              >
                {answerPreview}
              </span>
            ) : null}
          </span>
        }
        accessibleLabel={accessibleLabel}
        tooltip={tooltip}
        expanded={expanded}
        canExpand
        onToggle={toggleExpanded}
        workEntryId={workEntry.id}
        v2ItemType={failureItem?.type ?? workEntry.itemType}
        v2ItemVisibility={workEntry.projectedItem?.visibility}
      >
        {expanded ? (
          <ActivityNestedCard headerLeft={<span className="truncate">{questionHeading}</span>}>
            <ActivityInnerWell>
              <QuestionAnswerHistory answer={workEntry.questionAnswer} />
            </ActivityInnerWell>
          </ActivityNestedCard>
        ) : null}
      </ActivityRowTrigger>
    );
  }

  const normalizedWorkEntry = unwrapCoopGatewayWorkEntry(workEntry);
  const baseLabel = displayLabel ?? workEntryDisplayLabel(normalizedWorkEntry, workspaceRoot, m);
  const threadLabel = threadReadLabel(baseLabel, normalizedWorkEntry, threadTarget, m);
  const viewedImagePath = workEntryViewedImagePath(normalizedWorkEntry);

  if (toolGroupAction(normalizedWorkEntry) === "read" && !viewedImagePath && !threadLabel) {
    return (
      <TimelineFileReadEntryRow
        workEntry={workEntry}
        workspaceRoot={workspaceRoot}
        tooltip={tooltip}
        expanded={expanded}
        onToggle={toggleExpanded}
        onInitialOutputReady={onInitialOutputReady}
      />
    );
  }

  return (
    <TimelineClaudeToolEntryRow
      workEntry={workEntry}
      pollCount={props.pollCount}
      workspaceRoot={workspaceRoot}
      displayLabel={displayLabel}
      labelNode={
        threadLabel ? (
          <ThreadReadLabel
            label={threadLabel}
            environmentId={ctx.activeThreadEnvironmentId}
            linked
          />
        ) : undefined
      }
      labelTextOverride={threadLabel?.text}
      tooltip={tooltip}
      expanded={expanded}
      onToggle={toggleExpanded}
      onInitialOutputReady={onInitialOutputReady}
    />
  );
}

function QuestionAnswerText({ value }: { value: unknown }) {
  const lines = (Array.isArray(value) ? value : [value]).map(getQuestionAnswerText).filter(Boolean);
  if (!lines.length) return null;
  // Each selection is a separate value. Commas and newlines can also occur in free text.
  return lines.length === 1 ? (
    <p
      className="ms-3 whitespace-pre-wrap wrap-anywhere"
      style={{ color: "var(--cmd-stdout-text)" }}
    >
      {lines[0]}
    </p>
  ) : (
    <ul
      className="ms-6 list-disc whitespace-pre-wrap wrap-anywhere"
      style={{ color: "var(--cmd-stdout-text)" }}
    >
      {lines.map((line) => (
        <li key={line}>{line}</li>
      ))}
    </ul>
  );
}

function QuestionAnswerHistory({ answer }: { answer: UserInputAttachmentAnswerPayload }) {
  const { activeThreadEnvironmentId } = use(TimelineRowCtx);
  // Provider-defined ids (including "constructor") can be absent from any one of the maps.
  const questions = new Map(Object.entries(answer.questionTextById ?? {}));
  const answers = new Map(Object.entries(answer.answers));
  const files = new Map(Object.entries(answer.attachmentsByQuestionId));
  const questionIds = new Set([...questions.keys(), ...answers.keys(), ...files.keys()]);
  const attachments = [...files.values()].flat();
  const resources = attachments.map((attachment) => ({
    _tag: "attachment" as const,
    attachmentId: attachment.id,
  }));
  const urls = useAssetUrls(activeThreadEnvironmentId, resources);
  return (
    <div className="space-y-2 text-xs" onClick={stopRowToggle}>
      {[...questionIds].map((questionId) => (
        <div key={questionId} className="space-y-1">
          {questions.get(questionId) ? (
            <p className="whitespace-pre-wrap" style={{ color: "var(--cmd-body-prose)" }}>
              {questions.get(questionId)}
            </p>
          ) : null}
          <QuestionAnswerText value={answers.get(questionId)} />
          <div className="flex flex-wrap gap-2">
            {(files.get(questionId) ?? []).map((attachment) => {
              const url = urls[attachments.indexOf(attachment)];
              return (
                <a
                  key={attachment.id}
                  href={url ?? undefined}
                  target="_blank"
                  rel="noreferrer"
                  className="underline"
                >
                  {attachment.type === "image" && url ? (
                    <img
                      src={url}
                      alt={attachment.name}
                      className="h-20 max-w-32 rounded object-contain"
                    />
                  ) : (
                    attachment.name
                  )}
                </a>
              );
            })}
          </div>
        </div>
      ))}
    </div>
  );
}

function ResolvedApprovalEntryRow(props: {
  readonly item: Extract<OrchestrationV2TurnItem, { type: "approval_request" }>;
  readonly workEntry: TimelineWorkEntry;
  readonly pollCount?: number | undefined;
  readonly workspaceRoot: string | undefined;
  readonly displayLabel?: string | undefined;
  readonly tooltip?: string | undefined;
  readonly expanded: boolean;
  readonly onToggle: () => void;
  readonly onInitialOutputReady: () => void;
}) {
  const { item, workEntry, expanded, onToggle, tooltip } = props;
  const ctx = use(TimelineRowCtx);
  const gt = useGT();
  const approvalThreadRef = workEntry.projectedItem
    ? scopeThreadRef(ctx.activeThreadEnvironmentId, workEntry.projectedItem.sourceThreadId)
    : ctx.threadRef;
  const projection = useQuietThreadProjection(approvalThreadRef);
  const audit = projection
    ? deriveResolvedApprovalAudits(projection.projection.runtimeRequests).get(item.requestId)
    : undefined;

  if (audit?.resolvedBy !== "parent_agent") {
    return (
      <TimelineClaudeToolEntryRow
        workEntry={workEntry}
        pollCount={props.pollCount}
        workspaceRoot={props.workspaceRoot}
        displayLabel={props.displayLabel}
        tooltip={tooltip}
        expanded={expanded}
        onToggle={onToggle}
        onInitialOutputReady={props.onInitialOutputReady}
      />
    );
  }

  const isDeclined = audit.decision === "decline" || audit.decision === "cancel";
  const heading = props.displayLabel ?? item.title ?? workEntry.label;
  const reason = audit.resolutionReason?.trim() || null;
  const prompt = item.prompt?.trim() || null;
  const canExpand = Boolean(prompt || reason);
  const statusText = isDeclined ? gt("Declined by parent agent") : gt("Approved by parent agent");
  const accessibleLabel = [heading, statusText, reason].filter(Boolean).join(": ");

  return (
    <ActivityRowTrigger
      label={
        <span className="inline-flex min-w-0 items-baseline gap-1.5">
          <span className="min-w-0 truncate">{heading}</span>
          <span
            className={cn("shrink-0", isDeclined ? "text-destructive" : "text-muted-foreground")}
          >
            {isDeclined ? <T>Declined by parent agent</T> : <T>Approved by parent agent</T>}
          </span>
        </span>
      }
      accessibleLabel={accessibleLabel}
      tooltip={tooltip}
      expanded={expanded}
      canExpand={canExpand}
      failed={isDeclined}
      onToggle={canExpand ? onToggle : undefined}
      workEntryId={workEntry.id}
      v2ItemType="approval_request"
      v2ItemVisibility={workEntry.projectedItem?.visibility}
    >
      {!expanded && reason ? (
        <p className="mt-0.5 text-xs text-muted-foreground">{reason}</p>
      ) : null}
      {expanded ? (
        <ActivityNestedCard
          headerLeft={<span className="truncate">{heading}</span>}
          failed={isDeclined}
        >
          <ActivityInnerWell>
            <div className="space-y-2 text-xs" onClick={stopRowToggle}>
              <p className={cn("font-medium", isDeclined ? "text-destructive" : "text-foreground")}>
                {isDeclined ? <T>Declined by parent agent</T> : <T>Approved by parent agent</T>}
              </p>
              {reason ? (
                <p className="whitespace-pre-wrap text-muted-foreground">{reason}</p>
              ) : null}
              {prompt ? (
                <pre className="whitespace-pre-wrap font-mono text-xs text-foreground wrap-anywhere">
                  {prompt}
                </pre>
              ) : null}
            </div>
          </ActivityInnerWell>
        </ActivityNestedCard>
      ) : null}
    </ActivityRowTrigger>
  );
}
