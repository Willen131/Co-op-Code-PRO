import { resolveCoopMcpToolPresentation } from "@coop-code/shared/coopMcpToolPresentation";
import { T, useGT } from "gt-react";
import { CheckIcon, ChevronDownIcon, CopyIcon, ExternalLinkIcon } from "lucide-react";
import { useState } from "react";

import { useCopyToClipboard } from "~/hooks/useCopyToClipboard";
import { cn } from "~/lib/utils";

import { ActivityStatusDot } from "./TimelineRowParts";
import { ActivityInnerWell, ActivityNestedCard, ActivityRowTrigger } from "./ActivityPrimitives";
import "./claudeToolCards.css";
import {
  formatCoopToolHelpSummary,
  isGatewayPlaceholderTitle,
  unwrapDynamicToolFields,
} from "./coopGatewayTool.logic";
import {
  extractScalarBadges,
  formatGenericToolHeader,
  formatGenericToolTitle,
  formatSearchCountBadge,
  formatSearchQueryBadge,
  isApiDelegateTool,
  isRecord,
  isSafeHttpUrl,
  parseApiDelegateData,
  parseReadableToolError,
  toCleanRelativePath,
  tokenizeSoftJson,
  TOOL_CARD_UI_LABELS,
  tryParseJson,
  unwrapToolDisplayOutput,
} from "./toolCallDisplay.logic";
import type {
  ClaudeFileSearchItem,
  ClaudeToolCallCardProps,
  ClaudeWebSearchItem,
  JsonToken,
  ParsedApiDelegateData,
  ParsedToolError,
} from "./toolCallDisplay.types";

function buildKeyedJsonTokens(tokens: ReadonlyArray<JsonToken>) {
  const keyed: Array<{ readonly key: string; readonly token: JsonToken }> = [];
  let offset = 0;
  for (const token of tokens) {
    keyed.push({ key: `${offset}:${token.kind}`, token });
    offset += token.value.length + 1;
  }
  return keyed;
}

function buildKeyedItems<T>(items: ReadonlyArray<T>, getId: (item: T) => string) {
  const counts = new Map<string, number>();
  const result: Array<{ readonly key: string; readonly item: T }> = [];
  for (const item of items) {
    const id = getId(item);
    const next = (counts.get(id) ?? 0) + 1;
    counts.set(id, next);
    result.push({ key: `${next}:${id}`, item });
  }
  return result;
}

function SoftJsonCodeBlock(props: { readonly value: unknown }) {
  const keyed = buildKeyedJsonTokens(tokenizeSoftJson(props.value));
  if (keyed.length === 0) return null;
  return (
    <code data-claude-well-code className="block whitespace-pre-wrap break-words">
      {keyed.map(({ key, token }) => (
        <span key={key} data-claude-tok={token.type}>
          {token.value}
        </span>
      ))}
    </code>
  );
}

function ToolBadge(props: { readonly children: string; readonly mono?: boolean | undefined }) {
  return (
    <span
      data-claude-badge
      data-claude-mono={props.mono ? "" : undefined}
      className="inline-flex max-w-full items-center truncate rounded px-1.5 py-0.5 text-2xs leading-tight"
    >
      {props.children}
    </span>
  );
}

function ToolErrorWell(props: {
  readonly error: ParsedToolError;
  readonly hasPrecedingContent: boolean;
}) {
  return (
    <div data-claude-error-well role="alert" className={cn(props.hasPrecedingContent && "mt-2")}>
      <div className="font-sans text-xs font-medium leading-relaxed break-words">
        {props.error.headline}
      </div>
      {props.error.detailLines.length > 0 ? (
        <div
          data-claude-mono
          className="mt-1.5 max-h-[180px] space-y-0.5 overflow-y-auto text-2xs leading-relaxed whitespace-pre-wrap break-words opacity-85"
        >
          {buildKeyedItems(props.error.detailLines, (line) => line).map(({ key, item }) => (
            <div key={key}>{item}</div>
          ))}
        </div>
      ) : null}
    </div>
  );
}

function ApiDelegateStructuredBody(props: {
  readonly data: ParsedApiDelegateData;
  readonly hideSummaryForError: boolean;
}) {
  const { data } = props;
  const hasMetaPills =
    data.contextRefs.length > 0 || data.searchQuery !== null || data.constraints.length > 0;
  const showSummary = !props.hideSummaryForError && data.resultSummary !== null;
  return (
    <div className="space-y-2">
      {data.objective ? (
        <ActivityInnerWell className="max-h-[200px] overflow-y-auto">
          <div
            className="font-sans text-xs leading-relaxed whitespace-pre-wrap break-words"
            style={{ color: "var(--cmd-body-prose)" }}
          >
            {data.objective}
          </div>
        </ActivityInnerWell>
      ) : null}
      {hasMetaPills ? (
        <div className="flex flex-wrap items-center gap-1.5">
          {data.searchQuery ? (
            <ToolBadge>{formatSearchQueryBadge(data.searchQuery)}</ToolBadge>
          ) : null}
          {buildKeyedItems(data.contextRefs, (ref) => ref).map(({ key, item }) => (
            <ToolBadge key={key} mono>
              {item}
            </ToolBadge>
          ))}
          {buildKeyedItems(data.constraints, (con) => con).map(({ key, item }) => (
            <ToolBadge key={key}>{item}</ToolBadge>
          ))}
        </div>
      ) : null}
      {showSummary || data.sources.length > 0 ? (
        <div
          className="max-h-[240px] space-y-2 overflow-y-auto font-sans text-xs leading-relaxed"
          style={{ color: "var(--cmd-stdout-text)" }}
        >
          {showSummary ? (
            <div className="whitespace-pre-wrap break-words">{data.resultSummary}</div>
          ) : null}
          {data.sources.length > 0 ? (
            <ul className="space-y-1 pt-0.5 text-2xs">
              {buildKeyedItems(data.sources, (src) => src.url).map(({ key, item: src }) => (
                <li key={key} className="flex min-w-0 items-center gap-1.5">
                  {isSafeHttpUrl(src.url) ? (
                    <a
                      href={src.url}
                      target="_blank"
                      rel="noreferrer noopener"
                      className="inline-flex min-w-0 items-center gap-1 truncate hover:underline"
                      style={{ color: "var(--cmd-tok-cmd)" }}
                    >
                      <span className="truncate">{src.title}</span>
                      <ExternalLinkIcon aria-hidden className="size-2.5 shrink-0" />
                    </a>
                  ) : (
                    <span className="truncate">{src.title}</span>
                  )}
                </li>
              ))}
            </ul>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

function SearchResultsBody(props: {
  readonly workspaceRoot?: string | undefined;
  readonly fileSearchPattern?: string | null | undefined;
  readonly fileSearchResults?: ReadonlyArray<ClaudeFileSearchItem> | undefined;
  readonly webSearchPatterns?: ReadonlyArray<string> | undefined;
  readonly webSearchResults?: ReadonlyArray<ClaudeWebSearchItem> | undefined;
  readonly onFileClick?: ((filePathWithPosition: string) => void) | undefined;
}) {
  const gt = useGT();
  const fileItems = props.fileSearchResults ?? [];
  const webItems = props.webSearchResults ?? [];
  const patterns = [
    ...(props.fileSearchPattern?.trim() ? [props.fileSearchPattern.trim()] : []),
    ...(props.webSearchPatterns ?? []).map((p) => p.trim()).filter(Boolean),
  ];
  return (
    <div className="space-y-2">
      {patterns.length > 0 ? (
        <div className="flex flex-wrap gap-1.5">
          {buildKeyedItems(patterns, (pat) => pat).map(({ key, item: pat }) => (
            <ToolBadge key={key} mono>
              {pat}
            </ToolBadge>
          ))}
        </div>
      ) : null}
      {fileItems.length > 0 || webItems.length > 0 ? (
        <ActivityInnerWell className="max-h-[240px] space-y-1.5 overflow-y-auto">
          {buildKeyedItems(fileItems, (item) => `${item.fileName}:${item.line ?? 0}`).map(
            ({ key, item }) => {
              const rel = toCleanRelativePath(item.fileName, props.workspaceRoot);
              const loc = item.line !== undefined ? `${rel}:${item.line}` : rel;
              const targetLoc =
                item.line !== undefined ? `${item.fileName}:${item.line}` : item.fileName;
              return (
                <div key={key} className="min-w-0 text-xs">
                  {props.onFileClick ? (
                    <button
                      type="button"
                      data-claude-mono
                      onClick={() => props.onFileClick?.(targetLoc)}
                      className="max-w-full truncate text-left hover:underline"
                      style={{ color: "var(--cmd-tok-cmd)" }}
                    >
                      {loc}
                    </button>
                  ) : (
                    <div
                      data-claude-mono
                      className="truncate"
                      style={{ color: "var(--cmd-tok-plain)" }}
                    >
                      {loc}
                    </div>
                  )}
                  {item.preview?.trim() ? (
                    <div
                      data-claude-mono
                      className="truncate text-2xs"
                      style={{ color: "var(--cmd-stdout-text)" }}
                    >
                      {item.preview.trim()}
                    </div>
                  ) : null}
                </div>
              );
            },
          )}
          {buildKeyedItems(webItems, (item) => item.url ?? item.title ?? "").map(
            ({ key, item }) => {
              const label = item.title?.trim() || item.url?.trim() || gt("Search result");
              return (
                <div key={key} className="min-w-0 space-y-0.5 text-xs">
                  {isSafeHttpUrl(item.url) ? (
                    <a
                      href={item.url}
                      target="_blank"
                      rel="noreferrer noopener"
                      className="inline-flex max-w-full items-center gap-1 truncate font-medium hover:underline"
                      style={{ color: "var(--cmd-tok-cmd)" }}
                    >
                      <span className="truncate">{label}</span>
                      <ExternalLinkIcon aria-hidden className="size-2.5 shrink-0" />
                    </a>
                  ) : (
                    <div className="truncate font-medium" style={{ color: "var(--cmd-tok-plain)" }}>
                      {label}
                    </div>
                  )}
                  {item.snippet?.trim() ? (
                    <div
                      className="line-clamp-2 text-2xs"
                      style={{ color: "var(--cmd-stdout-text)" }}
                    >
                      {item.snippet.trim()}
                    </div>
                  ) : null}
                </div>
              );
            },
          )}
        </ActivityInnerWell>
      ) : null}
    </div>
  );
}

function hasNonEmptyToolInput(rawInput: unknown): boolean {
  if (rawInput === undefined || rawInput === null) return false;
  if (typeof rawInput === "string") {
    const trimmed = rawInput.trim();
    return trimmed.length > 0 && trimmed !== "{}";
  }
  if (isRecord(rawInput)) return Object.values(rawInput).some((val) => val !== undefined);
  if (Array.isArray(rawInput)) return rawInput.length > 0;
  return true;
}

function GenericToolBody(props: {
  readonly rawInput: unknown;
  readonly displayOutput: ReturnType<typeof unwrapToolDisplayOutput>;
  readonly suppressOutput: boolean;
}) {
  const normalizedInput =
    typeof props.rawInput === "string"
      ? (tryParseJson(props.rawInput) ?? props.rawInput)
      : props.rawInput;
  const badges = extractScalarBadges(normalizedInput);
  const showWell = badges === null && hasNonEmptyToolInput(props.rawInput);
  const hasInputBlock = badges !== null || showWell;
  const output = props.suppressOutput ? null : props.displayOutput;

  return (
    <div>
      {badges !== null ? (
        <div className="flex flex-wrap items-center gap-1.5">
          {badges.map((badge) => (
            <span
              key={badge.key}
              data-claude-badge
              className="inline-flex max-w-full items-center gap-1 rounded px-2 py-0.5 text-2xs leading-tight"
            >
              <span data-claude-tok="flag" className="shrink-0 font-sans">
                {`${badge.key}:`}
              </span>
              <code data-claude-mono data-claude-tok="plain" className="truncate">
                {badge.value}
              </code>
            </span>
          ))}
        </div>
      ) : showWell ? (
        <ActivityInnerWell>
          <SoftJsonCodeBlock value={props.rawInput} />
        </ActivityInnerWell>
      ) : null}

      {output !== null ? (
        <div
          data-claude-stdout
          className={cn("max-h-[240px] overflow-y-auto", hasInputBlock && "mt-2")}
          style={{ color: "var(--cmd-stdout-text)" }}
        >
          {output.isJson ? (
            <SoftJsonCodeBlock value={output.value} />
          ) : (
            <div className="whitespace-pre-wrap break-words">{output.text}</div>
          )}
        </div>
      ) : null}
    </div>
  );
}

function resolveCopyText(
  rawInput: unknown,
  outputText: string | null,
  errorText: string | null,
): string | null {
  if (errorText) return errorText;
  if (outputText) return outputText;
  if (!hasNonEmptyToolInput(rawInput)) return null;
  return typeof rawInput === "string" ? rawInput : (JSON.stringify(rawInput, null, 2) ?? null);
}

export function ClaudeToolCallCard(props: ClaudeToolCallCardProps) {
  const gt = useGT();
  const [uncontrolledExpanded, setUncontrolledExpanded] = useState(props.defaultExpanded ?? false);
  const [showRawJson, setShowRawJson] = useState(false);
  const { copyToClipboard, isCopied } = useCopyToClipboard({ timeout: 1500 });

  const unwrappedGateway = unwrapDynamicToolFields(props.toolName, props.rawInput, props.title);
  const effectiveToolName = unwrappedGateway.toolName;
  const effectiveRawInput = unwrappedGateway.input;
  const isDelegate = isApiDelegateTool(effectiveToolName);
  const delegateData = isDelegate
    ? parseApiDelegateData(effectiveRawInput, props.rawOutput, {
        pollCount: props.pollCount,
        workspaceRoot: props.workspaceRoot,
      })
    : null;
  const parsedError = parseReadableToolError(props.rawOutput, props.explicitError);
  const displayOutput = unwrapToolDisplayOutput(props.rawOutput);
  const hasSearchMode =
    props.fileSearchResults !== undefined || props.webSearchResults !== undefined;
  const hasBodyContent =
    isDelegate ||
    hasSearchMode ||
    hasNonEmptyToolInput(effectiveRawInput) ||
    displayOutput !== null ||
    parsedError !== null ||
    Boolean(props.pendingOutput) ||
    props.mediaSlot !== undefined;

  const canExpand = props.canExpand ?? hasBodyContent;
  const isExpanded = canExpand && (props.expanded ?? uncontrolledExpanded);
  const failed =
    Boolean(props.failed) || parsedError !== null || Boolean(delegateData?.isFailedStatus);
  const warning = !failed && (Boolean(props.warning) || Boolean(delegateData?.isWarningStatus));

  const resolvedPropTitle =
    unwrappedGateway.isUnwrappedCall && isGatewayPlaceholderTitle(props.title, props.toolName)
      ? undefined
      : props.title;
  const coopDisplayTitle = unwrappedGateway.isUnwrappedCall
    ? resolveCoopMcpToolPresentation(effectiveToolName, effectiveRawInput)?.displayName
    : undefined;
  const rowTitle = delegateData
    ? delegateData.hasSpecificTitle
      ? delegateData.collapsedTitle
      : (resolvedPropTitle ?? delegateData.collapsedTitle)
    : (resolvedPropTitle ??
      coopDisplayTitle ??
      formatGenericToolTitle(effectiveToolName, props.fileSearchPattern, props.webSearchPatterns));

  const headerCategory = delegateData
    ? (props.headerCategory ?? delegateData.headerCategory)
    : hasSearchMode
      ? (props.headerCategory ??
        (props.fileSearchResults !== undefined
          ? TOOL_CARD_UI_LABELS.fileSearchHeader
          : TOOL_CARD_UI_LABELS.webSearchHeader))
      : (props.headerCategory ?? formatGenericToolHeader(effectiveToolName));

  const searchCount =
    (props.fileSearchResults?.length ?? 0) + (props.webSearchResults?.length ?? 0);
  const copyText = resolveCopyText(
    effectiveRawInput,
    displayOutput?.text ?? null,
    parsedError?.rawText ?? null,
  );
  const copyLabel = isCopied ? gt("Copied") : TOOL_CARD_UI_LABELS.copy;
  const rawToggleLabel = showRawJson
    ? TOOL_CARD_UI_LABELS.structuredView
    : TOOL_CARD_UI_LABELS.rawJson;

  const handleToggle = () => {
    if (!canExpand) return;
    if (props.onToggle) {
      props.onToggle();
      return;
    }
    setUncontrolledExpanded((prev) => !prev);
  };

  const hasPrecedingBody = Boolean(
    (delegateData &&
      !showRawJson &&
      (delegateData.objective || delegateData.contextRefs.length > 0)) ||
    ((!delegateData || showRawJson) && hasNonEmptyToolInput(effectiveRawInput)) ||
    hasSearchMode,
  );

  if (unwrappedGateway.isHelp) {
    const helpLabel = formatCoopToolHelpSummary(props.title, effectiveRawInput);
    return (
      <div
        data-coop-tool-help="true"
        data-work-entry-id={props.workEntryId}
        data-v2-item-type={props.v2ItemType}
        data-v2-item-visibility={props.v2ItemVisibility}
        className="min-w-0 py-0.5"
      >
        <button
          type="button"
          disabled={!canExpand}
          aria-expanded={canExpand ? isExpanded : undefined}
          aria-label={props.accessibleLabel ?? helpLabel}
          onClick={canExpand ? handleToggle : undefined}
          style={failed ? { color: "var(--cmd-trigger-error)" } : undefined}
          className={cn(
            "flex max-w-full min-w-0 items-center gap-1 rounded py-0.5 text-left text-xs leading-4 text-muted-foreground/75 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
            canExpand && "cursor-pointer hover:text-muted-foreground",
          )}
        >
          {props.running ? <ActivityStatusDot /> : null}
          <span className="min-w-0 truncate">{props.labelNode ?? helpLabel}</span>
          {canExpand ? (
            <ChevronDownIcon
              aria-hidden
              className={cn(
                "size-3 shrink-0 opacity-60 motion-safe:transition-transform",
                isExpanded ? "rotate-0" : "-rotate-90",
              )}
            />
          ) : null}
        </button>
        {isExpanded ? (
          <div
            data-coop-tool-help-body="true"
            className="mt-1 border-s border-border/50 ps-2.5 text-xs text-muted-foreground select-text"
          >
            <GenericToolBody
              rawInput={effectiveRawInput}
              displayOutput={displayOutput}
              suppressOutput={parsedError !== null}
            />
            {parsedError !== null ? (
              <ToolErrorWell error={parsedError} hasPrecedingContent={hasPrecedingBody} />
            ) : null}
            {props.pendingOutput ? (
              <div
                className="mt-1.5 flex items-center gap-1.5 font-sans text-xs italic"
                style={{ color: "var(--cmd-header-text)" }}
              >
                <ActivityStatusDot />
                <span>
                  <T>Loading output…</T>
                </span>
              </div>
            ) : null}
          </div>
        ) : null}
      </div>
    );
  }

  return (
    <ActivityRowTrigger
      label={props.labelNode ?? rowTitle}
      accessibleLabel={props.accessibleLabel ?? rowTitle}
      tooltip={props.tooltip}
      expanded={isExpanded}
      canExpand={canExpand}
      running={props.running}
      failed={failed}
      warning={warning}
      onToggle={canExpand ? handleToggle : undefined}
      actions={props.actions}
      workEntryId={props.workEntryId}
      v2ItemType={props.v2ItemType}
      v2ItemVisibility={props.v2ItemVisibility}
      badges={
        delegateData && (delegateData.statusLabel || delegateData.pollCountLabel) ? (
          <span className="inline-flex shrink-0 items-center gap-1">
            {delegateData.statusLabel ? <ToolBadge>{delegateData.statusLabel}</ToolBadge> : null}
            {delegateData.pollCountLabel ? (
              <ToolBadge>{delegateData.pollCountLabel}</ToolBadge>
            ) : null}
          </span>
        ) : undefined
      }
    >
      {isExpanded ? (
        <ActivityNestedCard
          failed={failed}
          headerLeft={
            <>
              <span className="truncate">{headerCategory}</span>
              {delegateData?.statusLabel ? <ToolBadge>{delegateData.statusLabel}</ToolBadge> : null}
              {delegateData?.maxToolRoundsLabel ? (
                <ToolBadge>{delegateData.maxToolRoundsLabel}</ToolBadge>
              ) : null}
              {delegateData?.pollCountLabel ? (
                <ToolBadge>{delegateData.pollCountLabel}</ToolBadge>
              ) : null}
              {hasSearchMode ? <ToolBadge>{formatSearchCountBadge(searchCount)}</ToolBadge> : null}
            </>
          }
          headerRight={
            <>
              {isDelegate ? (
                <button
                  type="button"
                  data-claude-action
                  onClick={() => setShowRawJson((prev) => !prev)}
                  className="inline-flex shrink-0 items-center rounded px-1.5 py-0.5 font-sans text-2xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                >
                  {rawToggleLabel}
                </button>
              ) : null}
              {copyText !== null ? (
                <button
                  type="button"
                  data-claude-action
                  aria-label={copyLabel}
                  onClick={() => copyToClipboard(copyText, undefined)}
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
          {delegateData && !showRawJson ? (
            <ApiDelegateStructuredBody
              data={delegateData}
              hideSummaryForError={parsedError !== null}
            />
          ) : hasSearchMode ? (
            <SearchResultsBody
              workspaceRoot={props.workspaceRoot}
              fileSearchPattern={props.fileSearchPattern}
              fileSearchResults={props.fileSearchResults}
              webSearchPatterns={props.webSearchPatterns}
              webSearchResults={props.webSearchResults}
              onFileClick={props.onFileClick}
            />
          ) : (
            <GenericToolBody
              rawInput={effectiveRawInput}
              displayOutput={displayOutput}
              suppressOutput={parsedError !== null}
            />
          )}
          {parsedError !== null ? (
            <ToolErrorWell error={parsedError} hasPrecedingContent={hasPrecedingBody} />
          ) : null}
          {props.pendingOutput ? (
            <div
              className="mt-2 flex items-center gap-1.5 font-sans text-xs italic"
              style={{ color: "var(--cmd-header-text)" }}
            >
              <ActivityStatusDot />
              <span>
                <T>Loading output…</T>
              </span>
            </div>
          ) : null}
          {props.mediaSlot !== undefined ? <div className="mt-2">{props.mediaSlot}</div> : null}
        </ActivityNestedCard>
      ) : null}
    </ActivityRowTrigger>
  );
}
