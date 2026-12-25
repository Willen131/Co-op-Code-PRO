import { T, useGT, Var } from "gt-react";
import { CheckIcon, CopyIcon } from "lucide-react";
import { useState, type ReactNode } from "react";

import { namedClipboardTarget, useCopyToClipboard } from "~/hooks/useCopyToClipboard";
import { cn } from "~/lib/utils";

import { ActivityInnerWell, ActivityNestedCard, ActivityRowTrigger } from "./ActivityPrimitives";
import "./claudeToolCards.css";
import {
  parseFileReadContent,
  type FileReadLine,
  type ParsedFileReadContent,
} from "./fileReadDisplay.logic";

export interface ClaudeFileReadCardProps {
  readonly parsed?: ParsedFileReadContent | undefined;
  readonly rawText?: string | null | undefined;
  readonly filePath?: string | undefined;
  readonly workspaceRoot?: string | undefined;
  readonly startLine?: number | undefined;
  readonly endLine?: number | undefined;
  readonly extraFileCount?: number | undefined;
  readonly displayTitle?: string | undefined;
  readonly expanded?: boolean | undefined;
  readonly defaultExpanded?: boolean | undefined;
  readonly canExpand?: boolean | undefined;
  readonly onToggle?: (() => void) | undefined;
  readonly running?: boolean | undefined;
  readonly failed?: boolean | undefined;
  readonly pendingOutput?: boolean | undefined;
  readonly outputError?: string | null | undefined;
  readonly emptyOutput?: boolean | undefined;
  readonly outputSlot?: ReactNode | undefined;
  readonly tooltip?: string | undefined;
  readonly accessibleLabel?: string | undefined;
  readonly workEntryId?: string | undefined;
  readonly v2ItemType?: string | undefined;
  readonly v2ItemVisibility?: string | undefined;
}

function buildKeyedReadLines(lines: ReadonlyArray<FileReadLine>) {
  const result: Array<{ readonly key: string; readonly line: FileReadLine }> = [];
  let offset = 0;
  for (const line of lines) {
    result.push({ key: `${line.lineNumber}:${offset}`, line });
    offset += line.text.length + 1;
  }
  return result;
}

function FileReadWellBody(props: {
  readonly lines: ReadonlyArray<FileReadLine>;
  readonly pendingOutput?: boolean | undefined;
  readonly outputError?: string | null | undefined;
  readonly emptyOutput?: boolean | undefined;
  readonly outputSlot?: ReactNode | undefined;
}) {
  const error = props.outputError;
  if (error) {
    return (
      <div data-claude-error-well className="text-xs leading-relaxed">
        <T>
          Couldn&apos;t load output: <Var>{error}</Var>
        </T>
      </div>
    );
  }
  if (props.lines.length > 0) {
    const maxLineNumber = props.lines.at(-1)?.lineNumber ?? 1;
    const gutterWidthClass = maxLineNumber >= 1000 ? "w-12" : "w-9";
    const keyedLines = buildKeyedReadLines(props.lines);
    return (
      <ActivityInnerWell flush className="max-h-[260px] overflow-auto px-0 py-2">
        <div data-claude-well-code>
          {keyedLines.map(({ key, line }) => (
            <div key={key} className="flex items-baseline leading-relaxed">
              <span
                aria-hidden
                className={cn(
                  "shrink-0 pr-3 text-right tabular-nums select-none",
                  gutterWidthClass,
                )}
                style={{ color: "var(--cmd-line-num)" }}
              >
                {line.lineNumber}
              </span>
              <span
                className="min-w-0 flex-1 pr-3.5 break-words whitespace-pre-wrap"
                style={{ color: "var(--cmd-body-prose)" }}
              >
                {line.text.length > 0 ? line.text : "\u00a0"}
              </span>
            </div>
          ))}
        </div>
      </ActivityInnerWell>
    );
  }
  if (props.outputSlot !== undefined && props.outputSlot !== null) {
    return (
      <ActivityInnerWell className="max-h-[260px] overflow-auto">
        {props.outputSlot}
      </ActivityInnerWell>
    );
  }
  if (props.pendingOutput) {
    return (
      <ActivityInnerWell>
        <div className="text-xs italic" style={{ color: "var(--cmd-footer-text)" }}>
          <T>Loading output…</T>
        </div>
      </ActivityInnerWell>
    );
  }
  if (props.emptyOutput) {
    return (
      <ActivityInnerWell>
        <div className="text-xs italic" style={{ color: "var(--cmd-footer-text)" }}>
          <T>No output.</T>
        </div>
      </ActivityInnerWell>
    );
  }
  return null;
}

export function ClaudeFileReadCard(props: ClaudeFileReadCardProps) {
  const gt = useGT();
  const [uncontrolledExpanded, setUncontrolledExpanded] = useState(props.defaultExpanded ?? false);
  const resolved =
    props.parsed ??
    parseFileReadContent({
      rawText: props.rawText,
      filePath: props.filePath,
      workspaceRoot: props.workspaceRoot,
      startLine: props.startLine,
      endLine: props.endLine,
      extraFileCount: props.extraFileCount,
    });
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    timeout: 1500,
    target: namedClipboardTarget(resolved.cleanPath || "file"),
  });

  const titleLabel = props.displayTitle ?? resolved.collapsedTitle;
  const hasExpandableBody =
    resolved.lines.length > 0 ||
    Boolean(
      props.pendingOutput ||
      props.outputError ||
      props.emptyOutput ||
      (props.outputSlot !== undefined && props.outputSlot !== null),
    );
  const isExpandable = props.canExpand ?? hasExpandableBody;
  const isExpanded = isExpandable && (props.expanded ?? uncontrolledExpanded);
  const hasError = Boolean(props.failed) || Boolean(props.outputError);
  const copyLabel = isCopied ? gt("Copied") : gt("Copy contents");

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
      label={titleLabel}
      accessibleLabel={props.accessibleLabel ?? titleLabel}
      tooltip={props.tooltip}
      expanded={isExpanded}
      canExpand={isExpandable}
      running={props.running}
      failed={hasError}
      onToggle={isExpandable ? handleToggle : undefined}
      workEntryId={props.workEntryId}
      v2ItemType={props.v2ItemType}
      v2ItemVisibility={props.v2ItemVisibility}
    >
      {isExpanded ? (
        <ActivityNestedCard
          failed={hasError}
          headerLeft={
            <code
              data-claude-mono
              className="min-w-0 truncate text-xs"
              style={{ color: "var(--cmd-header-text)" }}
            >
              {resolved.cleanPath || titleLabel}
            </code>
          }
          headerRight={
            <>
              {resolved.rangeBadge ? (
                <span
                  data-claude-mono
                  className="shrink-0 text-2xs tabular-nums"
                  style={{ color: "var(--cmd-footer-text)" }}
                >
                  {resolved.rangeBadge}
                </span>
              ) : null}
              {resolved.copyText.length > 0 ? (
                <button
                  type="button"
                  data-claude-action
                  aria-label={copyLabel}
                  onClick={() => copyToClipboard(resolved.copyText, undefined)}
                  onKeyDown={(event) => event.stopPropagation()}
                  className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 font-sans text-2xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                >
                  {isCopied ? (
                    <CheckIcon aria-hidden className="size-3 shrink-0" />
                  ) : (
                    <CopyIcon aria-hidden className="size-3 shrink-0" />
                  )}
                  <span>{copyLabel}</span>
                </button>
              ) : null}
            </>
          }
        >
          <FileReadWellBody
            lines={resolved.lines}
            pendingOutput={props.pendingOutput}
            outputError={props.outputError}
            emptyOutput={props.emptyOutput}
            outputSlot={props.outputSlot}
          />
        </ActivityNestedCard>
      ) : null}
    </ActivityRowTrigger>
  );
}
