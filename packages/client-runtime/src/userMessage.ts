import {
  type ChatAttachment,
  type ChatFileAttachment,
  type GuestMessageAttribution,
  type OrchestrationMessageContext,
  type OrchestrationV2Actor,
  type OrchestrationV2CreationSource,
  type OrchestrationV2IdleCompaction,
  type OrchestrationV2UserMessageInputIntent,
  type OrchestrationV2TurnItem,
  ScheduledTaskId,
} from "@coop-code/contracts";
import {
  composerContextProviderTextForDisplay,
  isAttachmentOnlyBootstrapPrompt,
  replaceComposerContextReferences,
} from "@coop-code/shared/composerContextReferences";
import { filePreviewKind } from "@coop-code/shared/filePreview";
import { imageMimeType } from "@coop-code/shared/image";
import { videoMimeType } from "@coop-code/shared/video";
import { msg } from "gt-i18n";

/** The working row while Co-op Code's own compaction runs. */
export const IDLE_COMPACTING_LABELS = {
  beforeCacheExpires: msg("Compacting before the cache expires…"),
  onReturn: msg("Compacting…"),
} satisfies Record<OrchestrationV2IdleCompaction, string>;

/** Leads the finished compaction's token counts, in place of "Context compacted". */
export const IDLE_COMPACTION_TITLES = {
  beforeCacheExpires: msg("Auto-compacted before cache expiry"),
  onReturn: msg("Context compacted before sending"),
} satisfies Record<OrchestrationV2IdleCompaction, string>;

const LEGACY_AUTOMATION_PREFIX = /^\[Triggered by schedule task: [^\r\n]+\]\r?\n\r?\n/;
const LEGACY_AUTOMATION_MESSAGE_ID = /^scheduled-task-message:(.+):\d+:(?:scheduled|manual)$/;

const ANSWER_PREFIX = "async-answer:";

export function asyncAnswerRequestId(id: string | undefined): string | undefined {
  if (!id?.startsWith(ANSWER_PREFIX)) return undefined;
  const requestId = id.slice(ANSWER_PREFIX.length);
  return requestId && requestId.trim() === requestId && !/[\r\n]/.test(requestId)
    ? requestId
    : undefined;
}

export interface AsyncAnswer {
  readonly text: string;
  readonly questions: readonly string[];
}

type QuestionItem = Extract<OrchestrationV2TurnItem, { type: "user_input_request" }>;

// Keep the stored prompt intact for the provider and find. A restored question can
// disambiguate multiline values only if it reproduces the exact dispatched prompt.
export function resolveAsyncAnswer(
  id: string | undefined,
  prompt: string,
  item?: QuestionItem,
): AsyncAnswer | undefined {
  const requestId = asyncAnswerRequestId(id);
  if (!requestId) return undefined;
  const payload = item?.questionAnswer;
  if (item?.requestId === requestId && payload?.requestId === requestId) {
    const questions = item.questions.length
      ? item.questions
      : Object.entries(payload.questionTextById ?? {}).map(([id, question]) => ({ id, question }));
    const parts = questions.flatMap(({ id, question }) => {
      const raw = payload.answers[id];
      const text =
        typeof raw === "string"
          ? raw.trim()
          : Array.isArray(raw) && raw.every((value) => typeof value === "string")
            ? raw.join(", ")
            : "";
      const files = Object.hasOwn(payload.attachmentsByQuestionId, id)
        ? payload.attachmentsByQuestionId[id]
        : undefined;
      const value = text || files?.map((file) => file.name).join(", ");
      return value ? [{ question, text, value }] : [];
    });
    if (
      parts.length &&
      parts.map(({ question, value }) => `${question}\n${value}`).join("\n\n") === prompt
    ) {
      return {
        text: parts
          .map(({ text }) => composerContextProviderTextForDisplay(text))
          .filter(Boolean)
          .join("\n\n"),
        questions: parts.map(({ question }) => question),
      };
    }
  }
  // Partial projections may contain just the original two-line message. Never
  // discard lines from an ambiguous prompt while waiting for the question.
  const lines = prompt.split(/\r?\n/, 3);
  if (lines.length === 2 && lines[0]?.trim() && lines[1]?.trim()) {
    return { text: composerContextProviderTextForDisplay(lines[1]), questions: [lines[0]] };
  }
  return { text: prompt, questions: [] };
}

export function resolveUserMessageFileCards(message: {
  readonly text: string;
  readonly attachments: ReadonlyArray<ChatAttachment>;
  readonly context?: OrchestrationMessageContext | undefined;
}): ReadonlyArray<ChatFileAttachment> | null {
  const files = message.attachments.filter(
    (attachment): attachment is ChatFileAttachment =>
      attachment.type === "file" &&
      imageMimeType(attachment) === null &&
      videoMimeType(attachment) === null &&
      filePreviewKind(attachment) !== "audio",
  );
  if (files.length === 0 || files.length !== message.attachments.length) return null;
  const fileIds = new Set(files.map((file) => file.id));
  const remaining = replaceComposerContextReferences(message.text, (reference) => {
    const record = message.context?.records.find((item) => item.contextId === reference.contextId);
    return reference.kind === "file" &&
      record?.kind === "file" &&
      "attachmentId" in record &&
      fileIds.has(record.attachmentId)
      ? ""
      : reference.label || reference.kind;
  });
  return remaining.trim() === "" ? files : null;
}

export function resolveUserMessagePresentation(message: {
  readonly id?: string;
  readonly asyncAnswer?: AsyncAnswer;
  readonly role: string;
  readonly text: string;
  readonly createdBy?: OrchestrationV2Actor;
  readonly creationSource?: OrchestrationV2CreationSource;
  readonly scheduledTaskId?: ScheduledTaskId | undefined;
  readonly context?: { readonly guest?: GuestMessageAttribution | undefined } | undefined;
}): {
  readonly text: string;
  readonly attribution: "automation" | "agent" | "coop" | "guest" | null;
  readonly scheduledTaskId: ScheduledTaskId | undefined;
  /** Set when `attribution` is "guest". */
  readonly guestName?: string;
  readonly asyncAnswer?: AsyncAnswer;
} {
  if (message.role !== "user") {
    return { text: message.text, attribution: null, scheduledTaskId: undefined };
  }
  // The stored text names the guest for the agent; people see the guest's own words.
  const guest = message.context?.guest;
  if (guest !== undefined) {
    return {
      text: guest.text,
      attribution: "guest",
      scheduledTaskId: undefined,
      guestName: guest.name,
    };
  }
  if (message.scheduledTaskId !== undefined) {
    return {
      text: message.text,
      attribution: "automation",
      scheduledTaskId: message.scheduledTaskId,
    };
  }
  if (message.createdBy !== "agent") {
    const answer = message.asyncAnswer ?? resolveAsyncAnswer(message.id, message.text);
    if (answer) {
      return {
        text: answer.text,
        asyncAnswer: answer,
        attribution: null,
        scheduledTaskId: undefined,
      };
    }
  }
  const legacyPrefix = LEGACY_AUTOMATION_PREFIX.exec(message.text);
  const legacyTaskId = legacyPrefix
    ? LEGACY_AUTOMATION_MESSAGE_ID.exec(message.id ?? "")?.[1]
    : undefined;
  if (legacyPrefix !== null && (legacyTaskId !== undefined || message.createdBy === "agent")) {
    return {
      text: message.text.slice(legacyPrefix[0].length),
      attribution: "automation",
      scheduledTaskId: legacyTaskId === undefined ? undefined : ScheduledTaskId.make(legacyTaskId),
    };
  }
  return {
    // The agent needs words to start a turn; people sent only the attachments.
    text: isAttachmentOnlyBootstrapPrompt(message.text) ? "" : message.text,
    attribution:
      message.createdBy !== "agent" ? null : message.creationSource === "server" ? "coop" : "agent",
    scheduledTaskId: undefined,
  };
}

type GroupableUserMessage = Parameters<typeof resolveUserMessagePresentation>[0] & {
  readonly inputIntent?: OrchestrationV2UserMessageInputIntent;
};

export function resolveUserMessageGrouping(
  message: GroupableUserMessage | undefined,
  previous: GroupableUserMessage | undefined,
  next: GroupableUserMessage | undefined,
) {
  const isOwnMessage = (value: GroupableUserMessage | undefined) =>
    value?.role === "user" && resolveUserMessagePresentation(value).attribution === null;
  const isSteer = (value: GroupableUserMessage | undefined) =>
    value?.inputIntent === "steer" || value?.inputIntent === "promoted_queued_to_steer";
  const groupedWithPrevious = isOwnMessage(message) && isOwnMessage(previous);
  return {
    groupedWithPrevious,
    groupedWithNext: isOwnMessage(message) && isOwnMessage(next),
    continuesSteer: groupedWithPrevious && isSteer(message) && isSteer(previous),
  };
}
