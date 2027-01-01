import { type ChatFileAttachment, type ChatImageAttachment } from "../../types";
import type { ComposerContextRecord, KnownComposerContextRecord } from "@coop-code/contracts";
import { msg } from "gt-react";
import { m, type MessageResolver } from "~/i18n/messages";
import { asKnownContextRecord } from "~/lib/composerContextRecords";

export function userMessageFileLabel(
  file: Pick<ChatFileAttachment, "name" | "source">,
  resolve: MessageResolver = m,
) {
  return file.source?._tag === "pasted-text" ? resolve(msg("Pasted text")) : file.name;
}

export function resolvePreviewAnnotationImage(input: {
  record: Extract<KnownComposerContextRecord, { kind: "preview-annotation" }>;
  recordsById: ReadonlyMap<string, ComposerContextRecord>;
  userImages: ReadonlyArray<ChatImageAttachment>;
  previewImages: ReadonlyArray<ChatImageAttachment>;
  annotationRecordIds: ReadonlyArray<string>;
}): ChatImageAttachment | null {
  const screenshotRecord = input.record.screenshotContextId
    ? asKnownContextRecord(input.recordsById.get(input.record.screenshotContextId))
    : undefined;
  return (
    (screenshotRecord?.kind === "image"
      ? input.userImages.find((image) => image.id === screenshotRecord.attachmentId)
      : undefined) ??
    input.previewImages.find(
      (image) => image.name === `preview-annotation-${input.record.annotationId}.png`,
    ) ??
    input.previewImages[input.annotationRecordIds.indexOf(input.record.contextId)] ??
    null
  );
}

const SKILLS_ACTIVATION_RE = /^activate\s+and\s+follow\s+these\s+skills\s*:/i;
const EXPLICIT_TASK_HEADER_RE =
  /^(?:#{1,6}\s+)?(?:(?:user|current)\s+)?(?:task|任务(?:目标|内容|要求)?)\s*[:：]?\s*$/i;
const EXPLICIT_TASK_INLINE_RE =
  /^(?:#{1,6}\s+)?(?:(?:user|current)\s+)?(?:task|任务(?:目标|内容|要求)?)\s*[:：]\s*(.+)$/i;
const PREAMBLE_HEADER_RE =
  /^(?:role|persona|instructions?|system(?:\s+instructions?)?|preset(?:\s+instructions?)?|guidelines?|rules?|constraints?|角色(?:设定|定位)?|预设(?:指令|角色|提示)?|指令|系统指令|工作规范|约束)\s*(?:[:：]|$)/i;
const ROLE_OPENING_RE =
  /^(?:you\s+are\b|act\s+as\b|as\s+(?:a|an|the)\s+[^.!?\n]{1,60}(?:,|，|\s+you\b)|你是|你是一位|你是一名|作为一名|作为一位|请你扮演|扮演)/i;
const DECORATIVE_LINE_RE = /^[-*_=\s]{3,}$/;

function cleanSummaryLine(line: string): string {
  return line
    .trim()
    .replace(/^(?:>\s+)+/, "")
    .replace(/^#{1,6}\s+/, "")
    .replace(/^(?:[-*+]\s+(?:\[[ xX]\]\s+)?|\d+[.)]\s+)/, "")
    .replace(/\s+/g, " ")
    .trim();
}

function firstMeaningfulLineInLines(lines: ReadonlyArray<string>, startIndex = 0): string | null {
  for (let i = startIndex; i < lines.length; i++) {
    const trimmed = lines[i]!.trim();
    if (!trimmed || DECORATIVE_LINE_RE.test(trimmed)) continue;
    const cleaned = cleanSummaryLine(trimmed);
    if (cleaned) return cleaned;
  }
  return null;
}

function firstMeaningfulLine(paragraphs: ReadonlyArray<string>): string | null {
  for (const paragraph of paragraphs) {
    const match = firstMeaningfulLineInLines(paragraph.split("\n"));
    if (match) return match;
  }
  return null;
}

function extractExplicitTaskLine(paragraphs: ReadonlyArray<string>): string | null {
  const lines = paragraphs.flatMap((paragraph) => paragraph.split("\n"));
  for (let i = 0; i < lines.length; i++) {
    const trimmed = lines[i]!.trim();
    if (!trimmed) continue;
    const inlineMatch = EXPLICIT_TASK_INLINE_RE.exec(trimmed);
    if (inlineMatch?.[1]) {
      const cleaned = cleanSummaryLine(inlineMatch[1]);
      if (cleaned) return cleaned;
    }
    if (EXPLICIT_TASK_HEADER_RE.test(trimmed)) {
      const next = firstMeaningfulLineInLines(lines, i + 1);
      if (next) return next;
    }
  }
  return null;
}

function isPreambleParagraph(paragraph: string): boolean {
  const firstLine = paragraph
    .split("\n")
    .map((line) => line.trim())
    .find((line) => line.length > 0 && !DECORATIVE_LINE_RE.test(line));
  if (!firstLine) return false;
  if (SKILLS_ACTIVATION_RE.test(firstLine)) return true;
  const headingStripped = firstLine.replace(/^#{1,6}\s+/, "").trim();
  return PREAMBLE_HEADER_RE.test(headingStripped) || ROLE_OPENING_RE.test(headingStripped);
}

/**
 * Extracts a single-line collapsed preview for folded agent/preset bubbles, prioritizing
 * the actual user task body over preset role preambles and skill activation lines.
 */
export function extractFoldedMessageSummary(text: string): string {
  const normalized = text.replace(/\r\n/g, "\n").trim();
  if (!normalized) return "";
  const paragraphs = normalized
    .split(/\n\s*\n/)
    .map((paragraph) => paragraph.trim())
    .filter((paragraph) => paragraph.length > 0);

  let candidates = paragraphs;
  const lastSkillsIndex = paragraphs.findLastIndex((paragraph) =>
    paragraph.split("\n").some((line) => SKILLS_ACTIVATION_RE.test(line.trim())),
  );
  if (lastSkillsIndex >= 0 && lastSkillsIndex < paragraphs.length - 1) {
    candidates = paragraphs.slice(lastSkillsIndex + 1);
  }

  const explicitTask = extractExplicitTaskLine(candidates);
  if (explicitTask) return explicitTask;

  if (candidates.length > 1) {
    let startIndex = 0;
    while (startIndex < candidates.length - 1 && isPreambleParagraph(candidates[startIndex]!)) {
      startIndex += 1;
    }
    if (startIndex > 0) {
      candidates = candidates.slice(startIndex);
    }
  }

  return (
    firstMeaningfulLine(candidates) ??
    firstMeaningfulLine(paragraphs) ??
    normalized
      .split("\n")
      .find((line) => line.trim().length > 0)
      ?.trim() ??
    ""
  );
}
