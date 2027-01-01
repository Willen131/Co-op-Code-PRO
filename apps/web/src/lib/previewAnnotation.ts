import type { PreviewAnnotationPayload } from "@coop-code/contracts";

import { dataUrlToFile } from "./imageCompression";

export type PreviewAnnotationCapture =
  | { readonly status: "captured"; readonly file: File }
  | { readonly status: "none" }
  | { readonly status: "failed" };

const PNG_DATA_URL_PREFIX = "data:image/png;base64,";

/** Decode Electron's PNG crop locally; fetching a data URL violates desktop connect-src. */
export function capturePreviewAnnotationScreenshot(
  annotation: PreviewAnnotationPayload,
): PreviewAnnotationCapture {
  if (!annotation.screenshot) return { status: "none" };
  try {
    const { dataUrl } = annotation.screenshot;
    if (!dataUrl.startsWith(PNG_DATA_URL_PREFIX)) {
      return { status: "failed" };
    }
    const file = dataUrlToFile(dataUrl, `preview-annotation-${annotation.id}.png`, "image/png");
    return file.size > 0 ? { status: "captured", file } : { status: "failed" };
  } catch {
    return { status: "failed" };
  }
}

/** Combine an annotation's text comment with a voice-dictated note without duplicating identical text. */
export function mergePreviewAnnotationComment(baseComment: string, voiceComment: string): string {
  const base = baseComment.trim();
  const voice = voiceComment.trim();
  if (!voice) return baseComment;
  if (!base) return voice;
  if (base === voice || base.includes(voice)) return base;
  if (voice.includes(base)) return voice;
  return `${base}\n${voice}`;
}

export interface PreparePreviewAnnotationOptions {
  readonly includeDiagnostics?: boolean | undefined;
  readonly voiceComment?: string | undefined;
}

/** Apply voice-fused notes and diagnostic mode to a picked preview annotation while respecting optionalKey schemas. */
export function preparePreviewAnnotation(
  annotation: PreviewAnnotationPayload,
  options?: PreparePreviewAnnotationOptions,
): PreviewAnnotationPayload {
  const mergedComment =
    options?.voiceComment !== undefined
      ? mergePreviewAnnotationComment(annotation.comment, options.voiceComment)
      : annotation.comment;
  const shouldIncludeDiagnostics =
    annotation.includeDiagnostics === true || options?.includeDiagnostics === true;

  if (
    mergedComment === annotation.comment &&
    shouldIncludeDiagnostics === (annotation.includeDiagnostics === true)
  ) {
    return annotation;
  }

  return {
    ...annotation,
    comment: mergedComment,
    ...(shouldIncludeDiagnostics ? { includeDiagnostics: true } : {}),
  };
}

/** Toggle diagnostics on an existing draft annotation without emitting an explicit `undefined` key. */
export function togglePreviewAnnotationDiagnostics(
  annotation: PreviewAnnotationPayload,
  includeDiagnostics: boolean,
): PreviewAnnotationPayload {
  if (includeDiagnostics) {
    return annotation.includeDiagnostics === true
      ? annotation
      : { ...annotation, includeDiagnostics: true };
  }
  if (annotation.includeDiagnostics === undefined) return annotation;
  const { includeDiagnostics: _omitted, ...rest } = annotation;
  return rest;
}
