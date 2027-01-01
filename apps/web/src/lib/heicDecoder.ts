// Desktop CSP forbids the JavaScript evaluation used by heic-to/next.
import decoderUrl from "heic-to/csp?url";

// Workers build in a separate Rollup graph; loading the emitted asset keeps one decoder per session.
export function loadHeicDecoder(): Promise<typeof import("heic-to/csp")> {
  const url = new URL(decoderUrl, import.meta.url).href;
  return import(/* @vite-ignore */ url);
}
