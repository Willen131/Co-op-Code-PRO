import { MOBILE_FILES_PATH, MobileFileEntries, type MobileFileRequest } from "@coop-code/contracts";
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
import { useEffect, useState } from "react";
import { useCopyToClipboard } from "../../hooks/useCopyToClipboard";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "../ui/menu";
import { MiddleTruncate } from "../ui/middle-truncate";
import { MobileImageCanvas, type MobileImageDimensions } from "./MobileImageCanvas";
import {
  buildMobileBridgeHref,
  formatMobileDisplayPath,
  formatMobileEntryLabel,
  formatMobileFileMeta,
  getMiddleTruncateTailLength,
  getMobileLocationTitle,
  isCoopMobileFilesBridge,
  type MobileSharedLocation,
} from "./mobileSharedFiles.logic";
import { SettingsSection } from "./settingsLayout";

const decodeListing = Schema.decodeUnknownSync(MobileFileEntries);

export interface MobileSharedFilesProps {
  readonly initialLocation?: MobileSharedLocation;
  readonly embedded?: boolean;
  readonly initialAbsolutePath?: string;
}

interface LoadedFile {
  readonly url: string;
  readonly preview: string | null;
  readonly image: boolean;
  readonly size: number;
  readonly mimeType: string;
}

type Content =
  | { readonly failed: true }
  | { readonly listing: typeof MobileFileEntries.Type }
  | { readonly file: LoadedFile };

const ACTION_ICON_LINK_CLASS =
  "inline-flex size-9 items-center justify-center rounded-md text-foreground hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring";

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
  initialLocation,
  embedded = false,
  initialAbsolutePath,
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
  const failed = content && "failed" in content;
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Load the requested path and release its object URL on navigation.
  useEffect(() => {
    const controller = new AbortController();
    let url: string | undefined;
    const request: typeof MobileFileRequest.Type = {
      action: location.root ? (location.file ? "read" : "list") : "roots",
      ...(location.root && { root: location.root }),
      path: location.parts.join("/"),
    };
    async function load() {
      const response = await fetch(MOBILE_FILES_PATH, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(request),
        signal: controller.signal,
      });
      if (!response.ok) throw new Error();
      if (request.action !== "read") {
        const listingResult = decodeListing(await response.json());
        if (!controller.signal.aborted) {
          setResult({ location, content: { listing: listingResult } });
        }
      } else {
        const blob = await response.blob();
        let preview = null;
        if (blob.size <= 1024 * 1024) {
          try {
            const decoded = new TextDecoder("utf-8", { fatal: true }).decode(
              await blob.arrayBuffer(),
            );
            if (!decoded.includes("\0")) preview = decoded;
          } catch {
            /* Binary files are available for download. */
          }
        }
        if (controller.signal.aborted) return;
        url = URL.createObjectURL(blob);
        setResult({
          location,
          content: {
            file: {
              url,
              preview,
              image: blob.type.startsWith("image/"),
              size: blob.size,
              mimeType: blob.type,
            },
          },
        });
      }
    }
    void load().catch(() => {
      if (!controller.signal.aborted) setResult({ location, content: { failed: true } });
    });
    return () => {
      controller.abort();
      if (url) URL.revokeObjectURL(url);
    };
  }, [location]);
  const formattedPath = formatMobileDisplayPath(location);
  const displayPath =
    formattedPath || (isSameLocation(location, initialLocation) ? (initialAbsolutePath ?? "") : "");
  const title = getMobileLocationTitle(location, gt("Shared files"));
  const activeDimensions =
    file && imageDimensions?.url === file.url ? imageDimensions.dimensions : null;
  const zoomScale = file && zoomState?.url === file.url ? zoomState.scale : 1;
  const fileMeta =
    location.file && file
      ? formatMobileFileMeta({
          fileName: title,
          mimeType: file.mimeType,
          sizeBytes: file.size,
          dimensions: activeDimensions,
        })
      : "";
  const isBridge = isCoopMobileFilesBridge();
  const previewHref = isBridge ? buildMobileBridgeHref(location, "preview") : null;
  const revealHref = isBridge ? buildMobileBridgeHref(location, "reveal") : null;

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

  if (!embedded) {
    return (
      <SettingsSection title={gt("Read-only file sharing")}>
        <div className="grid gap-2 p-3">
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
          {failed ? (
            <p role="alert">{gt("File or folder unavailable.")}</p>
          ) : file ? (
            <>
              <a download={location.parts.at(-1)} href={file.url}>
                {gt("Download")}
              </a>
              {file.image && (
                <img className="max-w-full" src={file.url} alt={location.parts.at(-1) ?? ""} />
              )}
              {file.preview !== null && (
                <pre className="overflow-auto whitespace-pre-wrap break-all">{file.preview}</pre>
              )}
            </>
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
            {location.file && file && fileMeta && (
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
                <MenuItem render={<a href={previewHref} />}>
                  <Maximize2Icon />
                  {gt("Native preview")}
                </MenuItem>
              )}
              {isBridge && revealHref && (
                <MenuItem render={<a href={revealHref} />}>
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
        {failed ? (
          <div className="flex min-h-0 flex-1 items-center justify-center p-4">
            <p className="text-sm text-muted-foreground" role="alert">
              {gt("File or folder unavailable.")}
            </p>
          </div>
        ) : file ? (
          file.image ? (
            <MobileImageCanvas
              key={`${file.url}:${zoomResetCount}`}
              src={file.url}
              alt={title}
              onDimensions={(dimensions) => setImageDimensions({ url: file.url, dimensions })}
              onScaleChange={(scale) => setZoomState({ url: file.url, scale })}
            />
          ) : file.preview !== null ? (
            <div className="min-h-0 min-w-0 flex-1 overflow-auto p-3">
              <pre className="m-0 font-mono text-xs leading-relaxed whitespace-pre-wrap break-words text-foreground">
                {file.preview}
              </pre>
            </div>
          ) : (
            <div className="flex min-h-0 flex-1 items-center justify-center">
              <p className="p-4 text-sm text-muted-foreground">
                {gt("Binary file preview unavailable.")}
              </p>
            </div>
          )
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
      {(file || (isBridge && location.root && listing)) && (
        <div
          className="flex shrink-0 items-center justify-between gap-2 border-t border-hairline bg-background px-3 py-1.5"
          data-mobile-action-bar
        >
          {file?.image && zoomScale > 1.01 ? (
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
                aria-label={gt("Native preview")}
                className={ACTION_ICON_LINK_CLASS}
              >
                <Maximize2Icon className="size-6" />
              </a>
            )}
            {file && (
              <a
                download={location.parts.at(-1)}
                href={file.url}
                aria-label={gt("Download")}
                className={ACTION_ICON_LINK_CLASS}
              >
                <DownloadIcon className="size-6" />
              </a>
            )}
            {isBridge && revealHref && (
              <a
                href={revealHref}
                aria-label={location.file ? gt("Reveal in Files") : gt("Open folder")}
                className={ACTION_ICON_LINK_CLASS}
              >
                <FolderOpenIcon className="size-6" />
              </a>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
