import {
  assistantCitationsToPlainText,
  splitsSurrogatePair,
} from "@coop-code/shared/assistantCitations";
import { parseThreadLinkHref } from "@coop-code/shared/threadLinks";
import {
  isAttachmentOnlyBootstrapPrompt,
  replaceComposerContextReferences,
} from "@coop-code/shared/composerContextReferences";
import type { Nodes } from "mdast";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified } from "unified";

import type { MessagesTimelineRow } from "./MessagesTimeline.logic";

export type TimelineMinimapItemKind = "user" | "milestone" | "attention";

export type TimelineMinimapSemanticTag =
  | "plan"
  | "compaction"
  | "handoff"
  | "approval"
  | "input"
  | "failed"
  | "interrupted";

export interface TimelineMinimapItem {
  readonly id: string;
  readonly rowIndex: number;
  readonly kind?: TimelineMinimapItemKind;
  readonly semanticTag?: TimelineMinimapSemanticTag | null;
  readonly userText: string | null;
  readonly assistantText: string | null;
}

export const TIMELINE_MINIMAP_MAX_SLOTS = 80;

export interface TimelineMinimapSlot {
  readonly id: string;
  readonly item: TimelineMinimapItem;
  readonly kind: TimelineMinimapItemKind;
  readonly startItemIndex: number;
  readonly endItemIndex: number;
  readonly startRowIndex: number;
  readonly nextTurnRowIndex: number | undefined;
}

const ITEM_KIND_PRIORITY: Record<TimelineMinimapItemKind, number> = {
  user: 0,
  milestone: 1,
  attention: 2,
};

function mergeSlotKind(
  items: ReadonlyArray<TimelineMinimapItem>,
  startIndex: number,
  endIndex: number,
): TimelineMinimapItemKind {
  let highest: TimelineMinimapItemKind = "user";
  for (let index = startIndex; index <= endIndex; index += 1) {
    const candidate = items[index]?.kind ?? "user";
    if (ITEM_KIND_PRIORITY[candidate] > ITEM_KIND_PRIORITY[highest]) {
      highest = candidate;
      if (highest === "attention") break;
    }
  }
  return highest;
}

export function bucketTimelineMinimapItems(
  items: ReadonlyArray<TimelineMinimapItem>,
  maxSlots: number = TIMELINE_MINIMAP_MAX_SLOTS,
): TimelineMinimapSlot[] {
  const count = items.length;
  if (count === 0) return [];
  const cap = Math.max(1, maxSlots);
  if (count <= cap) {
    return items.map((item, index) => ({
      id: item.id,
      item,
      kind: item.kind ?? "user",
      startItemIndex: index,
      endItemIndex: index,
      startRowIndex: item.rowIndex,
      nextTurnRowIndex: items[index + 1]?.rowIndex,
    }));
  }
  const slots = new Array<TimelineMinimapSlot>(cap);
  for (let slotIndex = 0; slotIndex < cap; slotIndex += 1) {
    const startItemIndex = Math.floor((slotIndex * count) / cap);
    const nextStartItemIndex = Math.floor(((slotIndex + 1) * count) / cap);
    const endItemIndex = Math.max(startItemIndex, nextStartItemIndex - 1);
    const item = items[startItemIndex]!;
    slots[slotIndex] = {
      id: item.id,
      item,
      kind: mergeSlotKind(items, startItemIndex, endItemIndex),
      startItemIndex,
      endItemIndex,
      startRowIndex: item.rowIndex,
      nextTurnRowIndex: items[endItemIndex + 1]?.rowIndex,
    };
  }
  return slots;
}

export function resolveTimelineMinimapSlotIndexForItemIndex(
  slots: ReadonlyArray<TimelineMinimapSlot>,
  itemIndex: number | null,
): number | null {
  if (itemIndex === null || slots.length === 0) return null;
  let lo = 0;
  let hi = slots.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >>> 1;
    const slot = slots[mid]!;
    if (itemIndex < slot.startItemIndex) {
      hi = mid - 1;
    } else if (itemIndex > slot.endItemIndex) {
      lo = mid + 1;
    } else {
      return mid;
    }
  }
  return itemIndex < slots[0]!.startItemIndex ? 0 : slots.length - 1;
}

function firstMeaningfulLine(text: string | null | undefined): string | null {
  if (!text) return null;
  for (const rawLine of text.split(/\r?\n/u)) {
    const trimmed = rawLine.trim();
    if (trimmed.length > 0) return trimmed;
  }
  return null;
}

function deriveWorkRowAttentionItem(
  row: Extract<MessagesTimelineRow, { kind: "work" | "work-live" }>,
  rowIndex: number,
): TimelineMinimapItem | null {
  const entries = row.kind === "work" ? row.groupedEntries : [row.entry];
  let bestTag: "approval" | "input" | "failed" | null = null;
  let bestText: string | null = null;
  for (const entry of entries) {
    const item = entry.projectedItem?.item;
    if (!item) continue;
    if (item.type === "approval_request") {
      bestTag = "approval";
      bestText = entry.detail ?? entry.label ?? item.title ?? null;
      break;
    }
    if (item.type === "user_input_request" && bestTag !== "input") {
      bestTag = "input";
      bestText = entry.detail ?? entry.label ?? item.title ?? null;
    } else if (item.type === "error" && bestTag === null) {
      bestTag = "failed";
      bestText = entry.detail ?? entry.label ?? item.title ?? null;
    }
  }
  if (bestTag === null) return null;
  return {
    id: row.id,
    rowIndex,
    kind: "attention",
    semanticTag: bestTag,
    userText: bestText,
    assistantText: null,
  };
}

function deriveEventRowMinimapItem(
  row: Extract<MessagesTimelineRow, { kind: "event" }>,
  rowIndex: number,
): TimelineMinimapItem | null {
  const item = row.projectedItem.item;
  if (item.type === "handoff") {
    const failed = item.status === "failed";
    return {
      id: row.id,
      rowIndex,
      kind: failed ? "attention" : "milestone",
      semanticTag: failed ? "failed" : "handoff",
      userText: item.title ?? null,
      assistantText: null,
    };
  }
  if (item.type === "run_interrupt_result") {
    return {
      id: row.id,
      rowIndex,
      kind: "attention",
      semanticTag: "interrupted",
      userText: item.message ?? null,
      assistantText: null,
    };
  }
  if (item.type === "approval_request" || item.type === "user_input_request") {
    return {
      id: row.id,
      rowIndex,
      kind: "attention",
      semanticTag: item.type === "approval_request" ? "approval" : "input",
      userText: item.title ?? null,
      assistantText: null,
    };
  }
  if (item.status === "failed" || item.status === "interrupted") {
    return {
      id: row.id,
      rowIndex,
      kind: "attention",
      semanticTag: item.status === "failed" ? "failed" : "interrupted",
      userText: item.title ?? null,
      assistantText: null,
    };
  }
  return null;
}

export function deriveTimelineMinimapItems(
  rows: ReadonlyArray<MessagesTimelineRow>,
): TimelineMinimapItem[] {
  const items: TimelineMinimapItem[] = [];
  for (let index = 0; index < rows.length; index += 1) {
    const row = rows[index];
    if (!row) continue;
    if (row.kind === "message") {
      if (row.message.role === "user") {
        items.push({
          id: row.id,
          rowIndex: index,
          kind: "user",
          semanticTag: null,
          userText: isAttachmentOnlyBootstrapPrompt(row.message.text) ? "" : row.message.text,
          assistantText: resolveFinalAssistantTextForTurn(rows, index),
        });
      } else if (
        row.message.role === "assistant" &&
        (row.projectedItem?.item.status === "failed" ||
          row.projectedItem?.item.status === "interrupted")
      ) {
        items.push({
          id: row.id,
          rowIndex: index,
          kind: "attention",
          semanticTag: row.projectedItem.item.status === "failed" ? "failed" : "interrupted",
          userText: firstMeaningfulLine(row.message.text),
          assistantText: null,
        });
      }
      continue;
    }
    if (row.kind === "proposed-plan") {
      items.push({
        id: row.id,
        rowIndex: index,
        kind: "milestone",
        semanticTag: "plan",
        userText: firstMeaningfulLine(row.proposedPlan.planMarkdown),
        assistantText: null,
      });
      continue;
    }
    if (row.kind === "context-compaction") {
      items.push({
        id: row.id,
        rowIndex: index,
        kind: row.failed ? "attention" : "milestone",
        semanticTag: row.failed ? "failed" : "compaction",
        userText: row.failed ? (row.failure ?? row.label) : (row.title ?? row.label),
        assistantText: null,
      });
      continue;
    }
    if (row.kind === "event") {
      const eventItem = deriveEventRowMinimapItem(row, index);
      if (eventItem) items.push(eventItem);
      continue;
    }
    if (row.kind === "work" || row.kind === "work-live") {
      const attentionItem = deriveWorkRowAttentionItem(row, index);
      if (attentionItem) items.push(attentionItem);
    }
  }
  return items;
}

function resolveFinalAssistantTextForTurn(
  rows: ReadonlyArray<MessagesTimelineRow>,
  userRowIndex: number,
) {
  let finalAssistantText: string | null = null;
  for (let index = userRowIndex + 1; index < rows.length; index += 1) {
    const row = rows[index];
    if (row?.kind !== "message") {
      continue;
    }
    if (row.message.role === "user") {
      break;
    }
    if (row.message.role === "assistant" && /\S/.test(row.message.text)) {
      finalAssistantText = row.message.text;
    }
  }
  return finalAssistantText;
}

const markdownPreviewParser = unified().use(remarkParse).use(remarkGfm).freeze();

const INLINE_PARENT_TYPES = new Set<Nodes["type"]>([
  "paragraph",
  "heading",
  "tableCell",
  "emphasis",
  "strong",
  "delete",
  "link",
  "linkReference",
]);

function markdownNodeText(node: Nodes): string {
  if (node.type === "html") {
    return node.value
      .replace(/<!--[\s\S]*?(?:-->|$)/g, "")
      .replace(/<\/?([a-z][\w-]*)(?:[^"'<>]|"[^"]*"|'[^']*')*>/gi, (_, tag: string) =>
        /^(?:address|article|aside|blockquote|br|dd|details|div|dl|dt|figcaption|figure|footer|h[1-6]|header|hr|li|main|nav|ol|p|pre|section|summary|table|tbody|td|th|thead|tr|ul)$/i.test(
          tag,
        )
          ? " "
          : "",
      );
  }
  if (node.type === "break") return " ";
  if ("value" in node) return node.value;
  if (node.type === "image" || node.type === "imageReference") return node.alt ?? "";
  if (!("children" in node)) return "";
  const separator = INLINE_PARENT_TYPES.has(node.type) ? "" : " ";
  const text = node.children.map(markdownNodeText).join(separator);
  // A thread autolink's only text is its URL.
  return node.type === "link" && parseThreadLinkHref(text) !== null ? "a thread" : text;
}

/** Markdown as one line of the text it renders, without markup or link targets. */
export function markdownPlainText(markdown: string): string {
  return markdownNodeText(markdownPreviewParser.parse(markdown)).replace(/\s+/g, " ").trim();
}

// The tooltip shows a few lines; bound parsing work for long messages and streaming responses.
function markdownMinimapPreview(markdown: string | null) {
  if (markdown === null) return null;
  const limit = splitsSurrogatePair(markdown, 1_500) ? 1_499 : 1_500;
  const compact = markdownNodeText(markdownPreviewParser.parse(markdown.slice(0, limit)))
    .replace(/\s+/g, " ")
    .trim();
  return compact.length > 0 ? compact : null;
}

export function resolveTimelineMinimapPreview(
  item: TimelineMinimapItem | null,
): TimelineMinimapItem | null {
  return item === null
    ? null
    : {
        ...item,
        // Before markdown parsing, which would reduce a citation link to "Assistant quote".
        userText: markdownMinimapPreview(
          item.userText === null
            ? null
            : assistantCitationsToPlainText(
                replaceComposerContextReferences(item.userText, (reference) => reference.label),
              ),
        ),
        assistantText: markdownMinimapPreview(item.assistantText),
      };
}
