import type { OrchestrationV2NativeChildWork } from "@coop-code/contracts";
import { T, Var, useGT, useMessages } from "gt-react";
import { memo } from "react";

import ChatMarkdown from "../ChatMarkdown";
import { ActivityNestedCard, ActivityRowTrigger } from "./ActivityPrimitives";
import "./claudeToolCards.css";
import type { ExpandedImagePreview } from "./ExpandedImagePreview";
import {
  buildNativeChildTimeline,
  buildSubagentReceiptBadges,
  type NativeChildTimelineItem,
} from "./nativeChildWork.logic";
import { nativeChildWorkLabel } from "./nativeChildWorkMessages";
import { NativeChildWorkOutputBlock } from "./nativeChildWorkOutputBlock";
import { NativeChildWorkToolGroup } from "./nativeChildWorkToolGroup";

const EMPTY_EXPANDED_KEYS: ReadonlySet<string> = new Set();

const NativeChildTimelineEntry = memo(function NativeChildTimelineEntry(props: {
  readonly item: NativeChildTimelineItem;
  readonly expanded: boolean;
  readonly expandedKeys: ReadonlySet<string> | undefined;
  readonly onToggleKey: (key: string) => void;
  readonly onImageExpand: (preview: ExpandedImagePreview) => void;
}) {
  const { item, expanded, expandedKeys, onToggleKey, onImageExpand } = props;
  const messages = useMessages();

  switch (item.kind) {
    case "thought": {
      const label = item.active
        ? nativeChildWorkLabel(messages, "thinking")
        : nativeChildWorkLabel(messages, "thought");
      return (
        <ActivityRowTrigger
          label={label}
          expanded={expanded}
          canExpand
          running={item.active}
          onToggle={() => onToggleKey(item.key)}
          v2ItemType="reasoning"
        >
          {expanded ? (
            <div
              data-claude-thinking-body
              onClick={(event) => event.stopPropagation()}
              onPointerDown={(event) => event.stopPropagation()}
              className="my-1.5 max-h-96 cursor-auto space-y-2 overflow-y-auto ps-3 select-text [&_p]:text-inherit [&_li]:text-inherit [&_code]:text-inherit"
            >
              <ChatMarkdown
                className="text-inherit"
                text={item.text}
                cwd={undefined}
                onImageExpand={onImageExpand}
                lineBreaks
              />
              {item.truncated ? (
                <p className="text-2xs text-muted-foreground">
                  {nativeChildWorkLabel(messages, "outputTruncated")}
                </p>
              ) : null}
            </div>
          ) : null}
        </ActivityRowTrigger>
      );
    }
    case "message":
      return (
        <div className="min-w-0 space-y-1">
          <ChatMarkdown text={item.text} cwd={undefined} onImageExpand={onImageExpand} lineBreaks />
          {item.truncated ? (
            <p className="text-2xs text-muted-foreground">
              {nativeChildWorkLabel(messages, "outputTruncated")}
            </p>
          ) : null}
        </div>
      );
    case "error":
      return (
        <div data-claude-error-well role="alert" className="space-y-1 text-xs">
          <div className="font-medium">{nativeChildWorkLabel(messages, "error")}</div>
          <p className="whitespace-pre-wrap break-words">{item.text}</p>
          {item.truncated ? (
            <p className="text-2xs opacity-80">
              {nativeChildWorkLabel(messages, "outputTruncated")}
            </p>
          ) : null}
        </div>
      );
    case "system":
      return (
        <div className="rounded-md border border-border/60 bg-muted/40 px-2.5 py-1.5 text-xs text-muted-foreground">
          <span className="font-medium">{nativeChildWorkLabel(messages, "systemNote")}</span>
          <p className="mt-0.5 whitespace-pre-wrap break-words">{item.text}</p>
        </div>
      );
    case "tool-group":
      return (
        <NativeChildWorkToolGroup
          group={item}
          expandedKeys={expandedKeys ?? EMPTY_EXPANDED_KEYS}
          onToggleKey={onToggleKey}
        />
      );
    case "unattributed": {
      return (
        <ActivityRowTrigger
          label={`${nativeChildWorkLabel(messages, "unattributedOutput")} · ${item.stepType}`}
          expanded={expanded}
          canExpand
          warning
          failed={item.error !== null}
          onToggle={() => onToggleKey(item.key)}
        >
          {expanded ? (
            <ActivityNestedCard failed={item.error !== null}>
              {item.error !== null ? (
                <div
                  data-claude-error-well
                  role="alert"
                  className="whitespace-pre-wrap break-words text-xs"
                >
                  {item.error}
                </div>
              ) : null}
              {item.text !== null ? (
                <NativeChildWorkOutputBlock text={item.text} truncated={item.truncated} />
              ) : item.error === null ? (
                <p className="text-xs text-muted-foreground">
                  {nativeChildWorkLabel(messages, "noOutputRecorded")}
                </p>
              ) : null}
            </ActivityNestedCard>
          ) : null}
        </ActivityRowTrigger>
      );
    }
  }
});

export function NativeChildWorkTimeline(props: {
  readonly child: OrchestrationV2NativeChildWork;
  readonly expandedKeys: ReadonlySet<string>;
  readonly onToggleKey: (key: string) => void;
  readonly onImageExpand: (preview: ExpandedImagePreview) => void;
}) {
  const { child, expandedKeys, onToggleKey, onImageExpand } = props;
  const gt = useGT();
  const messages = useMessages();
  const role = child.role || gt("Subagent");
  const timeline = buildNativeChildTimeline(child);
  const receiptBadges = buildSubagentReceiptBadges(child.verifiedReceipt);

  return (
    <section aria-label={role} className="flex min-w-0 flex-col gap-3">
      <div className="flex min-w-0 flex-col gap-1.5">
        <h3 className="text-sm font-medium text-foreground">{role}</h3>
        {receiptBadges.length > 0 ? (
          <div
            data-testid="subagent-receipt-badges"
            className="flex min-w-0 flex-wrap items-center gap-1.5"
          >
            {receiptBadges.map((badge) => (
              <span
                key={badge.key}
                className={
                  badge.tone === "danger"
                    ? "inline-flex items-center rounded border border-destructive/40 bg-destructive/10 px-1.5 py-0.5 text-2xs font-medium text-destructive-foreground"
                    : badge.tone === "success"
                      ? "inline-flex items-center rounded border border-diff-addition/40 bg-diff-addition/10 px-1.5 py-0.5 text-2xs font-medium text-diff-addition"
                      : "inline-flex items-center rounded border border-border/70 bg-muted/60 px-1.5 py-0.5 text-2xs font-medium text-muted-foreground"
                }
              >
                {badge.key === "files" ? (
                  <T>
                    <Var>{badge.count}</Var> files (+<Var>{badge.insertions}</Var>/-
                    <Var>{badge.deletions}</Var>)
                  </T>
                ) : badge.key === "scope" ? (
                  badge.status === "clean" ? (
                    <T>Scope clean</T>
                  ) : (
                    <T>
                      Scope violation (<Var>{badge.violationCount}</Var>)
                    </T>
                  )
                ) : badge.key === "verify" ? (
                  badge.status === "passed" ? (
                    <T>Verify passed</T>
                  ) : (
                    <T>
                      Verify failed (exit <Var>{badge.exitCode}</Var>)
                    </T>
                  )
                ) : (
                  <T>
                    ~<Var>{badge.tokensSaved}</Var> tok saved
                  </T>
                )}
              </span>
            ))}
          </div>
        ) : null}
      </div>
      <div className="rounded-md border border-border/60 bg-muted/30 px-3 py-2">
        <div className="text-2xs font-medium text-muted-foreground">
          {nativeChildWorkLabel(messages, "task")}
        </div>
        <p className="mt-1 whitespace-pre-wrap break-words text-sm text-muted-foreground">
          {child.prompt}
        </p>
      </div>
      {child.truncated ? (
        <p className="text-xs text-muted-foreground">
          <T>Earlier steps are not shown.</T>
        </p>
      ) : null}
      {child.steps === null ? (
        <p className="text-xs text-muted-foreground">
          <T>No transcript yet.</T>
        </p>
      ) : timeline.length === 0 ? (
        <p className="text-xs text-muted-foreground">
          {nativeChildWorkLabel(messages, "noStepsRecorded")}
        </p>
      ) : (
        <ol className="m-0 flex list-none flex-col gap-2.5 border-s border-border/60 ps-3">
          {timeline.map((item) => (
            <li key={item.key} className="min-w-0">
              <NativeChildTimelineEntry
                item={item}
                expanded={
                  item.kind === "thought" || item.kind === "unattributed"
                    ? expandedKeys.has(item.key)
                    : false
                }
                expandedKeys={item.kind === "tool-group" ? expandedKeys : undefined}
                onToggleKey={onToggleKey}
                onImageExpand={onImageExpand}
              />
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}
