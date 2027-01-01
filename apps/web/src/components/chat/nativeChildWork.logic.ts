import type {
  OrchestrationV2NativeChildStep,
  OrchestrationV2NativeChildWork,
  SubagentVerifiedReceipt,
} from "@coop-code/contracts";
import { COOP_TOOL_CALL_NAME, unwrapCoopGatewayToolCall } from "@coop-code/shared/mcpToolPrewarm";

import type { NativeChildToolFamily } from "./nativeChildWorkMessages";
import {
  classifyNativeChildToolFamily,
  extractToolPaths,
  normalizeToolPathForCount,
  parseToolInputArgs,
} from "./nativeChildWorkPaths.logic";

type NativeChildCallPendingState = "paired" | "waiting" | "interrupted";

export interface NativeChildToolCallEntry {
  readonly stableId: string;
  readonly callKey: string;
  readonly id: string | null;
  readonly name: string;
  readonly family: NativeChildToolFamily;
  readonly inputRaw: string;
  readonly paths: ReadonlyArray<string>;
  readonly displayPath: string | null;
  readonly resultText: string | null;
  readonly resultError: string | null;
  readonly resultTruncated: boolean;
  readonly pendingState: NativeChildCallPendingState;
}

interface NativeChildTimelineThoughtItem {
  readonly kind: "thought";
  readonly key: string;
  readonly stepIndex: number;
  readonly text: string;
  readonly truncated: boolean;
  readonly active: boolean;
}

interface NativeChildTimelineMessageItem {
  readonly kind: "message";
  readonly key: string;
  readonly stepIndex: number;
  readonly text: string;
  readonly truncated: boolean;
}

interface NativeChildTimelineErrorItem {
  readonly kind: "error";
  readonly key: string;
  readonly stepIndex: number;
  readonly text: string;
  readonly truncated: boolean;
}

interface NativeChildTimelineSystemItem {
  readonly kind: "system";
  readonly key: string;
  readonly stepIndex: number;
  readonly text: string;
  readonly truncated: boolean;
}

export interface NativeChildTimelineToolGroupItem {
  readonly kind: "tool-group";
  readonly key: string;
  readonly family: NativeChildToolFamily;
  readonly toolName?: string | undefined;
  readonly uniqueFiles: number;
  readonly calls: ReadonlyArray<NativeChildToolCallEntry>;
}

interface NativeChildTimelineUnattributedOutputItem {
  readonly kind: "unattributed";
  readonly key: string;
  readonly stepIndex: number;
  readonly stepType: string;
  readonly text: string | null;
  readonly error: string | null;
  readonly truncated: boolean;
}

export type NativeChildTimelineItem =
  | NativeChildTimelineThoughtItem
  | NativeChildTimelineMessageItem
  | NativeChildTimelineErrorItem
  | NativeChildTimelineSystemItem
  | NativeChildTimelineToolGroupItem
  | NativeChildTimelineUnattributedOutputItem;

const LONG_OUTPUT_LINE_THRESHOLD = 1_000;
const LONG_OUTPUT_BYTE_THRESHOLD = 64 * 1024;
const PREVIEW_LINE_LIMIT = 200;
const PREVIEW_CHAR_LIMIT = 16 * 1024;

const utf8Encoder = new TextEncoder();

interface LongOutputSlice {
  readonly isLong: boolean;
  readonly totalLines: number;
  readonly previewText: string;
}

export function computeLongOutputSlice(text: string): LongOutputSlice {
  const lines = text.split("\n");
  const totalLines = lines.length;
  const byteLength = utf8Encoder.encode(text).byteLength;
  const isLong = totalLines > LONG_OUTPUT_LINE_THRESHOLD || byteLength > LONG_OUTPUT_BYTE_THRESHOLD;
  if (!isLong) {
    return { isLong: false, totalLines, previewText: text };
  }
  let preview = lines.slice(0, PREVIEW_LINE_LIMIT).join("\n");
  if (preview.length > PREVIEW_CHAR_LIMIT) {
    preview = preview.slice(0, PREVIEW_CHAR_LIMIT);
  }
  return { isLong: true, totalLines, previewText: preview };
}

const IN_PROGRESS_STATUSES = new Set(["RUNNING", "PENDING", "IN_PROGRESS", "WAITING", "STREAMING"]);
const GENERIC_RESULT_TYPES = new Set([
  "GENERIC",
  "TOOL_RESULT",
  "TOOL_OUTPUT",
  "FUNCTION_RESPONSE",
]);

const isInProgressStatus = (status: string | null | undefined) =>
  status != null && IN_PROGRESS_STATUSES.has(status.trim().toUpperCase());

const isThinkingType = (type: string) => {
  const upper = type.trim().toUpperCase();
  return upper === "THINKING" || upper === "THOUGHT";
};

const isCompatibleResultStepType = (
  stepType: string,
  callName: string,
  callFamily: NativeChildToolFamily,
): boolean => {
  const upper = stepType.trim().toUpperCase();
  if (GENERIC_RESULT_TYPES.has(upper)) return true;
  const normalizedStep = upper.toLowerCase().replaceAll("-", "_");
  const normalizedCall = callName.trim().toLowerCase().replaceAll("-", "_");
  if (normalizedStep === normalizedCall) return true;
  return callFamily !== "other" && classifyNativeChildToolFamily(stepType) === callFamily;
};

interface MutableToolCallEntry {
  readonly stableId: string;
  readonly callKey: string;
  readonly id: string | null;
  readonly name: string;
  readonly family: NativeChildToolFamily;
  readonly inputRaw: string;
  readonly paths: ReadonlyArray<string>;
  readonly displayPath: string | null;
  readonly sourceStepStatus: string | null;
  readonly turnId: number;
  resultText: string | null;
  resultError: string | null;
  resultTruncated: boolean;
  pendingState: NativeChildCallPendingState;
  matched: boolean;
}

type RawTimelineNode =
  | { readonly kind: "tool-call"; readonly call: MutableToolCallEntry }
  | {
      readonly kind: "item";
      readonly item: Exclude<NativeChildTimelineItem, NativeChildTimelineToolGroupItem>;
    };

const attachResultToCall = (
  entry: MutableToolCallEntry,
  step: OrchestrationV2NativeChildStep,
): void => {
  const error = step.error?.trim() ? step.error : null;
  const text = step.text !== null && step.text !== error ? step.text : null;
  entry.resultText = text;
  entry.resultError = error;
  entry.resultTruncated = Boolean(step.textTruncated);
  entry.pendingState = "paired";
};

const toPublicCall = (entry: MutableToolCallEntry): NativeChildToolCallEntry => ({
  stableId: entry.stableId,
  callKey: entry.callKey,
  id: entry.id,
  name: entry.name,
  family: entry.family,
  inputRaw: entry.inputRaw,
  paths: entry.paths,
  displayPath: entry.displayPath,
  resultText: entry.resultText,
  resultError: entry.resultError,
  resultTruncated: entry.resultTruncated,
  pendingState: entry.pendingState,
});

const buildToolGroup = (
  conversationId: string,
  calls: ReadonlyArray<MutableToolCallEntry>,
): NativeChildTimelineToolGroupItem => {
  const first = calls[0]!;
  const uniqueNormalized = new Set<string>();
  for (const call of calls) {
    for (const rawPath of call.paths) {
      const normalized = normalizeToolPathForCount(rawPath);
      if (normalized !== "") uniqueNormalized.add(normalized);
    }
  }
  return {
    kind: "tool-group",
    key: `group:${conversationId}:${first.stableId}`,
    family: first.family,
    ...(first.family === "other" ? { toolName: first.name } : {}),
    uniqueFiles: uniqueNormalized.size,
    calls: calls.map(toPublicCall),
  };
};

export function buildNativeChildTimeline(
  child: OrchestrationV2NativeChildWork,
): ReadonlyArray<NativeChildTimelineItem> {
  const steps = child.steps;
  if (steps === null || steps.length === 0) return [];
  const cid = child.conversationId;
  const isChildFinished = child.status === "completed" || child.status === "interrupted";
  const rawNodes: Array<RawTimelineNode> = [];
  let pendingQueue: Array<MutableToolCallEntry> = [];
  let pendingHead = 0;
  const pendingById = new Map<string, MutableToolCallEntry>();
  const closedUnpaired: Array<MutableToolCallEntry> = [];
  let turnId = 0;

  const peekPendingHead = (): MutableToolCallEntry | undefined => {
    while (pendingHead < pendingQueue.length && pendingQueue[pendingHead]!.matched) {
      pendingHead += 1;
    }
    return pendingQueue[pendingHead];
  };

  const takePendingById = (callId: string): MutableToolCallEntry | undefined => {
    const matched = pendingById.get(callId);
    if (matched === undefined || matched.matched) return undefined;
    matched.matched = true;
    pendingById.delete(callId);
    return matched;
  };

  const closePendingTurn = () => {
    for (let i = pendingHead; i < pendingQueue.length; i++) {
      const call = pendingQueue[i]!;
      if (!call.matched) closedUnpaired.push(call);
    }
    pendingQueue = [];
    pendingHead = 0;
    pendingById.clear();
    turnId += 1;
  };

  for (const step of steps) {
    const upperType = step.type.trim().toUpperCase();
    const errorText = step.error?.trim() ? step.error : null;
    const rawThinking = step.thinking?.trim()
      ? step.thinking
      : isThinkingType(step.type) && step.text?.trim()
        ? step.text
        : null;
    const bodyText =
      !isThinkingType(step.type) && step.text?.trim() && step.text !== errorText ? step.text : null;

    if (isThinkingType(step.type)) {
      closePendingTurn();
      if (rawThinking !== null) {
        rawNodes.push({
          kind: "item",
          item: {
            kind: "thought",
            key: `thought:${cid}:${step.index}`,
            stepIndex: step.index,
            text: rawThinking,
            truncated: Boolean(step.thinkingTruncated),
            active: !isChildFinished && isInProgressStatus(step.status),
          },
        });
      }
      if (errorText !== null) {
        rawNodes.push({
          kind: "item",
          item: {
            kind: "error",
            key: `error:${cid}:${step.index}`,
            stepIndex: step.index,
            text: errorText,
            truncated: Boolean(step.textTruncated),
          },
        });
      }
      continue;
    }

    if (upperType === "USER_INPUT" || upperType === "SYSTEM_MESSAGE") {
      closePendingTurn();
      if (errorText !== null) {
        rawNodes.push({
          kind: "item",
          item: {
            kind: "error",
            key: `error:${cid}:${step.index}`,
            stepIndex: step.index,
            text: errorText,
            truncated: Boolean(step.textTruncated),
          },
        });
      } else if (bodyText !== null) {
        rawNodes.push({
          kind: "item",
          item: {
            kind: "system",
            key: `system:${cid}:${step.index}`,
            stepIndex: step.index,
            text: bodyText,
            truncated: Boolean(step.textTruncated),
          },
        });
      }
      continue;
    }

    if (upperType === "PLANNER_RESPONSE" || step.toolCalls.length > 0) {
      if (rawThinking !== null || bodyText !== null) {
        closePendingTurn();
      }
      if (rawThinking !== null) {
        rawNodes.push({
          kind: "item",
          item: {
            kind: "thought",
            key: `thought:${cid}:${step.index}`,
            stepIndex: step.index,
            text: rawThinking,
            truncated: Boolean(step.thinkingTruncated),
            active: !isChildFinished && isInProgressStatus(step.status),
          },
        });
      }
      if (bodyText !== null) {
        rawNodes.push({
          kind: "item",
          item: {
            kind: "message",
            key: `message:${cid}:${step.index}`,
            stepIndex: step.index,
            text: bodyText,
            truncated: Boolean(step.textTruncated),
          },
        });
      }
      if (errorText !== null) {
        rawNodes.push({
          kind: "item",
          item: {
            kind: "error",
            key: `error:${cid}:${step.index}`,
            stepIndex: step.index,
            text: errorText,
            truncated: Boolean(step.textTruncated),
          },
        });
      }
      step.toolCalls.forEach((call, callOrdinal) => {
        const trimmedId = call.id?.trim() ? call.id.trim() : null;
        const stableId = trimmedId ?? `${step.index}:${callOrdinal}`;
        const parsedArgs = parseToolInputArgs(call.input);
        const unwrapped = unwrapCoopGatewayToolCall(call.name, parsedArgs ?? call.input);
        const isUnwrappedCall =
          unwrapped !== null && !unwrapped.isHelp && unwrapped.tool !== COOP_TOOL_CALL_NAME;
        const effectiveName = isUnwrappedCall ? unwrapped.tool : call.name;
        const effectiveParsedArgs = isUnwrappedCall ? (unwrapped.args ?? parsedArgs) : parsedArgs;
        const effectiveInputRaw =
          isUnwrappedCall && unwrapped.args !== undefined
            ? JSON.stringify(unwrapped.args, null, 2)
            : call.input;
        const paths = extractToolPaths(effectiveInputRaw, effectiveParsedArgs);
        const entry: MutableToolCallEntry = {
          stableId,
          callKey: `call:${cid}:${stableId}`,
          id: trimmedId,
          name: effectiveName,
          family: classifyNativeChildToolFamily(effectiveName),
          inputRaw: effectiveInputRaw,
          paths,
          displayPath: paths[0] ?? null,
          sourceStepStatus: step.status,
          turnId,
          resultText: null,
          resultError: null,
          resultTruncated: false,
          pendingState: "interrupted",
          matched: false,
        };
        rawNodes.push({ kind: "tool-call", call: entry });
        pendingQueue.push(entry);
        if (trimmedId !== null && !pendingById.has(trimmedId)) {
          pendingById.set(trimmedId, entry);
        }
      });
      continue;
    }

    const explicitCallId = step.toolCallId?.trim() ? step.toolCallId.trim() : null;
    if (upperType === "ERROR_MESSAGE") {
      const matched = explicitCallId !== null ? takePendingById(explicitCallId) : undefined;
      if (matched !== undefined) {
        attachResultToCall(matched, step);
      } else {
        closePendingTurn();
        const text = errorText ?? bodyText;
        if (text !== null) {
          rawNodes.push({
            kind: "item",
            item: {
              kind: "error",
              key: `error:${cid}:${step.index}`,
              stepIndex: step.index,
              text,
              truncated: Boolean(step.textTruncated),
            },
          });
        }
      }
      continue;
    }

    if (explicitCallId !== null) {
      const matched = takePendingById(explicitCallId);
      if (matched !== undefined) {
        attachResultToCall(matched, step);
        continue;
      }
      rawNodes.push({
        kind: "item",
        item: {
          kind: "unattributed",
          key: `unattributed:${cid}:${step.index}`,
          stepIndex: step.index,
          stepType: step.type,
          text: bodyText,
          error: errorText,
          truncated: Boolean(step.textTruncated),
        },
      });
      continue;
    }

    const head = peekPendingHead();
    if (head !== undefined && isCompatibleResultStepType(step.type, head.name, head.family)) {
      head.matched = true;
      pendingHead += 1;
      if (head.id !== null && pendingById.get(head.id) === head) {
        pendingById.delete(head.id);
      }
      attachResultToCall(head, step);
      continue;
    }

    rawNodes.push({
      kind: "item",
      item: {
        kind: "unattributed",
        key: `unattributed:${cid}:${step.index}`,
        stepIndex: step.index,
        stepType: step.type,
        text: bodyText,
        error: errorText,
        truncated: Boolean(step.textTruncated),
      },
    });
  }

  for (const call of closedUnpaired) {
    call.pendingState = "interrupted";
  }
  for (let i = pendingHead; i < pendingQueue.length; i++) {
    const call = pendingQueue[i]!;
    if (call.matched) continue;
    call.pendingState =
      !isChildFinished && (child.status === "running" || isInProgressStatus(call.sourceStepStatus))
        ? "waiting"
        : "interrupted";
  }

  const timeline: Array<NativeChildTimelineItem> = [];
  let activeCalls: Array<MutableToolCallEntry> = [];
  const flushGroup = () => {
    if (activeCalls.length > 0) {
      timeline.push(buildToolGroup(cid, activeCalls));
      activeCalls = [];
    }
  };

  for (const node of rawNodes) {
    if (node.kind === "item") {
      flushGroup();
      timeline.push(node.item);
      continue;
    }
    const prev = activeCalls[0];
    const canMerge =
      prev !== undefined &&
      prev.turnId === node.call.turnId &&
      prev.family === node.call.family &&
      (node.call.family !== "other" || prev.name === node.call.name);
    if (!canMerge) flushGroup();
    activeCalls.push(node.call);
  }
  flushGroup();
  return timeline;
}

export type SubagentReceiptBadgeItem =
  | {
      readonly key: "files";
      readonly tone: "neutral";
      readonly count: number;
      readonly insertions: number;
      readonly deletions: number;
    }
  | {
      readonly key: "scope";
      readonly tone: "success" | "danger";
      readonly status: "clean" | "violation";
      readonly violationCount: number;
    }
  | {
      readonly key: "verify";
      readonly tone: "success" | "danger";
      readonly status: "passed" | "failed";
      readonly exitCode: number;
    }
  | {
      readonly key: "diet";
      readonly tone: "neutral";
      readonly tokensSaved: number;
    };

export function buildSubagentReceiptBadges(
  receipt: SubagentVerifiedReceipt | undefined,
): ReadonlyArray<SubagentReceiptBadgeItem> {
  if (!receipt) return [];
  const badges: Array<SubagentReceiptBadgeItem> = [
    {
      key: "files",
      tone: "neutral",
      count: receipt.changedFileCount,
      insertions: receipt.insertions,
      deletions: receipt.deletions,
    },
  ];
  if (receipt.scopeStatus === "clean") {
    badges.push({ key: "scope", tone: "success", status: "clean", violationCount: 0 });
  } else if (receipt.scopeStatus === "violation") {
    badges.push({
      key: "scope",
      tone: "danger",
      status: "violation",
      violationCount: receipt.outOfScopeFiles.length,
    });
  }
  if (receipt.verifyStatus === "passed") {
    badges.push({ key: "verify", tone: "success", status: "passed", exitCode: 0 });
  } else if (receipt.verifyStatus === "failed") {
    badges.push({
      key: "verify",
      tone: "danger",
      status: "failed",
      exitCode: receipt.verifyExitCode ?? 1,
    });
  }
  if (receipt.foldedEstimatedTokensSaved > 0) {
    badges.push({
      key: "diet",
      tone: "neutral",
      tokensSaved: receipt.foldedEstimatedTokensSaved,
    });
  }
  return badges;
}
