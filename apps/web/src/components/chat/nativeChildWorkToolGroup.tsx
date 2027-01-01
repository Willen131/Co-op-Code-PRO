import { useMessages } from "gt-react";

import { ActivityInnerWell, ActivityNestedCard, ActivityRowTrigger } from "./ActivityPrimitives";
import "./claudeToolCards.css";
import type {
  NativeChildTimelineToolGroupItem,
  NativeChildToolCallEntry,
} from "./nativeChildWork.logic";
import { formatNativeChildToolGroupSummary, nativeChildWorkLabel } from "./nativeChildWorkMessages";
import { NativeChildWorkOutputBlock } from "./nativeChildWorkOutputBlock";

function StatusBadge(props: { readonly children: string }) {
  return (
    <span
      data-claude-badge
      className="inline-flex max-w-full items-center truncate rounded px-1.5 py-0.5 text-2xs leading-tight"
    >
      {props.children}
    </span>
  );
}

function NativeChildToolCallRow(props: {
  readonly call: NativeChildToolCallEntry;
  readonly expanded: boolean;
  readonly onToggle: () => void;
}) {
  const { call, expanded, onToggle } = props;
  const messages = useMessages();
  const label = call.displayPath ? `${call.name} · ${call.displayPath}` : call.name;
  const badgeText =
    call.pendingState === "waiting"
      ? nativeChildWorkLabel(messages, "waitingForOutput")
      : call.pendingState === "interrupted"
        ? nativeChildWorkLabel(messages, "noResultInterrupted")
        : call.resultTruncated
          ? nativeChildWorkLabel(messages, "outputTruncated")
          : null;

  return (
    <ActivityRowTrigger
      label={label}
      expanded={expanded}
      canExpand
      running={call.pendingState === "waiting"}
      failed={call.resultError !== null}
      warning={call.pendingState === "interrupted"}
      badges={badgeText !== null ? <StatusBadge>{badgeText}</StatusBadge> : undefined}
      onToggle={onToggle}
    >
      {expanded ? (
        <ActivityNestedCard
          failed={call.resultError !== null}
          headerLeft={
            <code data-claude-mono className="min-w-0 truncate text-xs">
              {label}
            </code>
          }
        >
          <div className="space-y-1">
            <span className="block text-2xs font-medium text-muted-foreground">
              {nativeChildWorkLabel(messages, "arguments")}
            </span>
            <ActivityInnerWell className="max-h-40 overflow-auto">
              <pre
                data-claude-well-code
                className="m-0 whitespace-pre-wrap break-all font-mono text-xs"
              >
                {call.inputRaw}
              </pre>
            </ActivityInnerWell>
          </div>
          {call.resultError !== null ? (
            <div
              data-claude-error-well
              role="alert"
              className="mt-2 whitespace-pre-wrap break-words text-xs"
            >
              {call.resultError}
            </div>
          ) : null}
          {call.resultText !== null ? (
            <NativeChildWorkOutputBlock text={call.resultText} truncated={call.resultTruncated} />
          ) : call.pendingState === "waiting" ? (
            <p className="mt-2 text-xs text-muted-foreground">
              {nativeChildWorkLabel(messages, "waitingForOutput")}
            </p>
          ) : call.pendingState === "interrupted" ? (
            <p className="mt-2 text-xs text-muted-foreground">
              {nativeChildWorkLabel(messages, "noResultInterrupted")}
            </p>
          ) : call.resultError === null ? (
            <p className="mt-2 text-xs text-muted-foreground">
              {nativeChildWorkLabel(messages, "noOutputRecorded")}
            </p>
          ) : null}
        </ActivityNestedCard>
      ) : null}
    </ActivityRowTrigger>
  );
}

export function NativeChildWorkToolGroup(props: {
  readonly group: NativeChildTimelineToolGroupItem;
  readonly expandedKeys: ReadonlySet<string>;
  readonly onToggleKey: (key: string) => void;
}) {
  const { group, expandedKeys, onToggleKey } = props;
  const messages = useMessages();
  const isExpanded = expandedKeys.has(group.key);
  const summary = formatNativeChildToolGroupSummary(messages, {
    family: group.family,
    uniqueFiles: group.uniqueFiles,
    calls: group.calls.length,
    toolName: group.toolName,
  });
  const hasWaiting = group.calls.some((call) => call.pendingState === "waiting");
  const hasError = group.calls.some((call) => call.resultError !== null);
  const hasInterrupted = group.calls.some((call) => call.pendingState === "interrupted");

  return (
    <ActivityRowTrigger
      label={summary}
      expanded={isExpanded}
      canExpand
      running={hasWaiting}
      failed={hasError}
      warning={!hasError && hasInterrupted}
      onToggle={() => onToggleKey(group.key)}
    >
      {isExpanded ? (
        <div
          className="mt-1.5 flex flex-col gap-1.5 border-s border-border/60 ps-3"
          onClick={(event) => event.stopPropagation()}
          onPointerDown={(event) => event.stopPropagation()}
        >
          {group.calls.map((call) => (
            <NativeChildToolCallRow
              key={call.callKey}
              call={call}
              expanded={expandedKeys.has(call.callKey)}
              onToggle={() => onToggleKey(call.callKey)}
            />
          ))}
        </div>
      ) : null}
    </ActivityRowTrigger>
  );
}
