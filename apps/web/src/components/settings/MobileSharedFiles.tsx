import {
  MobileFileEntries,
  type MobileFileError,
  type MobileFileRequest,
} from "@coop-code/contracts";
import {
  decodeFilePreviewText,
  FILE_TEXT_PREVIEW_MAX_BYTES,
  filePreviewKind,
  hostPreviewMimeTypeFromExtension,
  type FilePreviewKind,
} from "@coop-code/shared/filePreview";
import * as Schema from "effect/Schema";
import { useGT } from "gt-react";
import {
  ArrowLeftIcon,
  CheckIcon,
  CopyIcon,
  DownloadIcon,
  FileIcon,
  FolderIcon,
  FolderOpenIcon,
  Maximize2Icon,
  MoreHorizontalIcon,
  RefreshCwIcon,
} from "lucide-react";
import { useEffect, useState, type MouseEvent as ReactMouseEvent } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { useCopyToClipboard } from "../../hooks/useCopyToClipboard";
import {
  MobileFileFailure,
  mobileFileErrorCode,
  requestMobileFile,
} from "../files/MobileFileError";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "../ui/menu";
import { MiddleTruncate } from "../ui/middle-truncate";
import { MobileImageCanvas, type MobileImageDimensions } from "./MobileImageCanvas";
import {
  buildMobileBridgeHref,
  buildMobileNativeBridgePayload,
  formatMobileDisplayPath,
  formatMobileEntryLabel,
  formatMobileFileMeta,
  getMiddleTruncateTailLength,
  getMobileLocationTitle,
  getMobileNativeOnlyReason,
  invokeCoopMobileFilesBridge,
  isCoopMobileFilesBridge,
  type MobileNativeBridgeMode,
  type MobileNativeOnlyReason,
  type MobileSharedLocation,
} from "./mobileSharedFiles.logic";
import { SettingsSection } from "./settingsLayout";

const decodeListing = Schema.decodeUnknownSync(MobileFileEntries);
const decodeStat = Schema.decodeUnknownSync(
  Schema.Struct({
    size: Schema.Number,
    revision: Schema.String,
  }),
);

export interface MobileSharedFilesProps {
  readonly httpBaseUrl?: string | null | undefined;
  readonly initialLocation?: MobileSharedLocation;
  readonly embedded?: boolean;
  readonly initialAbsolutePath?: string;
  readonly revealLine?: number | null;
  readonly revealRequestId?: number;
}

interface LoadedFile {
  readonly kind: FilePreviewKind;
  readonly url: string;
  readonly preview: string | null;
  readonly oversizedText: boolean;
  readonly size: number;
  readonly mimeType: string;
  readonly revision?: string;
}

interface NativeOnlyFile {
  readonly kind: FilePreviewKind;
  readonly size: number | null;
  readonly revision?: string;
  readonly reason: MobileNativeOnlyReason;
}

type Content =
  | { readonly error: MobileFileError["code"] }
  | { readonly listing: typeof MobileFileEntries.Type }
  | { readonly nativeFile: NativeOnlyFile }
  | { readonly file: LoadedFile };

const ACTION_ICON_LINK_CLASS =
  "inline-flex size-11 items-center justify-center rounded-md text-foreground hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring";

async function textPreview(blob: Blob, kind: FilePreviewKind) {
  const unavailable = { preview: null, oversizedText: false };
  if (!["text", "markdown", "html", "mermaid", "ipynb", "unsupported"].includes(kind)) {
    return unavailable;
  }
  const limited = blob.size > FILE_TEXT_PREVIEW_MAX_BYTES;
  const bytes = new Uint8Array(await blob.slice(0, FILE_TEXT_PREVIEW_MAX_BYTES).arrayBuffer());
  try {
    const decoded = decodeFilePreviewText(bytes, limited);
    return { preview: limited ? null : decoded.text, oversizedText: limited };
  } catch {
    return unavailable;
  }
}

const NATIVE_CTA_CLASS =
  "inline-flex min-h-[48px] items-center justify-center gap-2 rounded-lg bg-primary px-5 text-sm font-medium text-primary-foreground shadow-xs hover:bg-primary/90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring";

async function readPreview(
  blob: Blob,
  name: string,
  signal: AbortSignal,
  revision?: string,
): Promise<LoadedFile> {
  const kind = filePreviewKind({ name, mimeType: blob.type });
  const media = kind === "audio" || kind === "video" || kind === "image";
  const mimeType =
    media && !blob.type.startsWith(`${kind}/`)
      ? (hostPreviewMimeTypeFromExtension(name.slice(name.lastIndexOf("."))) ?? blob.type)
      : blob.type;
  const { preview, oversizedText } = await textPreview(blob, kind);
  signal.throwIfAborted();
  const url = URL.createObjectURL(
    mimeType === blob.type ? blob : blob.slice(0, blob.size, mimeType),
  );
  signal.addEventListener("abort", () => URL.revokeObjectURL(url), { once: true });
  return {
    kind,
    url,
    preview,
    oversizedText,
    size: blob.size,
    mimeType,
    ...(revision ? { revision } : {}),
  };
}

function revealMarker(marker: HTMLElement | null) {
  marker?.scrollIntoView({ block: "center", inline: "nearest" });
}

function MobileSource({
  text,
  line,
  requestId,
}: {
  text: string;
  line: number | null;
  requestId: number;
}) {
  // Keep the DOM bounded even for files with hundreds of thousands of short lines.
  const breaks = /\r\n?|\n/g;
  let start = 0;
  let current = 1;
  while (current < (line ?? 1) && breaks.exec(text)) {
    start = breaks.lastIndex;
    current++;
  }
  breaks.lastIndex = start;
  const end = line === null ? 0 : (breaks.exec(text)?.index ?? text.length);
  return (
    <pre className="m-0 font-mono text-xs leading-relaxed whitespace-pre-wrap break-words text-foreground">
      {line === null ? (
        text
      ) : (
        <>
          {text.slice(0, start)}
          <mark
            key={`${requestId}:${line}`}
            ref={revealMarker}
            data-line={current}
            className="bg-primary/25 text-inherit"
          >
            {text.slice(start, end) || "\u00a0"}
          </mark>
          {text.slice(end)}
        </>
      )}
    </pre>
  );
}

function MobileNativeViewerCard({
  title,
  fileMeta,
  reason,
  previewHref,
  onOpenNativePreview,
}: {
  title: string;
  fileMeta: string;
  reason: MobileNativeOnlyReason;
  previewHref: string | null;
  onOpenNativePreview: (event: ReactMouseEvent<HTMLAnchorElement>) => void;
}) {
  const gt = useGT();
  const description =
    reason === "native-document"
      ? gt("Preview this file in the native viewer.")
      : gt("This file is too large for inline preview. Open it in the native viewer.");
  return (
    <div
      className="scrollbar-gutter-both flex min-h-0 flex-1 flex-col items-center justify-center gap-3 overflow-auto p-6 text-center"
      data-mobile-native-handoff
    >
      <div className="flex size-12 items-center justify-center rounded-xl border border-hairline bg-muted/50 text-muted-foreground">
        <FileIcon className="size-6" />
      </div>
      <div className="grid max-w-sm gap-1">
        <p className="break-all text-sm font-medium text-foreground">{title}</p>
        {fileMeta && (
          <p className="text-xs text-muted-foreground tabular-nums" data-mobile-native-meta>
            {fileMeta}
          </p>
        )}
        <p className="text-sm text-muted-foreground">{description}</p>
      </div>
      {previewHref && (
        <a
          href={previewHref}
          onClick={onOpenNativePreview}
          className={NATIVE_CTA_CLASS}
          data-mobile-native-cta
        >
          <Maximize2Icon className="size-4" />
          {gt("Open in native viewer")}
        </a>
      )}
    </div>
  );
}

function MobilePreview({
  file,
  title,
  line,
  requestId,
  previewHref,
  onOpenNativePreview,
  onDimensions,
  onScaleChange,
}: {
  file: LoadedFile;
  title: string;
  line: number | null;
  requestId: number;
  previewHref: string | null;
  onOpenNativePreview: (event: ReactMouseEvent<HTMLAnchorElement>) => void;
  onDimensions: (dimensions: MobileImageDimensions) => void;
  onScaleChange: (scale: number) => void;
}) {
  const gt = useGT();
  if (file.kind === "image") {
    return (
      <MobileImageCanvas
        src={file.url}
        alt={title}
        onDimensions={onDimensions}
        onScaleChange={onScaleChange}
      />
    );
  }
  if (file.kind === "video") {
    return (
      <video
        className="min-h-0 w-full flex-1"
        aria-label={title}
        controls
        playsInline
        preload="metadata"
        src={file.url}
      />
    );
  }
  if (file.kind === "audio") {
    return (
      <audio
        className="my-auto w-full"
        aria-label={title}
        controls
        preload="metadata"
        src={file.url}
      />
    );
  }
  if (file.preview === null) {
    return (
      <div className="scrollbar-gutter-both flex min-h-0 flex-1 flex-col items-center justify-center gap-3 overflow-auto p-6 text-center">
        <p className="max-w-sm text-sm text-muted-foreground">
          {file.oversizedText
            ? gt("The text preview limit is 1 MB. Download the file to view it.")
            : gt("Binary file preview unavailable. Download the file to open it.")}
        </p>
        {previewHref && (
          <a
            href={previewHref}
            onClick={onOpenNativePreview}
            className={NATIVE_CTA_CLASS}
            data-mobile-native-cta
          >
            <Maximize2Icon className="size-4" />
            {gt("Open in native viewer")}
          </a>
        )}
      </div>
    );
  }
  return (
    <div className="min-h-0 min-w-0 flex-1 overflow-auto p-3">
      {line === null && file.kind === "markdown" ? (
        <div className="chat-markdown min-w-0 [overflow-wrap:anywhere]">
          <ReactMarkdown
            skipHtml
            disallowedElements={["img", "a"]}
            unwrapDisallowed
            remarkPlugins={[remarkGfm]}
          >
            {file.preview}
          </ReactMarkdown>
        </div>
      ) : (
        <MobileSource text={file.preview} line={line} requestId={requestId} />
      )}
    </div>
  );
}

function isSameLocation(a: MobileSharedLocation, b: MobileSharedLocation | undefined): boolean {
  return Boolean(
    b &&
    a.root === b.root &&
    a.file === b.file &&
    a.parts.length === b.parts.length &&
    a.parts.every((part, index) => part === b.parts[index]),
  );
}

export function MobileSharedFiles({
  httpBaseUrl,
  initialLocation,
  embedded = false,
  initialAbsolutePath,
  revealLine = null,
  revealRequestId = 0,
}: MobileSharedFilesProps = {}) {
  const gt = useGT();
  const [location, setLocation] = useState<MobileSharedLocation>(initialLocation ?? { parts: [] });
  const [result, setResult] = useState<{ location: MobileSharedLocation; content: Content }>();
  const [pathExpanded, setPathExpanded] = useState(false);
  const [imageDimensions, setImageDimensions] = useState<{
    url: string;
    dimensions: MobileImageDimensions;
  } | null>(null);
  const [zoomState, setZoomState] = useState<{ url: string; scale: number } | null>(null);
  const [zoomResetCount, setZoomResetCount] = useState(0);
  const { copyToClipboard, isCopied: copied } = useCopyToClipboard<void>();

  const content = result?.location === location ? result.content : undefined;
  const listing = content && "listing" in content ? content.listing : undefined;
  const file = content && "file" in content ? content.file : undefined;
  const nativeFile = content && "nativeFile" in content ? content.nativeFile : undefined;
  const error = content && "error" in content ? content.error : undefined;
  const isBridge = isCoopMobileFilesBridge();

  useEffect(() => {
    const controller = new AbortController();
    const request: typeof MobileFileRequest.Type = {
      action: location.root ? (location.file ? "read" : "list") : "roots",
      ...(location.root && { root: location.root }),
      path: location.parts.join("/"),
    };
    const fileName = location.parts.at(-1) ?? "";
    async function load() {
      if (request.action !== "read") {
        const response = await requestMobileFile(request, controller.signal, httpBaseUrl);
        const listingResult = decodeListing(await response.json());
        if (!controller.signal.aborted) {
          setResult({ location, content: { listing: listingResult } });
        }
        return;
      }

      let revision: string | undefined;
      let statSize: number | null = null;
      if (isBridge) {
        const statResponse = await requestMobileFile(
          {
            action: "stat",
            ...(location.root && { root: location.root }),
            path: location.parts.join("/"),
          },
          controller.signal,
          httpBaseUrl,
        );
        const stat = decodeStat(await statResponse.json());
        if (!Number.isFinite(stat.size) || stat.size < 0) {
          throw new Error("invalid_stat");
        }
        statSize = stat.size;
        revision = stat.revision;
        const nativeReason = getMobileNativeOnlyReason(fileName, stat.size);
        if (nativeReason !== null) {
          if (!controller.signal.aborted) {
            setResult({
              location,
              content: {
                nativeFile: {
                  kind: filePreviewKind({ name: fileName }),
                  size: stat.size,
                  revision: stat.revision,
                  reason: nativeReason,
                },
              },
            });
          }
          return;
        }
      }

      try {
        const response = await requestMobileFile(request, controller.signal, httpBaseUrl);
        const blob = await response.blob();
        const loaded = await readPreview(blob, fileName, controller.signal, revision);
        if (!controller.signal.aborted) setResult({ location, content: { file: loaded } });
      } catch (readError: unknown) {
        const code = mobileFileErrorCode(readError);
        if (isBridge && code === "too_large") {
          if (!controller.signal.aborted) {
            setResult({
              location,
              content: {
                nativeFile: {
                  kind: filePreviewKind({ name: fileName }),
                  size: statSize,
                  ...(revision ? { revision } : {}),
                  reason: "too-large",
                },
              },
            });
          }
          return;
        }
        throw readError;
      }
    }
    void load().catch((loadError: unknown) => {
      if (controller.signal.aborted) return;
      const code = mobileFileErrorCode(loadError);
      if (isBridge && request.action === "read" && code === "too_large") {
        setResult({
          location,
          content: {
            nativeFile: {
              kind: filePreviewKind({ name: fileName }),
              size: null,
              reason: "too-large",
            },
          },
        });
        return;
      }
      setResult({ location, content: { error: code } });
    });
    return () => {
      controller.abort();
    };
  }, [location, httpBaseUrl, isBridge]);
  const formattedPath = formatMobileDisplayPath(location);
  const displayPath =
    formattedPath || (isSameLocation(location, initialLocation) ? (initialAbsolutePath ?? "") : "");
  const title = getMobileLocationTitle(location, gt("Shared files"));
  const activeDimensions =
    file && imageDimensions?.url === file.url ? imageDimensions.dimensions : null;
  const zoomScale = file && zoomState?.url === file.url ? zoomState.scale : 1;
  const metaSize = file ? file.size : (nativeFile?.size ?? null);
  const fileMeta =
    location.file && metaSize !== null
      ? formatMobileFileMeta({
          fileName: title,
          ...(file?.mimeType ? { mimeType: file.mimeType } : {}),
          sizeBytes: metaSize,
          dimensions: activeDimensions,
        })
      : "";
  const previewHref = isBridge ? buildMobileBridgeHref(location, "preview") : null;
  const downloadHref = isBridge ? buildMobileBridgeHref(location, "download") : null;
  const revealHref = isBridge ? buildMobileBridgeHref(location, "reveal") : null;
  const activeRevision = file?.revision ?? nativeFile?.revision;
  const handleBridgeClick =
    (mode: MobileNativeBridgeMode, href: string | null) =>
    (event: ReactMouseEvent<HTMLAnchorElement>) => {
      if (!href) return;
      const payload = buildMobileNativeBridgePayload({
        location,
        mode,
        name: title,
        size: metaSize,
        ...(activeRevision ? { revision: activeRevision } : {}),
        ...(file?.mimeType ? { mimeType: file.mimeType } : {}),
      });
      if (!payload) return;
      const handled = invokeCoopMobileFilesBridge(payload, {
        onFallback: (fallbackHref) => {
          window.location.assign(fallbackHref);
        },
      });
      if (handled) {
        event.preventDefault();
      }
    };

  const navigate = (next: MobileSharedLocation) => {
    setPathExpanded(false);
    setLocation(next);
  };
  const goBack = () =>
    navigate(
      location.parts.length
        ? { root: location.root!, parts: location.parts.slice(0, -1) }
        : { parts: [] },
    );
  const refresh = () => setLocation({ ...location });
  const copyPath = () => {
    if (displayPath) copyToClipboard(displayPath, undefined);
  };
  const openEntry = (entry: { readonly name: string; readonly directory: boolean }) =>
    navigate(
      location.root
        ? {
            root: location.root,
            parts: [...location.parts, entry.name],
            file: !entry.directory,
          }
        : { root: entry.name, parts: [] },
    );
  const resetZoom = () => {
    setZoomResetCount((count) => count + 1);
    setZoomState(null);
  };
  const preview = file && (
    <MobilePreview
      key={`${file.url}:${zoomResetCount}`}
      file={file}
      title={title}
      line={isSameLocation(location, initialLocation) ? revealLine : null}
      requestId={revealRequestId}
      previewHref={previewHref}
      onOpenNativePreview={handleBridgeClick("preview", previewHref)}
      onDimensions={(dimensions) => setImageDimensions({ url: file.url, dimensions })}
      onScaleChange={(scale) => setZoomState({ url: file.url, scale })}
    />
  );
  const nativeCard = nativeFile && (
    <MobileNativeViewerCard
      title={title}
      fileMeta={fileMeta}
      reason={nativeFile.reason}
      previewHref={previewHref}
      onOpenNativePreview={handleBridgeClick("preview", previewHref)}
    />
  );

  const actions = (file || (isBridge && location.root)) && (
    <div
      className="flex shrink-0 items-center justify-between gap-2 border-t border-hairline bg-background px-3 py-1.5"
      data-mobile-action-bar
    >
      {file?.kind === "image" && zoomScale > 1.01 ? (
        <Button variant="ghost" size="xs" aria-label={gt("Reset zoom")} onClick={resetZoom}>
          {Math.round(zoomScale * 100)}%
        </Button>
      ) : (
        <div />
      )}
      <div className="flex shrink-0 items-center gap-2">
        {isBridge && previewHref && (
          <a
            href={previewHref}
            onClick={handleBridgeClick("preview", previewHref)}
            aria-label={gt("Native preview")}
            className={ACTION_ICON_LINK_CLASS}
          >
            <Maximize2Icon className="size-6" />
          </a>
        )}
        {file ? (
          <a
            download={location.parts.at(-1)}
            href={file.url}
            aria-label={gt("Download")}
            className={ACTION_ICON_LINK_CLASS}
          >
            <DownloadIcon className="size-6" />
          </a>
        ) : isBridge && downloadHref ? (
          <a
            href={downloadHref}
            onClick={handleBridgeClick("download", downloadHref)}
            aria-label={gt("Download")}
            className={ACTION_ICON_LINK_CLASS}
          >
            <DownloadIcon className="size-6" />
          </a>
        ) : null}
        {isBridge && revealHref && (
          <a
            href={revealHref}
            onClick={handleBridgeClick("reveal", revealHref)}
            aria-label={location.file ? gt("Reveal in Files") : gt("Open folder")}
            className={ACTION_ICON_LINK_CLASS}
          >
            <FolderOpenIcon className="size-6" />
          </a>
        )}
      </div>
    </div>
  );

  if (!embedded) {
    return (
      <SettingsSection title={gt("Read-only file sharing")}>
        <div className="grid min-w-0 grid-cols-1 gap-2 p-3">
          <div className="flex items-center gap-2">
            {location.root && (
              <Button variant="outline" size="sm" onClick={goBack}>
                {gt("Back")}
              </Button>
            )}
            <Button variant="outline" size="sm" onClick={refresh}>
              {gt("Refresh")}
            </Button>
          </div>
          <span className="break-all text-sm">{displayPath}</span>
          {error ? (
            <MobileFileFailure name={title} code={error} retry={refresh} />
          ) : nativeCard || preview ? (
            <div className="flex h-[50dvh] min-w-0 flex-col overflow-hidden">
              {nativeCard ?? preview}
            </div>
          ) : listing ? (
            listing.entries.length ? (
              listing.entries.map((entry) => (
                <button
                  type="button"
                  className="break-all rounded px-2 py-1 text-start hover:bg-muted"
                  key={entry.name}
                  onClick={() => openEntry(entry)}
                >
                  {formatMobileEntryLabel(entry)}
                </button>
              ))
            ) : (
              <p>{gt("No shared files here.")}</p>
            )
          ) : (
            <p role="status">{gt("Loading…")}</p>
          )}
          {actions}
        </div>
      </SettingsSection>
    );
  }

  return (
    <div
      className="flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background"
      data-mobile-shared-files="embedded"
    >
      <div className="shrink-0 border-b border-hairline bg-background px-2.5 py-2">
        <div className="flex min-w-0 items-center gap-1.5">
          {location.root && (
            <Button variant="ghost" size="icon-sm" aria-label={gt("Back")} onClick={goBack}>
              <ArrowLeftIcon className="size-4" />
            </Button>
          )}
          <div className="min-w-0 flex-1">
            <div className="flex min-w-0 items-center gap-1.5">
              <button
                type="button"
                className="flex min-w-0 flex-1 items-center rounded-sm text-start text-sm font-medium text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                aria-expanded={pathExpanded}
                onClick={() => setPathExpanded((open) => !open)}
              >
                <MiddleTruncate
                  value={title}
                  tail={getMiddleTruncateTailLength(title)}
                  className="min-w-0 flex-1"
                />
              </button>
              <Badge variant="secondary" size="sm">
                {gt("Read-only")}
              </Badge>
            </div>
            {location.file && fileMeta && (
              <div className="truncate text-2xs leading-tight text-muted-foreground tabular-nums">
                {fileMeta}
              </div>
            )}
          </div>
          <Menu>
            <MenuTrigger
              render={<Button variant="ghost" size="icon-sm" aria-label={gt("More actions")} />}
            >
              <MoreHorizontalIcon className="size-4" />
            </MenuTrigger>
            <MenuPopup align="end" side="bottom">
              {displayPath && (
                <>
                  <div className="max-w-72 px-2 py-1.5 font-mono text-xs break-all text-muted-foreground select-text">
                    {displayPath}
                  </div>
                  <MenuItem onClick={copyPath}>
                    {copied ? <CheckIcon /> : <CopyIcon />}
                    {copied ? gt("Copied") : gt("Copy path")}
                  </MenuItem>
                  <MenuSeparator />
                </>
              )}
              {isBridge && previewHref && (
                <MenuItem
                  render={
                    <a href={previewHref} onClick={handleBridgeClick("preview", previewHref)} />
                  }
                >
                  <Maximize2Icon />
                  {gt("Native preview")}
                </MenuItem>
              )}
              {file ? (
                <MenuItem render={<a download={location.parts.at(-1)} href={file.url} />}>
                  <DownloadIcon />
                  {gt("Download")}
                </MenuItem>
              ) : isBridge && downloadHref ? (
                <MenuItem
                  render={
                    <a href={downloadHref} onClick={handleBridgeClick("download", downloadHref)} />
                  }
                >
                  <DownloadIcon />
                  {gt("Download")}
                </MenuItem>
              ) : null}
              {isBridge && revealHref && (
                <MenuItem
                  render={<a href={revealHref} onClick={handleBridgeClick("reveal", revealHref)} />}
                >
                  <FolderOpenIcon />
                  {location.file ? gt("Reveal in Files") : gt("Open folder")}
                </MenuItem>
              )}
              <MenuItem onClick={refresh}>
                <RefreshCwIcon />
                {gt("Refresh")}
              </MenuItem>
            </MenuPopup>
          </Menu>
        </div>
      </div>
      {pathExpanded && displayPath && (
        <div className="flex shrink-0 items-start justify-between gap-2 border-b border-hairline bg-muted/40 px-3 py-1.5 text-xs">
          <span className="min-w-0 flex-1 break-all font-mono text-muted-foreground select-all">
            {displayPath}
          </span>
          <Button
            variant="ghost"
            size="icon-xs"
            aria-label={copied ? gt("Copied") : gt("Copy path")}
            onClick={copyPath}
          >
            {copied ? <CheckIcon className="size-3.5" /> : <CopyIcon className="size-3.5" />}
          </Button>
        </div>
      )}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        {error ? (
          <MobileFileFailure name={title} code={error} retry={refresh} />
        ) : nativeCard ? (
          nativeCard
        ) : preview ? (
          preview
        ) : listing ? (
          listing.entries.length ? (
            <div className="min-h-0 min-w-0 flex-1 overflow-y-auto px-2 py-1.5">
              <div className="grid gap-0.5">
                {listing.entries.map((entry) => (
                  <button
                    type="button"
                    className="flex w-full min-w-0 items-center gap-2 rounded-md px-2 py-2 text-start text-sm text-foreground hover:bg-muted focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                    key={entry.name}
                    onClick={() => openEntry(entry)}
                  >
                    {entry.directory ? (
                      <FolderIcon className="size-4 shrink-0 text-muted-foreground" />
                    ) : (
                      <FileIcon className="size-4 shrink-0 text-muted-foreground" />
                    )}
                    <span className="min-w-0 flex-1 break-all">
                      {formatMobileEntryLabel(entry)}
                    </span>
                  </button>
                ))}
              </div>
            </div>
          ) : (
            <div className="flex min-h-0 flex-1 items-center justify-center p-4">
              <p className="text-sm text-muted-foreground">{gt("No shared files here.")}</p>
            </div>
          )
        ) : (
          <div className="flex min-h-0 flex-1 items-center justify-center p-4">
            <p className="text-sm text-muted-foreground" role="status">
              {gt("Loading…")}
            </p>
          </div>
        )}
      </div>
      {actions}
    </div>
  );
}
