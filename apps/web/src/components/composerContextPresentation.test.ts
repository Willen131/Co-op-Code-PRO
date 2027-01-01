import { ThreadId, type PreviewAnnotationPayload } from "@coop-code/contracts";
import { describe, expect, it, vi } from "vite-plus/test";

import { buildMessageContext, previewAnnotationContextId } from "~/lib/composerContextRecords";
import { composerContextRecordsFromDraft } from "./composerContextPresentation";

describe("composerContextRecordsFromDraft", () => {
  it("resolves each wire reference to its own backing draft even when producer ids collide", () => {
    const id = "same.id:1";
    const terminal = {
      id,
      threadId: ThreadId.make("t1"),
      terminalId: "default",
      terminalLabel: "Terminal",
      lineStart: 1,
      lineEnd: 1,
      text: "output",
      createdAt: "2026-01-01T00:00:00.000Z",
    };
    const image = {
      type: "image" as const,
      id,
      name: "shot.png",
      mimeType: "image/png",
      sizeBytes: 1,
      file: new File(["x"], "shot.png"),
      previewUrl: "blob:shot",
    };
    const file = {
      type: "file" as const,
      id,
      name: "file.txt",
      mimeType: "text/plain",
      sizeBytes: 1,
      file: null,
    };
    const draftRecords = composerContextRecordsFromDraft({
      terminalContexts: [terminal],
      images: [image],
      files: [file],
    });
    const message = buildMessageContext({
      terminalContexts: [terminal],
      reviewComments: [],
      previewAnnotations: [],
      attachments: [
        { attachment: image, attachmentId: "uploaded-image" },
        { attachment: file, attachmentId: "uploaded-file" },
      ],
    })!;
    expect(draftRecords.size).toBe(3);
    for (const record of message.records) {
      expect(draftRecords.get(record.contextId)?.kind).toBe(record.kind);
    }
  });

  it("wires per-annotation diagnostics toggle handlers into draft records", () => {
    const annotation: PreviewAnnotationPayload = {
      id: "ann-diag-1",
      pageUrl: "http://localhost:3000",
      pageTitle: "App",
      comment: "Check error",
      includeDiagnostics: true,
      elements: [],
      regions: [],
      strokes: [],
      styleChanges: [],
      screenshot: null,
      createdAt: "2026-12-29T00:00:00.000Z",
    };
    const onToggle = vi.fn();
    const draftRecords = composerContextRecordsFromDraft({
      terminalContexts: [],
      previewAnnotations: [annotation],
      onTogglePreviewAnnotationDiagnostics: onToggle,
    });
    const entry = draftRecords.get(previewAnnotationContextId(annotation.id));
    expect(entry?.kind).toBe("preview-annotation");
    if (entry?.kind === "preview-annotation") {
      entry.onToggleDiagnostics?.(false);
    }
    expect(onToggle).toHaveBeenCalledWith("ann-diag-1", false);
  });
});
