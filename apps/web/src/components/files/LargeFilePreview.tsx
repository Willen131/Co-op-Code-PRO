import type { ScopedThreadRef } from "@coop-code/contracts";
import { DEFAULT_TOKENIZE_MAX_LENGTH } from "@pierre/diffs";
import type { FileOptions } from "@pierre/diffs/react";
import { msg } from "gt-react";
import { lazy, Suspense, useEffect, useImperativeHandle, useState, type RefObject } from "react";

import { m } from "~/i18n/messages";

import { FileMarkdownPreview } from "./FileMarkdownPreview";
import { FileSurfaceLoading } from "./fileSurfaceChrome";
import SourceFilePreview from "./ReadOnlySourcePreview";

const LargeTextViewer = lazy(() => import("./LargeTextViewer"));

/** Rendered Markdown and highlighted source hold the whole file on the main thread; larger files use the worker-backed plain viewer. */
const FULL_TEXT_MAX_BYTES = 64 * 1024 * 1024;
/** Browsers stop laying out an element near 33.5M px; taller files stay in the scaled plain viewer. */
const RENDERED_MAX_LINES = 1_200_000;
// Pierre keeps every token of a highlighted file in memory: a 320k-line log took about 280 MB.
export const HIGHLIGHT_MAX_LINES = DEFAULT_TOKENIZE_MAX_LENGTH;

export function countLineBreaks(text: string, prevCr = false): number {
  let lines = 0;
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code === 13 || (code === 10 && !prevCr)) lines += 1;
    prevCr = code === 13;
  }
  return lines;
}

/** Estimates the whole file's lines from the preview, so highlighting is decided once. */
export function estimatedLines(preview: string, sizeBytes: number): number {
  const lines = 1 + countLineBreaks(preview);
  return (lines / Math.max(1, new TextEncoder().encode(preview).length)) * sizeBytes;
}

export function shouldHighlightLargeFile(preview: string, sizeBytes: number): boolean {
  return estimatedLines(preview, sizeBytes) <= HIGHLIGHT_MAX_LINES;
}

type FullFileState = { readonly text: string; readonly done: boolean } | "too-large" | "failed";

function useDownloadedFullText(src: string, preview: string): FullFileState {
  const [state, setState] = useState<{ readonly src: string; readonly value: FullFileState }>(
    () => ({ src, value: { text: preview, done: false } }),
  );

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- fetches the full file text for src with abort cleanup on source change or unmount
  useEffect(() => {
    const controller = new AbortController();
    void (async () => {
      try {
        const response = await fetch(src, { cache: "no-store", signal: controller.signal });
        if (!response.ok) {
          if (!controller.signal.aborted) setState({ src, value: "failed" });
          return;
        }
        const text = await response.text();
        if (controller.signal.aborted) return;
        const lines = 1 + countLineBreaks(text);
        if (text.length > FULL_TEXT_MAX_BYTES || lines > RENDERED_MAX_LINES) {
          setState({ src, value: "too-large" });
          return;
        }
        setState({ src, value: { text, done: true } });
      } catch {
        if (!controller.signal.aborted) setState({ src, value: "failed" });
      }
    })();
    return () => {
      controller.abort();
    };
  }, [src]);

  return state.src === src ? state.value : { text: preview, done: false };
}

/**
 * A file past the 1 MB read, shown like any other file once its full text arrives. Tables, and
 * files too large to hold or lay out, use the worker-backed plain viewer.
 */
export default function LargeFilePreview(props: {
  readonly src: string;
  readonly name: string;
  /** The first megabyte already read. */
  readonly preview: string;
  readonly sizeBytes: number;
  readonly delimiter: "," | "\t" | null;
  /** Renders the file as Markdown resolving links against this workspace; null shows source. */
  readonly markdownCwd: string | null;
  readonly threadRef: ScopedThreadRef;
  readonly workspaceMutationId: string | null;
  readonly copyContents: RefObject<(() => Promise<string>) | null>;
  readonly onRetry: () => void;
  readonly onPostRender?:
    | ((complete: boolean) => FileOptions<unknown, undefined>["onPostRender"])
    | undefined;
  readonly revealLine: number | null;
  readonly revealRequestId: number;
  readonly wordWrap: boolean;
}) {
  const plain = props.delimiter !== null || props.sizeBytes > FULL_TEXT_MAX_BYTES;
  return plain ? <PlainViewer {...props} /> : <FullTextPreview {...props} />;
}

function FullTextPreview(props: Parameters<typeof LargeFilePreview>[0]) {
  const file = useDownloadedFullText(props.src, props.preview);
  // Deciding from the full text would highlight the preview, then drop it once the file arrives.
  const highlight = shouldHighlightLargeFile(props.preview, props.sizeBytes);
  if (file === "too-large" || file === "failed") return <PlainViewer {...props} />;
  return (
    <>
      <CopyText copyContents={props.copyContents} text={file.done ? file.text : null} />
      {props.markdownCwd !== null ? (
        <FileMarkdownPreview
          cwd={props.markdownCwd}
          relativePath={props.name}
          text={file.text}
          threadRef={props.threadRef}
          workspaceMutationId={props.workspaceMutationId}
        />
      ) : (
        <SourceFilePreview
          name={highlight ? props.name : `${props.name}.txt`}
          text={file.text}
          onPostRender={props.onPostRender?.(file.done)}
          wordWrap={props.wordWrap}
        />
      )}
    </>
  );
}

function CopyText(props: {
  readonly copyContents: RefObject<(() => Promise<string>) | null>;
  readonly text: string | null;
}) {
  const { text } = props;
  useImperativeHandle(
    props.copyContents,
    () => () =>
      text === null
        ? Promise.reject(new Error(m(msg("The file is unavailable."))))
        : Promise.resolve(text),
    [text],
  );
  return null;
}

function PlainViewer(props: Parameters<typeof LargeFilePreview>[0]) {
  return (
    <Suspense fallback={<FileSurfaceLoading />}>
      <LargeTextViewer
        name={props.name}
        src={props.src}
        {...(props.sizeBytes > 0 ? { sizeBytes: props.sizeBytes } : {})}
        copyContents={props.copyContents}
        onRetry={props.onRetry}
        delimiter={props.delimiter}
        revealLine={props.revealLine}
        revealRequestId={props.revealRequestId}
        wordWrap={props.wordWrap}
      />
    </Suspense>
  );
}
