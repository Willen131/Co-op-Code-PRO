import type { ReactNode } from "react";

export type JsonSemanticKind =
  | "key"
  | "string"
  | "number"
  | "boolean"
  | "null"
  | "punct"
  | "whitespace"
  | "plain";

export type ClaudeTokClass = "cmd" | "flag" | "str" | "op" | "comment" | "plain";

export interface JsonToken {
  readonly kind: JsonSemanticKind;
  readonly type: ClaudeTokClass;
  readonly value: string;
}

export interface ScalarBadge {
  readonly key: string;
  readonly value: string;
}

export interface ParsedToolError {
  readonly headline: string;
  readonly detailLines: ReadonlyArray<string>;
  readonly rawText: string;
}

export interface DelegateSourceItem {
  readonly title: string;
  readonly url: string;
}

export interface ParseApiDelegateOptions {
  readonly pollCount?: number | undefined;
  readonly workspaceRoot?: string | undefined;
}

export interface ParsedApiDelegateData {
  readonly collapsedTitle: string;
  readonly hasSpecificTitle: boolean;
  readonly headerCategory: string;
  readonly statusLabel: string | null;
  readonly isFailedStatus: boolean;
  readonly isWarningStatus: boolean;
  readonly maxToolRoundsLabel: string | null;
  readonly pollCountLabel: string | null;
  readonly objective: string | null;
  readonly searchQuery: string | null;
  readonly constraints: ReadonlyArray<string>;
  readonly contextRefs: ReadonlyArray<string>;
  readonly resultSummary: string | null;
  readonly sources: ReadonlyArray<DelegateSourceItem>;
}

export interface ClaudeFileSearchItem {
  readonly fileName: string;
  readonly line?: number | undefined;
  readonly column?: number | undefined;
  readonly preview?: string | undefined;
}

export interface ClaudeWebSearchItem {
  readonly title?: string | undefined;
  readonly url?: string | undefined;
  readonly snippet?: string | undefined;
}

export interface ClaudeToolCallCardProps {
  readonly toolName?: string | null | undefined;
  readonly title?: string | undefined;
  readonly labelNode?: ReactNode | undefined;
  readonly headerCategory?: string | undefined;
  readonly rawInput?: unknown;
  readonly rawOutput?: unknown;
  readonly explicitError?: string | null | undefined;
  readonly pollCount?: number | undefined;
  readonly workspaceRoot?: string | undefined;
  readonly fileSearchPattern?: string | null | undefined;
  readonly fileSearchResults?: ReadonlyArray<ClaudeFileSearchItem> | undefined;
  readonly webSearchPatterns?: ReadonlyArray<string> | undefined;
  readonly webSearchResults?: ReadonlyArray<ClaudeWebSearchItem> | undefined;
  readonly expanded?: boolean | undefined;
  readonly defaultExpanded?: boolean | undefined;
  readonly canExpand?: boolean | undefined;
  readonly onToggle?: (() => void) | undefined;
  readonly running?: boolean | undefined;
  readonly failed?: boolean | undefined;
  readonly warning?: boolean | undefined;
  readonly pendingOutput?: boolean | undefined;
  readonly mediaSlot?: ReactNode | undefined;
  readonly actions?: ReactNode | undefined;
  readonly tooltip?: string | undefined;
  readonly accessibleLabel?: string | undefined;
  readonly workEntryId?: string | undefined;
  readonly v2ItemType?: string | undefined;
  readonly v2ItemVisibility?: string | undefined;
  readonly onFileClick?: ((filePathWithPosition: string) => void) | undefined;
}
