import { thrownErrorMessage } from "@coop-code/client-runtime/errors";
import { msg, T, useGT } from "gt-react";
import { useEffect, useState } from "react";

import { m } from "~/i18n/messages";

import { useTheme } from "~/hooks/useTheme";

import { FILE_PREVIEW_CARD_CLASS, FileSurfaceLoading } from "./fileSurfaceChrome";

const MAX_FONT_BYTES = 10 * 1024 * 1024;
const UNSAFE_CSS_VALUE_RE = /[<>;"'\\{}]/;

function safeCssValue(value: string): string {
  const trimmed = value.trim();
  return UNSAFE_CSS_VALUE_RE.test(trimmed) ? "" : trimmed;
}

async function readFont(src: string, signal: AbortSignal) {
  const response = await fetch(src, { signal });
  if (!response.ok) throw new Error(m(msg("The font could not be loaded.")));
  if (Number(response.headers.get("content-length")) > MAX_FONT_BYTES)
    throw new Error(m(msg("Font previews are limited to 10 MB.")));
  const reader = response.body?.getReader();
  if (!reader) throw new Error(m(msg("The font is unavailable.")));
  const chunks: Uint8Array<ArrayBuffer>[] = [];
  let length = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      length += value.length;
      if (length > MAX_FONT_BYTES) throw new Error(m(msg("Font previews are limited to 10 MB.")));
      chunks.push(value);
    }
  } finally {
    await reader.cancel();
  }
  const blob = new Blob(chunks);
  await new FontFace("file-preview", await blob.arrayBuffer()).load();
  return await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.addEventListener("load", () => resolve(String(reader.result)), { once: true });
    reader.addEventListener(
      "error",
      () => reject(new Error(m(msg("The font could not be decoded.")))),
      { once: true },
    );
    reader.readAsDataURL(blob);
  });
}

export default function FontViewer(props: { readonly src: string; readonly name: string }) {
  const gt = useGT();
  const { resolvedTheme } = useTheme();
  const [data, setData] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Load the font from its URL and abort the request and timeout when the source changes or unmounts.
  useEffect(() => {
    const controller = new AbortController();
    const timeout = setTimeout(() => {
      setError(m(msg("The font took too long to load.")));
      controller.abort();
    }, 30_000);
    void readFont(props.src, controller.signal)
      .then((value) => {
        if (!controller.signal.aborted) setData(value);
      })
      .catch((cause: unknown) => {
        if (!controller.signal.aborted)
          setError(thrownErrorMessage(cause, m) ?? m(msg("The font is damaged or unsupported.")));
      })
      .finally(() => clearTimeout(timeout));
    return () => {
      controller.abort();
      clearTimeout(timeout);
    };
  }, [props.src]);
  if (error)
    return (
      <div role="alert" className={FILE_PREVIEW_CARD_CLASS}>
        <p className="text-sm font-medium">
          <T>No preview for this file</T>
        </p>
        <p className="max-w-sm text-xs leading-relaxed text-muted-foreground">
          {gt("{error} Save it to open in another app.", { error })}
        </p>
      </div>
    );
  if (!data) return <FileSurfaceLoading />;
  const tokens = getComputedStyle(document.documentElement);
  const background = safeCssValue(tokens.getPropertyValue("--background"));
  const foreground = safeCssValue(tokens.getPropertyValue("--foreground"));
  const escapeHtml = (text: string) =>
    text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
  const heading = escapeHtml(gt("Font preview"));
  const sample = escapeHtml(gt("The quick brown fox jumps over the lazy dog."));
  const srcDoc = `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; font-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"><style>@font-face{font-family:preview;src:url('${data}')}html{color-scheme:${resolvedTheme};background:${background};color:${foreground}}body{margin:0;padding:32px;font-family:preview;overflow-wrap:anywhere}h1{font-size:40px;font-weight:normal}p{line-height:1.4}small{font:12px monospace;display:block;opacity:.6;margin-bottom:8px}</style></head><body><h1>${heading}</h1><p style="font-size:24px">ABCDEFGHIJKLMNOPQRSTUVWXYZ<br>abcdefghijklmnopqrstuvwxyz<br>0123456789 !?&amp;@#%(){}[]</p>${[12, 16, 24, 40, 64].map((size) => `<p style="font-size:${size}px"><small>${size} px</small>${sample}</p>`).join("")}</body></html>`;
  return (
    <iframe title={props.name} srcDoc={srcDoc} sandbox="" className="min-h-0 flex-1 border-0" />
  );
}
