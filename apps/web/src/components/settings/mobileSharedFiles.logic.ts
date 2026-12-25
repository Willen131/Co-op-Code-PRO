export interface MobileSharedLocation {
  readonly root?: string;
  readonly parts: readonly string[];
  readonly file?: boolean;
}

export interface MobileSharedEntry {
  readonly name: string;
  readonly directory: boolean;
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

export function buildMobileBridgeHref(
  location: MobileSharedLocation,
  mode: "preview" | "reveal",
): string | null {
  if (!location.root || (mode === "preview" && !location.file)) {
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

export function isCoopMobileFilesBridge(userAgent?: string): boolean {
  const ua = userAgent ?? (typeof navigator !== "undefined" ? navigator.userAgent : "");
  return ua.includes("CoopMobileFiles/1");
}

export function getMiddleTruncateTailLength(fileName: string): number {
  const lastDot = fileName.lastIndexOf(".");
  const extWithDotLen =
    lastDot > 0 && fileName.length - lastDot <= 10 ? fileName.length - lastDot : 0;
  return Math.min(16, Math.max(8, extWithDotLen + 4));
}
