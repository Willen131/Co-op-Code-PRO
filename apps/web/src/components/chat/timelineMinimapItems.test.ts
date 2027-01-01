import { describe, expect, it } from "vite-plus/test";
import { EnvironmentId, MessageId, ThreadId } from "@coop-code/contracts";
import { serializeAssistantCitation } from "@coop-code/shared/assistantCitations";
import {
  ATTACHMENT_ONLY_BOOTSTRAP_PROMPT,
  formatComposerContextReference,
  toComposerContextId,
} from "@coop-code/shared/composerContextReferences";

import {
  bucketTimelineMinimapItems,
  deriveTimelineMinimapItems,
  resolveTimelineMinimapPreview,
  TIMELINE_MINIMAP_MAX_SLOTS,
} from "./timelineMinimapItems";

describe("deriveTimelineMinimapItems", () => {
  it.each(["", "Ultrathink:\n"])(
    "omits bootstrap text from the minimap label and tooltip (%j)",
    (prefix) => {
      const at = "2026-10-01T00:00:00Z";
      const items = deriveTimelineMinimapItems([
        {
          kind: "message",
          id: "image-only",
          createdAt: at,
          showAssistantMeta: false,
          showAssistantCopyButton: false,
          assistantCopyStreaming: false,
          message: {
            id: MessageId.make("image-only"),
            role: "user",
            text: prefix + ATTACHMENT_ONLY_BOOTSTRAP_PROMPT,
            runId: null,
            streaming: false,
            createdAt: at,
            updatedAt: at,
          },
        },
      ]);
      expect(items).toEqual([
        {
          id: "image-only",
          rowIndex: 0,
          userText: "",
          assistantText: null,
          kind: "user",
          semanticTag: null,
        },
      ]);
      expect(resolveTimelineMinimapPreview(items[0]!)?.userText).toBeNull();
    },
  );
});

describe("resolveTimelineMinimapPreview", () => {
  it("previews a thread autolink as prose, not its URL", () => {
    const preview = resolveTimelineMinimapPreview({
      id: "turn-1",
      rowIndex: 0,
      userText: null,
      assistantText:
        "Started <coop-thread://v2/env-1/thread-1> and [Fix CI](coop-thread://v2/env-1/t2).",
    });
    expect(preview?.assistantText).toBe("Started a thread and Fix CI.");
  });

  it("previews a quote, a context chip and a file link in the user's message as their text", () => {
    const quote = serializeAssistantCitation({
      version: 1,
      environmentId: EnvironmentId.make("env-1"),
      threadId: ThreadId.make("thread-1"),
      messageId: MessageId.make("assistant-1"),
      text: "The cache misses on a cold start.",
      start: 0,
      end: 33,
      prefix: "",
      suffix: "",
    });
    const file = formatComposerContextReference({
      kind: "file",
      contextId: toComposerContextId("readme"),
      label: "README.md",
    });
    const preview = resolveTimelineMinimapPreview({
      id: "turn-1",
      rowIndex: 0,
      userText: `${quote}\nWhere do ${file} and [math.ts](src/math.ts) cover this?`,
      assistantText: null,
    });
    expect(preview?.userText).toBe(
      "The cache misses on a cold start. Where do README.md and math.ts cover this?",
    );
  });
});

describe("bucketTimelineMinimapItems", () => {
  it("preserves 1:1 slots up to the 80-slot threshold and caps larger threads at 80 buckets", () => {
    const small = Array.from({ length: 12 }, (_, i) => ({
      id: `turn-${i}`,
      rowIndex: i * 2,
      userText: `Q${i}`,
      assistantText: `A${i}`,
    }));
    const smallSlots = bucketTimelineMinimapItems(small);
    expect(smallSlots).toHaveLength(12);
    expect(smallSlots[0]?.nextTurnRowIndex).toBe(2);
    expect(smallSlots[11]?.nextTurnRowIndex).toBeUndefined();

    const large = Array.from({ length: 240 }, (_, i) => ({
      id: `turn-${i}`,
      rowIndex: i * 3,
      userText: `Q${i}`,
      assistantText: `A${i}`,
    }));
    const largeSlots = bucketTimelineMinimapItems(large);
    expect(largeSlots).toHaveLength(TIMELINE_MINIMAP_MAX_SLOTS);
    expect(largeSlots[0]?.startItemIndex).toBe(0);
    expect(largeSlots[0]?.endItemIndex).toBe(2);
    expect(largeSlots[0]?.startRowIndex).toBe(0);
    expect(largeSlots[0]?.nextTurnRowIndex).toBe(9);
    expect(largeSlots.at(-1)?.endItemIndex).toBe(239);
    expect(largeSlots.at(-1)?.nextTurnRowIndex).toBeUndefined();
  });
});
