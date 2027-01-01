import type { ProviderSkillDetail, SkillDetailPayload } from "@coop-code/contracts";
import { useGT, useMessages } from "gt-react";
import {
  ArrowLeftIcon,
  CheckIcon,
  Code2Icon,
  CopyIcon,
  EyeIcon,
  FileTextIcon,
  FolderOpenIcon,
  InfoIcon,
  MoreHorizontalIcon,
  Trash2Icon,
  XIcon,
} from "lucide-react";
import { Fragment, useEffect, useRef, useState } from "react";

import { namedClipboardTarget, useCopyToClipboard } from "~/hooks/useCopyToClipboard";
import { Button } from "../ui/button";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { Switch } from "../ui/switch";
import {
  parseInlineTokens,
  parseSkillMarkdownBlocks,
  type SkillMarkdownBlock,
} from "./skillMarkdown.logic";
import { formatSkillLastUsedDate, formatSkillUsageSummary } from "./skillManager.logic";

export interface SkillRowItem {
  readonly name: string;
  readonly displayName?: string | undefined;
  readonly path?: string | undefined;
  readonly description?: string | undefined;
  readonly shortDescription?: string | undefined;
  readonly enabled: boolean;
  readonly scope?: string | undefined;
  readonly manageable?: boolean | undefined;
  readonly canToggle?: boolean | undefined;
  readonly updatedAtMs?: number | null | undefined;
  readonly usageCount?: number | undefined;
  readonly lastUsedAt?: string | null | undefined;
}

export interface SkillBundledFileContent {
  readonly relativePath: string;
  readonly content: string;
  readonly truncated: boolean;
  readonly byteLength: number;
}

export interface SkillDetailPaneProps {
  readonly skill: SkillRowItem;
  readonly detail: SkillDetailPayload | ProviderSkillDetail | null;
  readonly loading: boolean;
  readonly busy?: boolean | undefined;
  readonly onBack?: (() => void) | undefined;
  readonly backLabel?: string | undefined;
  readonly hideBack?: boolean | undefined;
  readonly hideHeader?: boolean | undefined;
  readonly onToggle?: (() => void) | undefined;
  readonly onReveal?: (() => void) | undefined;
  readonly onDelete?: (() => void) | undefined;
  readonly errorMessage?: string | null | undefined;
  readonly onReadBundledFile?:
    | ((relativePath: string) => Promise<SkillBundledFileContent | null>)
    | undefined;
}

function createKeyMaker() {
  const counts = new Map<string, number>();
  return (seed: string) => {
    const next = (counts.get(seed) ?? 0) + 1;
    counts.set(seed, next);
    return `${seed}:${next}`;
  };
}

function renderInline(text: string) {
  const nextKey = createKeyMaker();
  return parseInlineTokens(text).map((token) => {
    switch (token.type) {
      case "code":
        return (
          <code
            key={nextKey(`code:${token.text}`)}
            className="rounded bg-muted px-1.5 py-0.5 font-mono text-xs text-foreground"
          >
            {token.text}
          </code>
        );
      case "bold":
        return (
          <strong key={nextKey(`bold:${token.text}`)} className="font-semibold text-foreground">
            {token.text}
          </strong>
        );
      case "italic":
        return (
          <em key={nextKey(`italic:${token.text}`)} className="italic">
            {token.text}
          </em>
        );
      case "link":
        return (
          <a
            key={nextKey(`link:${token.href}:${token.label}`)}
            href={token.href}
            target="_blank"
            rel="noopener noreferrer"
            className="text-primary underline underline-offset-2 hover:opacity-90"
          >
            {token.label}
          </a>
        );
      default:
        return <Fragment key={nextKey(`text:${token.text}`)}>{token.text}</Fragment>;
    }
  });
}

function SkillMarkdownBlockView({ block }: { readonly block: SkillMarkdownBlock }) {
  switch (block.type) {
    case "heading": {
      if (block.level === 1) {
        return (
          <h1 className="mt-4 mb-2 text-base font-semibold tracking-tight text-foreground first:mt-0">
            {renderInline(block.text)}
          </h1>
        );
      }
      if (block.level === 2) {
        return (
          <h2 className="mt-4 mb-1.5 text-sm font-semibold text-foreground first:mt-0">
            {renderInline(block.text)}
          </h2>
        );
      }
      return (
        <h3 className="mt-3 mb-1 text-sm font-medium text-foreground first:mt-0">
          {renderInline(block.text)}
        </h3>
      );
    }
    case "code":
      return (
        <div className="my-2.5 overflow-hidden rounded-lg border border-border/60 bg-code">
          {block.language ? (
            <div className="border-b border-border/60 px-3 py-1 font-mono text-xs text-muted-foreground">
              {block.language}
            </div>
          ) : null}
          <pre className="overflow-x-auto p-3 font-mono text-xs leading-relaxed text-foreground/90">
            <code>{block.content}</code>
          </pre>
        </div>
      );
    case "list": {
      const nextKey = createKeyMaker();
      const Tag = block.ordered ? "ol" : "ul";
      return (
        <Tag
          className={
            block.ordered
              ? "my-2 list-decimal space-y-1 pl-5 text-sm leading-relaxed text-foreground/85"
              : "my-2 list-disc space-y-1 pl-5 text-sm leading-relaxed text-foreground/85"
          }
        >
          {block.items.map((item) => (
            <li key={nextKey(`li:${item}`)}>{renderInline(item)}</li>
          ))}
        </Tag>
      );
    }
    case "blockquote": {
      const nextKey = createKeyMaker();
      return (
        <blockquote className="my-2.5 border-l-2 border-border pl-3 text-sm text-muted-foreground">
          {block.lines.map((line) => (
            <p key={nextKey(`bq:${line}`)} className="leading-relaxed">
              {renderInline(line)}
            </p>
          ))}
        </blockquote>
      );
    }
    case "hr":
      return <hr className="my-3 border-border/70" />;
    case "paragraph":
      return (
        <p className="my-2 text-sm leading-relaxed text-foreground/85">
          {renderInline(block.text)}
        </p>
      );
  }
}

function blockSeed(block: SkillMarkdownBlock): string {
  switch (block.type) {
    case "heading":
      return `h${block.level}:${block.text}`;
    case "code":
      return `code:${block.language}:${block.content.slice(0, 32)}`;
    case "list":
      return `list:${block.ordered ? "ol" : "ul"}:${block.items[0] ?? ""}`;
    case "blockquote":
      return `bq:${block.lines[0] ?? ""}`;
    case "hr":
      return "hr";
    case "paragraph":
      return `p:${block.text.slice(0, 32)}`;
  }
}

interface BundledPreviewState {
  readonly skillKey: string;
  readonly detail: SkillDetailPayload | ProviderSkillDetail | null;
  readonly relativePath: string;
  readonly loading: boolean;
  readonly file: SkillBundledFileContent | null;
  readonly error: string | null;
}

export function SkillDetailPane({
  skill,
  detail,
  loading,
  busy = false,
  onBack,
  backLabel,
  hideBack = false,
  hideHeader = false,
  onToggle,
  onReveal,
  onDelete,
  errorMessage,
  onReadBundledFile,
}: SkillDetailPaneProps) {
  const gt = useGT();
  const messages = useMessages();
  const [viewMode, setViewMode] = useState<"preview" | "source">("preview");
  const [infoOpen, setInfoOpen] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [bundledPreview, setBundledPreview] = useState<BundledPreviewState | null>(null);
  const bundledRequestId = useRef(0);
  const bundledScopeRef = useRef<{
    readonly skillKey: string;
    readonly detail: SkillDetailPayload | ProviderSkillDetail | null;
  }>({ skillKey: skill.path || skill.name, detail });

  const { copyToClipboard, isCopied } = useCopyToClipboard({
    timeout: 1800,
    target: namedClipboardTarget(skill.name || "skill"),
  });

  const currentSkillKey = skill.path || skill.name;
  const enabled = detail?.enabled ?? skill.enabled;
  const description = detail?.description || skill.description || skill.shortDescription || "";
  const locationPath = detail?.skillDirPath || skill.path || "";
  const usageSummary = formatSkillUsageSummary(
    { usageCount: skill.usageCount, lastUsedAt: skill.lastUsedAt },
    messages,
  );
  const detailedLastUsed = formatSkillLastUsedDate(skill.lastUsedAt, true);
  const bundledFiles = detail?.bundledFiles ?? [];
  const blocks = detail ? parseSkillMarkdownBlocks(detail.bodyMarkdown) : [];
  const nextBlockKey = createKeyMaker();
  const activeBundledPreview =
    bundledPreview &&
    bundledPreview.skillKey === currentSkillKey &&
    bundledPreview.detail === detail
      ? bundledPreview
      : null;

  useEffect(() => {
    bundledScopeRef.current = { skillKey: currentSkillKey, detail };
    return () => {
      bundledRequestId.current += 1;
    };
  }, [currentSkillKey, detail]);

  function handleCopySource() {
    if (!detail?.rawContent) return;
    copyToClipboard(detail.rawContent, undefined);
  }

  function closeBundledPreview() {
    bundledRequestId.current += 1;
    setBundledPreview(null);
  }

  function handleSelectBundledFile(relativePath: string) {
    if (!onReadBundledFile) return;
    if (activeBundledPreview?.relativePath === relativePath) {
      closeBundledPreview();
      return;
    }
    const requestId = bundledRequestId.current + 1;
    bundledRequestId.current = requestId;
    const targetDetail = detail;
    setBundledPreview({
      skillKey: currentSkillKey,
      detail: targetDetail,
      relativePath,
      loading: true,
      file: null,
      error: null,
    });
    void onReadBundledFile(relativePath).then(
      (file) => {
        if (
          bundledRequestId.current !== requestId ||
          bundledScopeRef.current.skillKey !== currentSkillKey ||
          bundledScopeRef.current.detail !== targetDetail
        ) {
          return;
        }
        setBundledPreview({
          skillKey: currentSkillKey,
          detail: targetDetail,
          relativePath,
          loading: false,
          file,
          error: file ? null : gt("Bundled file could not be loaded."),
        });
      },
      (failure: unknown) => {
        if (
          bundledRequestId.current !== requestId ||
          bundledScopeRef.current.skillKey !== currentSkillKey ||
          bundledScopeRef.current.detail !== targetDetail
        ) {
          return;
        }
        setBundledPreview({
          skillKey: currentSkillKey,
          detail: targetDetail,
          relativePath,
          loading: false,
          file: null,
          error:
            failure instanceof Error && failure.message
              ? failure.message
              : gt("Bundled file could not be loaded."),
        });
      },
    );
  }

  return (
    <div
      data-slot="skill-detail-pane"
      className={
        hideHeader
          ? "flex min-w-0 flex-col gap-2.5"
          : "flex min-w-0 flex-col gap-3 px-6 py-5 max-sm:px-4"
      }
    >
      {!hideBack && onBack ? (
        <div className="flex items-center">
          <button
            type="button"
            onClick={onBack}
            className="inline-flex items-center gap-1.5 rounded-md px-1.5 py-1 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
          >
            <ArrowLeftIcon className="size-3.5" />
            <span>{backLabel ?? gt("Your skills")}</span>
          </button>
        </div>
      ) : null}

      {!hideHeader ? (
        <div className="relative flex items-start justify-between gap-3">
          <div className="flex min-w-0 items-center gap-2">
            <h2 className="truncate text-lg font-semibold tracking-tight text-foreground">
              {skill.displayName || skill.name}
            </h2>
            <button
              type="button"
              aria-label={gt("Skill information")}
              aria-expanded={infoOpen}
              onClick={() => setInfoOpen((prev) => !prev)}
              className="inline-flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
            >
              <InfoIcon className="size-4" />
            </button>
          </div>

          <div className="flex shrink-0 items-center gap-2">
            {onToggle && skill.manageable ? (
              <Switch
                size="sm"
                aria-label={skill.name}
                checked={enabled}
                disabled={busy || !skill.canToggle}
                onCheckedChange={() => onToggle()}
              />
            ) : null}

            {onReveal || (onDelete && skill.manageable) ? (
              <Menu>
                <MenuTrigger
                  render={
                    <button
                      type="button"
                      aria-label={gt("More skill actions")}
                      className="inline-flex size-7 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                    />
                  }
                >
                  <MoreHorizontalIcon className="size-4" />
                </MenuTrigger>
                <MenuPopup align="end" width="content">
                  {onReveal ? (
                    <MenuItem onClick={onReveal}>
                      <FolderOpenIcon className="size-3.5" />
                      <span>{gt("Show in folder")}</span>
                    </MenuItem>
                  ) : null}
                  {onDelete && skill.manageable ? (
                    <MenuItem
                      variant="destructive"
                      disabled={busy}
                      onClick={() => setConfirmDelete(true)}
                    >
                      <Trash2Icon className="size-3.5" />
                      <span>{gt("Delete skill")}</span>
                    </MenuItem>
                  ) : null}
                </MenuPopup>
              </Menu>
            ) : null}
          </div>
        </div>
      ) : null}

      {!hideHeader && infoOpen ? (
        <div className="rounded-xl border border-border/70 bg-subcard p-3 text-xs text-muted-foreground">
          <div className="space-y-2">
            <div>
              <div className="font-medium text-muted-foreground">{gt("Location")}</div>
              <div className="mt-0.5 break-all font-mono text-xs text-foreground">
                {locationPath || gt("Unknown path")}
              </div>
            </div>
            {usageSummary.countLabel || detailedLastUsed ? (
              <div>
                <div className="font-medium text-muted-foreground">{gt("Usage")}</div>
                <div className="mt-0.5 text-xs tabular-nums text-foreground">
                  {[
                    usageSummary.countLabel,
                    detailedLastUsed ? gt("Last used {time}", { time: detailedLastUsed }) : null,
                  ]
                    .filter(Boolean)
                    .join(" · ")}
                </div>
              </div>
            ) : null}
          </div>
        </div>
      ) : null}

      {!hideHeader && confirmDelete && onDelete ? (
        <div className="flex items-center justify-between gap-3 rounded-xl border border-destructive/30 bg-destructive/10 px-3 py-2 text-xs">
          <span className="text-foreground">{gt("Move this skill to trash?")}</span>
          <div className="flex shrink-0 items-center gap-2">
            <Button type="button" size="xs" variant="ghost" onClick={() => setConfirmDelete(false)}>
              {gt("Cancel")}
            </Button>
            <Button
              type="button"
              size="xs"
              variant="destructive"
              disabled={busy}
              onClick={() => {
                setConfirmDelete(false);
                onDelete();
              }}
            >
              {gt("Delete")}
            </Button>
          </div>
        </div>
      ) : null}

      {!hideHeader && description ? (
        <p className="text-sm leading-relaxed text-muted-foreground">{description}</p>
      ) : null}
      {!hideHeader && usageSummary.combined ? (
        <p data-slot="skill-detail-usage" className="text-xs tabular-nums text-muted-foreground">
          {usageSummary.combined}
        </p>
      ) : null}

      <div className="relative flex flex-col overflow-hidden rounded-xl border border-border/70 bg-subcard">
        {detail ? (
          <div className="absolute top-2.5 right-2.5 z-10 flex items-center gap-1.5">
            {viewMode === "source" ? (
              <button
                type="button"
                onClick={handleCopySource}
                aria-label={isCopied ? gt("Copied") : gt("Copy source")}
                className="inline-flex h-7 items-center gap-1 rounded-lg border border-hairline bg-popover px-2 text-xs text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
              >
                {isCopied ? <CheckIcon className="size-3.5" /> : <CopyIcon className="size-3.5" />}
                <span>{isCopied ? gt("Copied") : gt("Copy")}</span>
              </button>
            ) : null}
            <div className="flex items-center rounded-lg border border-hairline bg-popover p-0.5">
              <button
                type="button"
                aria-label={gt("Preview")}
                aria-pressed={viewMode === "preview"}
                onClick={() => setViewMode("preview")}
                className={
                  viewMode === "preview"
                    ? "inline-flex size-6 items-center justify-center rounded-md bg-accent text-foreground"
                    : "inline-flex size-6 items-center justify-center rounded-md text-muted-foreground hover:text-foreground"
                }
              >
                <EyeIcon className="size-3.5" />
              </button>
              <button
                type="button"
                aria-label={gt("Source")}
                aria-pressed={viewMode === "source"}
                onClick={() => setViewMode("source")}
                className={
                  viewMode === "source"
                    ? "inline-flex size-6 items-center justify-center rounded-md bg-accent text-foreground"
                    : "inline-flex size-6 items-center justify-center rounded-md text-muted-foreground hover:text-foreground"
                }
              >
                <Code2Icon className="size-3.5" />
              </button>
            </div>
          </div>
        ) : null}

        <div className="max-h-96 overflow-y-auto overscroll-contain p-4 pr-20">
          {loading ? (
            <p className="py-6 text-center text-xs text-muted-foreground">
              {gt("Loading skill details…")}
            </p>
          ) : detail ? (
            viewMode === "preview" ? (
              blocks.length > 0 ? (
                <div>
                  {blocks.map((block) => (
                    <SkillMarkdownBlockView key={nextBlockKey(blockSeed(block))} block={block} />
                  ))}
                </div>
              ) : (
                <p className="text-xs text-muted-foreground">
                  {gt("This skill file has no body content.")}
                </p>
              )
            ) : (
              <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-relaxed text-foreground/85">
                {detail.rawContent}
              </pre>
            )
          ) : (
            <div className="space-y-2 py-4 text-xs text-muted-foreground">
              <p>{errorMessage || gt("Skill file preview is unavailable.")}</p>
              {locationPath ? (
                <p className="break-all font-mono text-xs text-foreground/75">{locationPath}</p>
              ) : null}
            </div>
          )}
        </div>
      </div>

      {bundledFiles.length > 0 ? (
        <div className="flex flex-col gap-2 rounded-xl border border-border/70 bg-subcard p-3">
          <div className="text-xs font-medium text-muted-foreground">{gt("Bundled files")}</div>
          <div className="flex flex-wrap gap-1.5">
            {bundledFiles.map((file) => {
              const selected = activeBundledPreview?.relativePath === file;
              return onReadBundledFile ? (
                <button
                  key={file}
                  type="button"
                  aria-pressed={selected}
                  onClick={() => handleSelectBundledFile(file)}
                  className={
                    selected
                      ? "inline-flex max-w-full items-center gap-1 rounded-md border border-primary/40 bg-accent px-2 py-1 font-mono text-xs text-foreground transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                      : "inline-flex max-w-full items-center gap-1 rounded-md border border-hairline bg-popover px-2 py-1 font-mono text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                  }
                >
                  <FileTextIcon aria-hidden="true" className="size-3 shrink-0" />
                  <span className="truncate">{file}</span>
                </button>
              ) : (
                <span
                  key={file}
                  className="inline-flex max-w-full items-center gap-1 rounded-md border border-hairline bg-popover px-2 py-1 font-mono text-xs text-muted-foreground"
                >
                  <FileTextIcon aria-hidden="true" className="size-3 shrink-0" />
                  <span className="truncate">{file}</span>
                </span>
              );
            })}
          </div>
          {activeBundledPreview ? (
            <div className="overflow-hidden rounded-lg border border-border/60 bg-code">
              <div className="flex items-center justify-between gap-2 border-b border-border/60 px-3 py-1.5">
                <div className="flex min-w-0 items-center gap-2">
                  <span className="truncate font-mono text-xs text-foreground">
                    {activeBundledPreview.relativePath}
                  </span>
                  {activeBundledPreview.file?.truncated ? (
                    <span className="shrink-0 text-xs text-muted-foreground">
                      {gt("Truncated")}
                    </span>
                  ) : null}
                </div>
                <button
                  type="button"
                  aria-label={gt("Close bundled file preview")}
                  onClick={closeBundledPreview}
                  className="inline-flex size-5 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                >
                  <XIcon className="size-3.5" />
                </button>
              </div>
              <div className="max-h-60 overflow-auto p-3">
                {activeBundledPreview.loading ? (
                  <p className="text-xs text-muted-foreground">{gt("Loading file…")}</p>
                ) : activeBundledPreview.error ? (
                  <p className="text-xs text-destructive-foreground">
                    {activeBundledPreview.error}
                  </p>
                ) : activeBundledPreview.file ? (
                  <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-relaxed text-foreground/85">
                    {activeBundledPreview.file.content}
                  </pre>
                ) : null}
              </div>
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
