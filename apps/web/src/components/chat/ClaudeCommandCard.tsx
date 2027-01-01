import { msg, T, useGT, Var } from "gt-react";
import { CheckIcon, CopyIcon } from "lucide-react";
import { useState, type ReactNode } from "react";

import { useCopyToClipboard } from "~/hooks/useCopyToClipboard";

import { ActivityInnerWell, ActivityNestedCard, ActivityRowTrigger } from "./ActivityPrimitives";
import "./claudeToolCards.css";
import type { AlignedStdoutRow, CodeToken, ParsedStdout, ShellLabel } from "./commandDisplay.types";

export interface ClaudeCommandCardProps {
  readonly summary: string;
  readonly shellLabel: ShellLabel;
  readonly cleanCode: string;
  readonly tokens: ReadonlyArray<CodeToken>;
  readonly expanded?: boolean | undefined;
  readonly defaultExpanded?: boolean | undefined;
  readonly onToggle?: (() => void) | undefined;
  readonly parsedStdout?: ParsedStdout | null | undefined;
  readonly stderrText?: string | null | undefined;
  readonly exitCode?: number | undefined;
  readonly running?: boolean | undefined;
  readonly failed?: boolean | undefined;
  readonly pendingOutput?: boolean | undefined;
  readonly outputError?: string | null | undefined;
  readonly emptyOutput?: boolean | undefined;
  readonly truncatedOutput?: boolean | undefined;
  readonly outputSlot?: ReactNode | undefined;
  readonly workEntryId?: string | undefined;
  readonly v2ItemType?: string | undefined;
  readonly v2ItemVisibility?: string | undefined;
  readonly accessibleLabel?: string | undefined;
  readonly tooltip?: string | undefined;
}

function buildKeyedTokens(tokens: ReadonlyArray<CodeToken>) {
  const result: Array<{ readonly key: string; readonly token: CodeToken }> = [];
  let offset = 0;
  for (const token of tokens) {
    result.push({ key: `${offset}:${token.type}`, token });
    offset += token.value.length + 1;
  }
  return result;
}

function buildKeyedRows(rows: ReadonlyArray<AlignedStdoutRow> | undefined) {
  const result: Array<{ readonly key: string; readonly row: AlignedStdoutRow }> = [];
  if (!rows) return result;
  let index = 0;
  for (const row of rows) {
    index += 1;
    result.push({ key: `${index}:${row.path}:${row.rawBytes}`, row });
  }
  return result;
}

function ClaudeCommandStdout(props: {
  readonly outputSlot?: ReactNode | undefined;
  readonly parsedStdout?: ParsedStdout | null | undefined;
  readonly stderrText?: string | null | undefined;
  readonly pendingOutput?: boolean | undefined;
  readonly outputError?: string | null | undefined;
  readonly emptyOutput?: boolean | undefined;
  readonly truncatedOutput?: boolean | undefined;
  readonly running?: boolean | undefined;
}) {
  if (props.outputSlot !== undefined && props.outputSlot !== null) {
    return (
      <div className="mt-2.5 px-0.5" style={{ color: "var(--cmd-stdout-text)" }}>
        {props.outputSlot}
      </div>
    );
  }

  const keyedRows = buildKeyedRows(props.parsedStdout?.alignedRows);
  const restText = props.parsedStdout?.restText ?? "";
  const footerTimestamp = props.parsedStdout?.footerTimestamp;
  const hasStdout = keyedRows.length > 0 || restText.length > 0;
  const hasStderr = Boolean(props.stderrText && props.stderrText.length > 0);
  const error = props.outputError;
  const showLoading = Boolean(props.pendingOutput) && !error && !hasStdout && !hasStderr;
  const showEmpty =
    Boolean(props.emptyOutput) &&
    !props.pendingOutput &&
    !error &&
    !hasStdout &&
    !hasStderr &&
    !props.running;

  if (
    !props.truncatedOutput &&
    !error &&
    !showLoading &&
    !hasStdout &&
    !hasStderr &&
    !showEmpty &&
    !footerTimestamp
  ) {
    return null;
  }

  return (
    <div data-claude-stdout className="mt-2.5 space-y-1.5 overflow-y-auto px-0.5">
      {props.truncatedOutput ? (
        <div className="italic" style={{ color: "var(--cmd-footer-text)" }}>
          <T>Earlier output not shown</T>
        </div>
      ) : null}
      {error ? (
        <div style={{ color: "var(--cmd-stderr-text)" }}>
          <T>
            Couldn&apos;t load output: <Var>{error}</Var>
          </T>
        </div>
      ) : null}
      {showLoading ? (
        <div className="italic" style={{ color: "var(--cmd-footer-text)" }}>
          <T>Loading output…</T>
        </div>
      ) : null}
      {keyedRows.length > 0 ? (
        <div className="space-y-0.5">
          {keyedRows.map(({ key, row }) => (
            <div key={key} className="flex items-baseline justify-between gap-4">
              <code
                data-claude-mono
                className="min-w-0 break-all"
                style={{ color: "var(--cmd-stdout-text)" }}
              >
                {row.path}
              </code>
              <code
                data-claude-mono
                className="shrink-0 tabular-nums"
                style={{ color: "var(--cmd-footer-text)" }}
              >
                {`${row.rawBytes.toLocaleString("en-US")} B (${row.humanSize})`}
              </code>
            </div>
          ))}
        </div>
      ) : null}
      {restText.length > 0 ? (
        <pre
          data-claude-mono
          className="m-0 whitespace-pre-wrap break-words"
          style={{ color: "var(--cmd-stdout-text)" }}
        >
          {restText}
        </pre>
      ) : null}
      {props.stderrText ? (
        <pre
          data-claude-mono
          className="m-0 whitespace-pre-wrap break-words"
          style={{ color: "var(--cmd-stderr-text)" }}
        >
          {props.stderrText}
        </pre>
      ) : null}
      {showEmpty ? (
        <div className="italic" style={{ color: "var(--cmd-footer-text)" }}>
          <T>No output.</T>
        </div>
      ) : null}
      {footerTimestamp ? (
        <div className="pt-0.5 text-2xs" style={{ color: "var(--cmd-footer-text)" }}>
          {footerTimestamp}
        </div>
      ) : null}
    </div>
  );
}

export function ClaudeCommandCard(props: ClaudeCommandCardProps) {
  const gt = useGT();
  const [uncontrolledExpanded, setUncontrolledExpanded] = useState(props.defaultExpanded ?? false);
  const isExpanded = props.expanded ?? uncontrolledExpanded;
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    timeout: 1500,
    target: {
      target: "command",
      unavailableMessage: msg("Clipboard API is unavailable while copying command."),
      failureMessage: msg("Failed to copy command to the clipboard."),
    },
  });
  const copyLabel = isCopied ? gt("Copied") : gt("Copy command");
  const hasError = Boolean(props.failed) || (props.exitCode !== undefined && props.exitCode !== 0);
  const keyedTokens = buildKeyedTokens(props.tokens);

  const handleToggle = () => {
    if (props.onToggle) {
      props.onToggle();
      return;
    }
    setUncontrolledExpanded((prev) => !prev);
  };

  const exitCode = props.exitCode;

  return (
    <ActivityRowTrigger
      label={props.summary}
      accessibleLabel={props.accessibleLabel ?? props.summary}
      tooltip={props.tooltip}
      expanded={isExpanded}
      canExpand
      running={props.running}
      failed={hasError}
      onToggle={handleToggle}
      workEntryId={props.workEntryId}
      v2ItemType={props.v2ItemType}
      v2ItemVisibility={props.v2ItemVisibility}
    >
      {isExpanded ? (
        <ActivityNestedCard
          failed={hasError}
          headerLeft={
            <>
              <span className="truncate">{props.shellLabel}</span>
              {exitCode !== undefined && exitCode !== 0 ? (
                <span className="shrink-0" style={{ color: "var(--cmd-stderr-text)" }}>
                  <T>
                    exit <Var>{exitCode}</Var>
                  </T>
                </span>
              ) : null}
            </>
          }
          headerRight={
            <button
              type="button"
              data-claude-action
              aria-label={copyLabel}
              onClick={() => copyToClipboard(props.cleanCode, undefined)}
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
          }
        >
          <ActivityInnerWell>
            <code data-claude-well-code className="block whitespace-pre-wrap break-words">
              <span
                aria-hidden
                className="select-none"
                style={{ color: "var(--cmd-prompt-color)" }}
              >
                {"$ "}
              </span>
              {keyedTokens.length > 0 ? (
                keyedTokens.map(({ key, token }) => (
                  <span key={key} data-claude-tok={token.type}>
                    {token.value}
                  </span>
                ))
              ) : (
                <span data-claude-tok="plain">{props.cleanCode}</span>
              )}
            </code>
          </ActivityInnerWell>

          <ClaudeCommandStdout
            outputSlot={props.outputSlot}
            parsedStdout={props.parsedStdout}
            stderrText={props.stderrText}
            pendingOutput={props.pendingOutput}
            outputError={props.outputError}
            emptyOutput={props.emptyOutput}
            truncatedOutput={props.truncatedOutput}
            running={props.running}
          />
        </ActivityNestedCard>
      ) : null}
    </ActivityRowTrigger>
  );
}
