import { formatDiffCount } from "@coop-code/client-runtime/diff-count";
import { T, useGT } from "gt-react";
import { useState, type ReactNode } from "react";

import { cn } from "~/lib/utils";

import { ActivityNestedCard, ActivityRowTrigger } from "./ActivityPrimitives";
import "./claudeToolCards.css";

export interface ClaudeFileDiffChange {
  readonly operation: string;
  readonly oldPath?: string | undefined;
  readonly path: string;
}

export interface ClaudeFileDiffCardProps {
  readonly filePath: string;
  readonly displayTitle?: string | undefined;
  readonly additions?: number | undefined;
  readonly deletions?: number | undefined;
  readonly diffText?: string | null | undefined;
  readonly changes?: ReadonlyArray<ClaudeFileDiffChange> | undefined;
  readonly failed?: boolean | undefined;
  readonly running?: boolean | undefined;
  readonly expanded?: boolean | undefined;
  readonly defaultExpanded?: boolean | undefined;
  readonly onToggle?: (() => void) | undefined;
  readonly canExpand?: boolean | undefined;
  readonly onOpenDiff?: (() => void) | undefined;
  readonly children?: ReactNode | undefined;
  readonly workEntryId?: string | undefined;
  readonly v2ItemType?: string | undefined;
  readonly v2ItemVisibility?: string | undefined;
  readonly accessibleLabel?: string | undefined;
  readonly tooltip?: string | undefined;
}

type DiffLineKind = "hunk" | "add" | "del" | "meta" | "ctx";

function classifyDiffLine(line: string): DiffLineKind {
  if (line.startsWith("@@")) return "hunk";
  if (
    line.startsWith("+++") ||
    line.startsWith("---") ||
    line.startsWith("diff ") ||
    line.startsWith("index ")
  ) {
    return "meta";
  }
  if (line.startsWith("+")) return "add";
  if (line.startsWith("-")) return "del";
  return "ctx";
}

function buildDiffLines(diffText: string | null | undefined) {
  const result: Array<{
    readonly key: string;
    readonly kind: DiffLineKind;
    readonly line: string;
  }> = [];
  if (!diffText?.trim()) return result;
  let lineNumber = 0;
  for (const line of diffText.split(/\r?\n/u)) {
    lineNumber += 1;
    result.push({ key: `L${lineNumber}`, kind: classifyDiffLine(line), line });
  }
  return result;
}

function buildKeyedChanges(changes: ReadonlyArray<ClaudeFileDiffChange> | undefined) {
  const result: Array<{ readonly key: string; readonly change: ClaudeFileDiffChange }> = [];
  if (!changes) return result;
  let index = 0;
  for (const change of changes) {
    index += 1;
    result.push({
      key: `${index}:${change.operation}:${change.oldPath ?? ""}:${change.path}`,
      change,
    });
  }
  return result;
}

const EMPTY_DIFF_LINES: ReturnType<typeof buildDiffLines> = [];
const EMPTY_KEYED_CHANGES: ReturnType<typeof buildKeyedChanges> = [];

export function ClaudeFileDiffCard(props: ClaudeFileDiffCardProps) {
  const gt = useGT();
  const [uncontrolledExpanded, setUncontrolledExpanded] = useState(props.defaultExpanded ?? false);
  const isExpandable = props.canExpand ?? true;
  const isExpanded = isExpandable && (props.expanded ?? uncontrolledExpanded);
  const headerTitle = props.displayTitle ?? props.filePath;
  const diffLines = isExpanded ? buildDiffLines(props.diffText) : EMPTY_DIFF_LINES;
  const keyedChanges = isExpanded ? buildKeyedChanges(props.changes) : EMPTY_KEYED_CHANGES;

  const handleToggle = () => {
    if (!isExpandable) return;
    if (props.onToggle) {
      props.onToggle();
      return;
    }
    setUncontrolledExpanded((prev) => !prev);
  };

  const hasError = Boolean(props.failed);
  const hasWellBody = diffLines.length > 0 || keyedChanges.length > 0;
  const badges =
    props.additions !== undefined || props.deletions !== undefined ? (
      <>
        {props.additions !== undefined ? (
          <code
            data-claude-mono
            data-claude-pill="add"
            className="shrink-0 rounded-full px-1.5 py-0.5 text-2xs leading-none tabular-nums"
          >
            {`+${formatDiffCount(props.additions)}`}
          </code>
        ) : null}
        {props.deletions !== undefined ? (
          <code
            data-claude-mono
            data-claude-pill="del"
            className="shrink-0 rounded-full px-1.5 py-0.5 text-2xs leading-none tabular-nums"
          >
            {`-${formatDiffCount(props.deletions)}`}
          </code>
        ) : null}
      </>
    ) : undefined;

  return (
    <ActivityRowTrigger
      label={headerTitle}
      accessibleLabel={props.accessibleLabel ?? headerTitle}
      tooltip={props.tooltip}
      expanded={isExpanded}
      canExpand={isExpandable}
      running={props.running}
      failed={hasError}
      badges={badges}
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
              {props.filePath}
            </code>
          }
          headerRight={
            props.onOpenDiff ? (
              <button
                type="button"
                data-claude-action
                aria-label={gt("Open diff")}
                onClick={() => props.onOpenDiff?.()}
                onKeyDown={(event) => event.stopPropagation()}
                className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 font-sans text-2xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
              >
                <T>Open diff</T>
              </button>
            ) : undefined
          }
        >
          {hasWellBody ? (
            <div
              data-claude-well
              data-claude-diff-well
              className="space-y-2 overflow-auto px-0 py-2"
            >
              {diffLines.length > 0 ? (
                <div>
                  {diffLines.map(({ key, kind, line }) => (
                    <code
                      key={key}
                      data-claude-diff-line={kind}
                      className="block px-3.5 whitespace-pre-wrap break-words"
                    >
                      {line || " "}
                    </code>
                  ))}
                </div>
              ) : null}

              {keyedChanges.length > 0 ? (
                <ul
                  data-claude-mono
                  className="space-y-1 px-3.5 text-xs leading-relaxed"
                  style={{ color: "var(--cmd-stdout-text)" }}
                >
                  {keyedChanges.map(({ key, change }) => (
                    <li key={key} className="break-all">
                      <span data-claude-tok="cmd">{change.operation}</span>{" "}
                      {change.oldPath ? `${change.oldPath} → ` : ""}
                      {change.path}
                    </li>
                  ))}
                </ul>
              ) : null}
            </div>
          ) : null}

          {props.children !== undefined && props.children !== null ? (
            <div
              data-claude-well={!hasWellBody ? "true" : undefined}
              className={cn(hasWellBody && "mt-2", !hasWellBody && "overflow-auto")}
            >
              {props.children}
            </div>
          ) : null}
        </ActivityNestedCard>
      ) : null}
    </ActivityRowTrigger>
  );
}
