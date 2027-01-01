import {
  FILE_TEXT_PREVIEW_MAX_BYTES,
  filePreviewKind,
  type FilePreviewKind,
} from "@coop-code/shared/filePreview";

export const MOBILE_FILE_READ_MAX_BYTES = 16 * 1024 * 1024;

export interface MobileSharedLocation {
  readonly root?: string;
  readonly parts: readonly string[];
  readonly file?: boolean;
}

export interface MobileSharedEntry {
  readonly name: string;
  readonly directory: boolean;
}

export interface MobileFileStat {
  readonly size: number;
  readonly revision: string;
}

export type MobileNativeOnlyReason = "native-document" | "oversized-text" | "too-large";

export type MobileNativeBridgeMode = "preview" | "reveal" | "download";

export interface MobileNativeBridgePayload {
  readonly type: "coop-mobile-file";
  readonly root: string;
  readonly path: string;
  readonly kind: "file" | "directory";
  readonly mode: MobileNativeBridgeMode;
  readonly name: string;
  readonly href: string;
  readonly chunked: boolean;
  readonly size?: number;
  readonly revision?: string;
  readonly mimeType?: string;
}

export interface MobileNativeBridgeHandler {
  readonly openSharedFile?: (payload: MobileNativeBridgePayload) => unknown;
  readonly previewFile?: (payload: MobileNativeBridgePayload) => unknown;
  readonly preview?: (payload: MobileNativeBridgePayload) => unknown;
  readonly revealFile?: (payload: MobileNativeBridgePayload) => unknown;
  readonly reveal?: (payload: MobileNativeBridgePayload) => unknown;
  readonly downloadFile?: (payload: MobileNativeBridgePayload) => unknown;
  readonly saveFile?: (payload: MobileNativeBridgePayload) => unknown;
  readonly download?: (payload: MobileNativeBridgePayload) => unknown;
  readonly postMessage?: (message: string) => unknown;
}

export interface MobileBridgeHost {
  readonly coopMobileFiles?: MobileNativeBridgeHandler;
  readonly coopMobileChrome?: MobileNativeBridgeHandler;
  readonly webkit?: {
    readonly messageHandlers?: {
      readonly coopMobileFiles?: {
        readonly postMessage?: (payload: MobileNativeBridgePayload) => unknown;
      };
      readonly coopMobileChrome?: {
        readonly postMessage?: (payload: MobileNativeBridgePayload) => unknown;
      };
    };
  };
}

const WINDOWS_DRIVE_PREFIX = /^[a-zA-Z]:(?:[\\/]|$)/;
const WINDOWS_DRIVE_ONLY = /^[a-zA-Z]:[\\/]?$/;
const SLASHES_ONLY = /^\/+$/;
const TRAILING_SEPARATORS = /[\\/]+$/;
const ASCII_ALNUM_EXT = /^[a-zA-Z0-9]{1,8}$/;

export function formatMobileEntryLabel(entry: MobileSharedEntry): string {
  if (entry.directory && !/[\\/]$/.test(entry.name)) {
    return `${entry.name}/`;
  }
  return entry.name;
}

export function isWindowsPathRoot(root: string): boolean {
  return WINDOWS_DRIVE_PREFIX.test(root) || root.includes("\\");
}

export function formatMobileDisplayPath(location: MobileSharedLocation): string {
  if (!location.root) return "";
  const cleanParts = location.parts.filter((part) => part.length > 0);
  if (cleanParts.length === 0) return location.root;
  const sep = isWindowsPathRoot(location.root) ? "\\" : "/";
  if (location.root === "/") {
    return `/${cleanParts.join("/")}`;
  }
  const trimmedRoot = location.root.replace(TRAILING_SEPARATORS, "");
  return `${trimmedRoot}${sep}${cleanParts.join(sep)}`;
}

export function getMobileLocationTitle(
  location: MobileSharedLocation,
  fallbackTitle: string,
): string {
  for (let i = location.parts.length - 1; i >= 0; i -= 1) {
    const part = location.parts[i];
    if (part && part.length > 0) return part;
  }
  if (!location.root) return fallbackTitle;
  if (WINDOWS_DRIVE_ONLY.test(location.root) || SLASHES_ONLY.test(location.root)) {
    return location.root;
  }
  const segments = location.root.split(/[\\/]/).filter((segment) => segment.length > 0);
  return segments.at(-1) ?? fallbackTitle;
}

export function formatMobileFileSize(bytes: number): string {
  const n = Number.isFinite(bytes) ? Math.max(0, bytes) : 0;
  if (n < 1024) return `${Math.round(n)}B`;
  if (n < 1024 * 1024) {
    return `${(n / 1024).toFixed(n >= 10 * 1024 ? 0 : 1)}KB`;
  }
  if (n < 1024 ** 3) {
    return `${(n / (1024 * 1024)).toFixed(1)}MB`;
  }
  return `${(n / 1024 ** 3).toFixed(1)}GB`;
}

function extractFileExtension(fileName: string, mimeType?: string): string | undefined {
  const lastDot = fileName.lastIndexOf(".");
  if (lastDot > 0 && lastDot < fileName.length - 1) {
    const candidate = fileName.slice(lastDot + 1);
    if (ASCII_ALNUM_EXT.test(candidate)) {
      return candidate.toUpperCase();
    }
  }
  if (!mimeType) return undefined;
  const mediaType = mimeType.split(";")[0]?.trim() ?? "";
  const slashIndex = mediaType.indexOf("/");
  if (slashIndex < 0) return undefined;
  const rawSubtype = mediaType.slice(slashIndex + 1).split("+")[0] ?? "";
  const cleaned = rawSubtype.replace(/[^a-zA-Z0-9]/g, "");
  if (cleaned.length >= 1 && cleaned.length <= 12) {
    return cleaned.toUpperCase();
  }
  return undefined;
}

export function formatMobileFileMeta(input: {
  readonly fileName: string;
  readonly mimeType?: string;
  readonly sizeBytes: number;
  readonly dimensions?: { readonly width: number; readonly height: number } | null;
}): string {
  const ext = extractFileExtension(input.fileName, input.mimeType);
  const size = formatMobileFileSize(input.sizeBytes);
  const dims =
    input.dimensions && input.dimensions.width > 0 && input.dimensions.height > 0
      ? `${input.dimensions.width}×${input.dimensions.height}`
      : undefined;
  return [ext, size, dims].filter((part): part is string => Boolean(part)).join(" · ");
}

const NATIVE_ONLY_PREVIEW_KINDS = new Set<FilePreviewKind>([
  "pdf",
  "docx",
  "xlsx",
  "pptx",
  "odt",
  "ods",
  "odp",
  "archive",
]);
const NATIVE_ONLY_EXTRA_EXTENSIONS = new Set([".doc", ".xls", ".ppt", ".zip"]);
const INLINE_MEDIA_PREVIEW_KINDS = new Set<FilePreviewKind>(["image", "video", "audio"]);

export function getMobileNativeOnlyReason(
  fileName: string,
  sizeBytes: number,
): MobileNativeOnlyReason | null {
  const safeSize = Number.isFinite(sizeBytes) ? Math.max(0, sizeBytes) : 0;
  if (safeSize > MOBILE_FILE_READ_MAX_BYTES) {
    return "too-large";
  }
  const kind = filePreviewKind({ name: fileName });
  const dot = fileName.lastIndexOf(".");
  const ext = dot > 0 ? fileName.slice(dot).toLowerCase() : "";
  if (NATIVE_ONLY_PREVIEW_KINDS.has(kind) || NATIVE_ONLY_EXTRA_EXTENSIONS.has(ext)) {
    return "native-document";
  }
  if (!INLINE_MEDIA_PREVIEW_KINDS.has(kind) && safeSize > FILE_TEXT_PREVIEW_MAX_BYTES) {
    return "oversized-text";
  }
  return null;
}

function resolveBridgeHost(host?: MobileBridgeHost | null): MobileBridgeHost | null {
  if (host !== undefined) return host;
  if (typeof window === "undefined") return null;
  return window as unknown as MobileBridgeHost;
}

function hasCoopMobileFilesRuntimeBridge(host?: MobileBridgeHost | null): boolean {
  const target = resolveBridgeHost(host);
  if (!target) return false;
  return Boolean(
    target.coopMobileFiles ||
    target.coopMobileChrome ||
    target.webkit?.messageHandlers?.coopMobileFiles?.postMessage ||
    target.webkit?.messageHandlers?.coopMobileChrome?.postMessage,
  );
}

export function buildMobileBridgeHref(
  location: MobileSharedLocation,
  mode: MobileNativeBridgeMode,
): string | null {
  if (!location.root || ((mode === "preview" || mode === "download") && !location.file)) {
    return null;
  }
  const params = new URLSearchParams({
    root: location.root,
    path: location.parts.join("/"),
    kind: location.file ? "file" : "directory",
    mode,
  });
  return `/mobile/shared-file?${params.toString()}`;
}

export function isCoopMobileFilesBridge(
  userAgent?: string,
  host?: MobileBridgeHost | null,
): boolean {
  if (userAgent !== undefined) {
    return (
      userAgent.includes("CoopMobileFiles/1") ||
      (host ? hasCoopMobileFilesRuntimeBridge(host) : false)
    );
  }
  const ua = typeof navigator !== "undefined" ? navigator.userAgent : "";
  return ua.includes("CoopMobileFiles/1") || hasCoopMobileFilesRuntimeBridge(host);
}

export function buildMobileNativeBridgePayload(input: {
  readonly location: MobileSharedLocation;
  readonly mode: MobileNativeBridgeMode;
  readonly name: string;
  readonly size?: number | null;
  readonly revision?: string;
  readonly mimeType?: string;
}): MobileNativeBridgePayload | null {
  const href = buildMobileBridgeHref(input.location, input.mode);
  if (!href || !input.location.root) return null;
  const isFile = Boolean(input.location.file);
  return {
    type: "coop-mobile-file",
    root: input.location.root,
    path: input.location.parts.join("/"),
    kind: isFile ? "file" : "directory",
    mode: input.mode,
    name: input.name,
    href,
    chunked: isFile,
    ...(typeof input.size === "number" && Number.isFinite(input.size) ? { size: input.size } : {}),
    ...(input.revision ? { revision: input.revision } : {}),
    ...(input.mimeType ? { mimeType: input.mimeType } : {}),
  };
}

function selectHandlerMethod(
  handler: MobileNativeBridgeHandler | undefined,
  mode: MobileNativeBridgeMode,
): ((payload: MobileNativeBridgePayload) => unknown) | null {
  if (!handler) return null;
  const candidates =
    mode === "preview"
      ? [handler.previewFile, handler.preview, handler.openSharedFile]
      : mode === "reveal"
        ? [handler.revealFile, handler.reveal, handler.openSharedFile]
        : [handler.downloadFile, handler.saveFile, handler.download, handler.openSharedFile];
  for (const fn of candidates) {
    if (typeof fn === "function") return fn.bind(handler);
  }
  // Android WebMessageListener accepts strings. WebKit's handler below
  // accepts structured objects and the URL remains the navigation fallback.
  if (typeof handler.postMessage === "function") {
    const post = handler.postMessage.bind(handler);
    return (payload) => post(JSON.stringify(payload));
  }
  return null;
}

function isPromiseLike(value: unknown): value is PromiseLike<unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    "then" in value &&
    typeof (value as { then?: unknown }).then === "function"
  );
}

export function invokeCoopMobileFilesBridge(
  payload: MobileNativeBridgePayload,
  options?: {
    readonly host?: MobileBridgeHost | null;
    readonly onFallback?: (href: string) => void;
  },
): boolean {
  const host = resolveBridgeHost(options?.host);
  if (!host) return false;
  const invokers: Array<() => unknown> = [];
  for (const handler of [host.coopMobileFiles, host.coopMobileChrome]) {
    const fn = selectHandlerMethod(handler, payload.mode);
    if (fn) invokers.push(() => fn(payload));
  }
  const webkitHandlers = host.webkit?.messageHandlers;
  for (const handler of [webkitHandlers?.coopMobileFiles, webkitHandlers?.coopMobileChrome]) {
    if (typeof handler?.postMessage === "function") {
      const post = handler.postMessage.bind(handler);
      invokers.push(() => post(payload));
    }
  }
  for (const invoke of invokers) {
    try {
      const result = invoke();
      if (result === false) continue;
      if (isPromiseLike(result)) {
        void Promise.resolve(result).then(
          (resolved) => {
            if (resolved === false) options?.onFallback?.(payload.href);
          },
          () => {
            options?.onFallback?.(payload.href);
          },
        );
      }
      return true;
    } catch {
      continue;
    }
  }
  return false;
}

export function getMiddleTruncateTailLength(fileName: string): number {
  const lastDot = fileName.lastIndexOf(".");
  const extWithDotLen =
    lastDot > 0 && fileName.length - lastDot <= 10 ? fileName.length - lastDot : 0;
  return Math.min(16, Math.max(8, extWithDotLen + 4));
}
