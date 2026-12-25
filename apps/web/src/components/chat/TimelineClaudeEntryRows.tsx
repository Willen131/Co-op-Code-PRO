import {
  turnItemDetailRevision,
  turnItemHasDetail,
  turnItemNeedsDetailFetch,
  turnItemOutputText,
} from "@coop-code/client-runtime/work-log/item-detail";
import { T, useGT, useMessages } from "gt-react";
import { use } from "react";

import { formatWorkspaceRelativePath } from "../../filePathDisplay";
import { toolCallDiff } from "../../lib/toolCallDiff";
import { workEntryDisplayIndicatesToolFailure } from "../../session-logic";
import { useTurnItemDetail } from "../../state/queries";
import { ClaudeCommandCard } from "./ClaudeCommandCard";
import { ClaudeFileDiffCard } from "./ClaudeFileDiffCard";
import { CommandOutputPanel, useCommandOutputStreaming } from "./CommandOutputPanel";
import {
  deriveCommandSummary,
  parseCleanStdout,
  tokenizeShellCode,
  unwrapShellCommand,
} from "./commandDisplay.logic";
import {
  TimelineRowCtx,
  useInitialOutputReady,
  type TimelineWorkEntry,
} from "./timelineRowContext";

export function TimelineCommandEntryRow(props: {
  readonly workEntry: TimelineWorkEntry;
  readonly tooltip?: string | undefined;
  readonly expanded: boolean;
  readonly onToggle: () => void;
  readonly onInitialOutputReady: () => void;
}) {
  const ctx = use(TimelineRowCtx);
  const gt = useGT();
  const projectedItem = props.workEntry.projectedItem;
  const wireItem = projectedItem?.item;
  const commandItem = wireItem?.type === "command_execution" ? wireItem : undefined;
  const environmentStreamsOutput = useCommandOutputStreaming(ctx.activeThreadEnvironmentId);
  const streamsOutput = Boolean(
    projectedItem && commandItem && (ctx.turnItemSource !== undefined || environmentStreamsOutput),
  );
  const fetchesDetail = Boolean(
    props.expanded &&
    projectedItem &&
    commandItem &&
    !streamsOutput &&
    turnItemNeedsDetailFetch(commandItem),
  );
  const detail = useTurnItemDetail(
    fetchesDetail && projectedItem && commandItem
      ? {
          environmentId: ctx.activeThreadEnvironmentId,
          threadId: projectedItem.sourceThreadId,
          itemId: projectedItem.sourceItemId,
          revision: turnItemDetailRevision(commandItem),
        }
      : null,
    ctx.turnItemSource?.detail,
  );
  const resolvedItem =
    detail.data?.item?.type === "command_execution" ? detail.data.item : commandItem;
  const pendingOutput = Boolean(fetchesDetail && resolvedItem === commandItem && detail.isPending);
  useInitialOutputReady(
    props.expanded && (streamsOutput || pendingOutput),
    props.onInitialOutputReady,
  );

  const rawCommand =
    resolvedItem?.input ?? props.workEntry.rawCommand ?? props.workEntry.command ?? "";
  const explicitDescription =
    resolvedItem?.title ?? (projectedItem === undefined ? props.workEntry.label : undefined);
  const unwrapped = unwrapShellCommand(rawCommand);
  const summary = deriveCommandSummary(rawCommand, explicitDescription);
  const tokens = props.expanded ? tokenizeShellCode(unwrapped.cleanCode) : [];

  const exitCode = resolvedItem?.exitCode;
  const failed =
    workEntryDisplayIndicatesToolFailure(props.workEntry) ||
    (exitCode !== undefined && exitCode !== 0);
  const running =
    props.workEntry.toolLifecycleStatus === "inProgress" || resolvedItem?.status === "running";

  const staticText = resolvedItem
    ? turnItemOutputText(resolvedItem)
    : (props.workEntry.detail?.trim() ?? null);
  const outputError =
    resolvedItem !== commandItem
      ? null
      : detail.data?.item === null
        ? gt("Output is no longer available.")
        : detail.error;
  const isStderr = exitCode !== undefined && exitCode !== 0;

  return (
    <ClaudeCommandCard
      summary={summary}
      shellLabel={unwrapped.shellLabel}
      cleanCode={unwrapped.cleanCode}
      tokens={tokens}
      expanded={props.expanded}
      onToggle={props.onToggle}
      running={running}
      failed={failed}
      exitCode={exitCode}
      pendingOutput={pendingOutput}
      outputError={outputError}
      emptyOutput={Boolean(fetchesDetail && resolvedItem !== commandItem && !staticText)}
      parsedStdout={!streamsOutput && !isStderr && staticText ? parseCleanStdout(staticText) : null}
      stderrText={!streamsOutput && isStderr ? staticText : null}
      outputSlot={
        streamsOutput && projectedItem ? (
          <CommandOutputPanel
            onInitialOutputReady={props.onInitialOutputReady}
            environmentId={ctx.activeThreadEnvironmentId}
            threadId={projectedItem.sourceThreadId}
            itemId={projectedItem.sourceItemId}
            source={ctx.turnItemSource?.commandOutput}
            failed={isStderr}
          />
        ) : undefined
      }
      workEntryId={props.workEntry.id}
      v2ItemType={wireItem?.type ?? props.workEntry.itemType}
      v2ItemVisibility={projectedItem?.visibility}
      tooltip={props.tooltip}
      accessibleLabel={failed ? gt("{label}, tool call failed", { label: summary }) : summary}
    />
  );
}

export function TimelineFileChangeEntryRow(props: {
  readonly workEntry: TimelineWorkEntry;
  readonly workspaceRoot: string | undefined;
  readonly tooltip?: string | undefined;
  readonly expanded: boolean;
  readonly onToggle: () => void;
  readonly onInitialOutputReady: () => void;
}) {
  const ctx = use(TimelineRowCtx);
  const gt = useGT();
  const m = useMessages();
  const projectedItem = props.workEntry.projectedItem;
  const wireItem = projectedItem?.item.type === "file_change" ? projectedItem.item : undefined;
  const needsFetch = Boolean(
    props.expanded &&
    wireItem &&
    wireItem.diffStr === undefined &&
    wireItem.oldStr === undefined &&
    wireItem.newStr === undefined,
  );
  const detail = useTurnItemDetail(
    needsFetch && projectedItem && wireItem
      ? {
          environmentId: ctx.activeThreadEnvironmentId,
          threadId: projectedItem.sourceThreadId,
          itemId: projectedItem.sourceItemId,
          revision: turnItemDetailRevision(wireItem),
        }
      : null,
    ctx.turnItemSource?.detail,
  );
  const resolvedItem = detail.data?.item?.type === "file_change" ? detail.data.item : wireItem;
  const pendingDiff = Boolean(needsFetch && resolvedItem === wireItem && detail.isPending);
  useInitialOutputReady(props.expanded && pendingDiff, props.onInitialOutputReady);

  if (!projectedItem || !wireItem || !resolvedItem) return null;

  const relativePath = formatWorkspaceRelativePath(resolvedItem.fileName, props.workspaceRoot);
  const displayTitle =
    resolvedItem.title?.trim() ||
    (resolvedItem.changes !== undefined && resolvedItem.changes.length > 1
      ? props.workEntry.label
      : gt("Changed {fileName}", { fileName: relativePath }));
  const failed =
    workEntryDisplayIndicatesToolFailure(props.workEntry) || resolvedItem.status === "failed";
  const running =
    props.workEntry.toolLifecycleStatus === "inProgress" || resolvedItem.status === "running";
  const canExpand = turnItemHasDetail(wireItem);

  const diff = props.expanded ? toolCallDiff(resolvedItem, props.workspaceRoot, m) : null;
  const fallbackContent =
    diff && !diff.patch?.trim() && diff.content.length > 0
      ? diff.content.map((entry) => `${entry.label}\n${entry.text}`).join("\n\n")
      : null;
  const formattedChanges = resolvedItem.changes?.map((change) => ({
    operation: change.operation,
    oldPath: change.oldPath
      ? formatWorkspaceRelativePath(change.oldPath, props.workspaceRoot)
      : undefined,
    path: formatWorkspaceRelativePath(change.path, props.workspaceRoot),
  }));

  return (
    <ClaudeFileDiffCard
      filePath={relativePath}
      displayTitle={displayTitle}
      additions={resolvedItem.additions}
      deletions={resolvedItem.deletions}
      diffText={diff?.patch ?? null}
      changes={formattedChanges}
      failed={failed}
      running={running}
      expanded={props.expanded}
      onToggle={props.onToggle}
      canExpand={canExpand}
      onOpenDiff={
        ctx.onOpenToolDiff
          ? () =>
              ctx.onOpenToolDiff?.({
                threadId: projectedItem.sourceThreadId,
                itemId: projectedItem.sourceItemId,
                revision: turnItemDetailRevision(resolvedItem),
              })
          : undefined
      }
      workEntryId={props.workEntry.id}
      v2ItemType={wireItem.type}
      v2ItemVisibility={projectedItem.visibility}
      tooltip={props.tooltip}
      accessibleLabel={
        failed ? gt("{label}, tool call failed", { label: displayTitle }) : displayTitle
      }
    >
      {pendingDiff ? (
        <div className="px-3.5 py-2 text-xs italic" style={{ color: "var(--cmd-footer-text)" }}>
          <T>Loading output…</T>
        </div>
      ) : fallbackContent ? (
        <pre
          data-claude-mono
          className="m-0 px-3.5 py-2 text-xs whitespace-pre-wrap break-words"
          style={{ color: "var(--cmd-stdout-text)" }}
        >
          {fallbackContent}
        </pre>
      ) : null}
    </ClaudeFileDiffCard>
  );
}
