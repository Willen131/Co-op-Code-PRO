import type {
  AnnotationSide,
  CodeViewDiffItem,
  CodeViewItem,
  DiffLineAnnotation,
  FileDiffMetadata,
  SelectedLineRange,
} from "@pierre/diffs";
import type { CodeViewHandle, CodeViewProps } from "@pierre/diffs/react";
import type { EnvironmentId, ProjectId, ScopedThreadRef } from "@coop-code/contracts";
import { useEffect, useState, type ReactNode, type Ref } from "react";

import { type DraftId, useComposerDraftStore } from "~/composerDraftStore";
import { fnv1a32, resolveFileDiffPath, resolveFileDiffPreviousPath } from "~/lib/diffRendering";
import { buildDiffReviewComment, type ReviewCommentContext } from "~/reviewCommentContext";

import { nextFileCommentId } from "../files/fileCommentAnnotations";
import { DiffCommentAnnotation } from "./DiffCommentAnnotation";
import {
  createDiffCommentRemapState,
  isSameSelectedLineRange,
  normalizeSelectedLineRange,
  reconcileDiffCommentRemapState,
  type DiffCommentRemapState,
} from "./diffCommentRemap";
import { StyledDiffCodeView, type StyledDiffCodeViewOptions } from "./StyledDiffCodeView";

interface DiffCommentAnnotationEntry {
  id: string;
  kind: "draft" | "comment";
  range: SelectedLineRange;
  rangeLabel: string;
  text: string;
}

interface DiffCommentAnnotationGroup {
  entries: DiffCommentAnnotationEntry[];
}

type DiffCommentLineAnnotation = DiffLineAnnotation<DiffCommentAnnotationGroup>;
export type AnnotatableCodeViewHandle = CodeViewHandle<DiffCommentAnnotationGroup, undefined>;
const EMPTY_REVIEW_COMMENTS: ReadonlyArray<ReviewCommentContext> = [];

function annotationSide(range: SelectedLineRange): AnnotationSide {
  return (range.endSide ?? range.side) === "deletions" ? "deletions" : "additions";
}

function appendAnnotationEntry(
  annotations: ReadonlyArray<DiffCommentLineAnnotation>,
  range: SelectedLineRange,
  entry: DiffCommentAnnotationEntry,
): DiffCommentLineAnnotation[] {
  const side = annotationSide(range);
  const annotationIndex = annotations.findIndex(
    (annotation) => annotation.side === side && annotation.lineNumber === range.end,
  );
  if (annotationIndex < 0) {
    return [
      ...annotations,
      {
        side,
        lineNumber: range.end,
        metadata: { entries: [entry] },
      },
    ];
  }
  return annotations.map((annotation, index) =>
    index === annotationIndex
      ? {
          ...annotation,
          metadata: { entries: [...annotation.metadata.entries, entry] },
        }
      : annotation,
  );
}

interface AnnotatableCodeViewProps {
  environmentId?: EnvironmentId | undefined;
  projectId?: ProjectId | null | undefined;
  codeViewKey: string;
  files: ReadonlyArray<{
    fileDiff: FileDiffMetadata;
    filePath: string;
    fileKey: string;
    fileVersion: number;
    collapsed: boolean;
  }>;
  pendingFiles: ReadonlyArray<FileDiffMetadata>;
  sectionId: string;
  sectionTitle: string;
  composerDraftTarget: ScopedThreadRef | DraftId;
  options: StyledDiffCodeViewOptions<DiffCommentAnnotationGroup>;
  viewerRef?: Ref<AnnotatableCodeViewHandle>;
  onScroll?: CodeViewProps<DiffCommentAnnotationGroup, undefined>["onScroll"];
  className?: string;
  renderCodeViewFooter?: () => ReactNode;
  unsafeCSSExtra?: string;
  renderHeaderMetadata?: (fileDiff: FileDiffMetadata) => ReactNode;
  renderHeaderFilenameSuffix: (fileDiff: FileDiffMetadata) => ReactNode;
  renderHeaderPrefix: (
    fileDiff: FileDiffMetadata,
    fileKey: string,
    collapsed: boolean,
  ) => ReactNode;
  onFileCollapsedChange: (fileKey: string, collapsed: boolean) => void;
}

interface DiffSelectionContext {
  item: CodeViewItem<DiffCommentAnnotationGroup>;
}

export function AnnotatableCodeView({
  environmentId,
  projectId,
  codeViewKey,
  files,
  pendingFiles,
  sectionId,
  sectionTitle,
  composerDraftTarget,
  options,
  viewerRef,
  onScroll,
  className,
  renderCodeViewFooter,
  unsafeCSSExtra,
  renderHeaderMetadata,
  renderHeaderFilenameSuffix,
  renderHeaderPrefix,
  onFileCollapsedChange,
}: AnnotatableCodeViewProps) {
  const addReviewComment = useComposerDraftStore((store) => store.addReviewComment);
  const removeReviewComment = useComposerDraftStore((store) => store.removeReviewComment);
  const reviewComments = useComposerDraftStore(
    (store) => store.getComposerDraft(composerDraftTarget)?.reviewComments ?? EMPTY_REVIEW_COMMENTS,
  );
  const [selectedLines, setSelectedLines] = useState<{
    id: string;
    range: SelectedLineRange;
  } | null>(null);
  const [draft, setDraft] = useState<{
    id: string;
    fileKey: string;
    filePath: string;
    previousFilePath: string;
    range: SelectedLineRange | null;
  } | null>(null);
  const [draftText, setDraftText] = useState("");
  const [remapState, setRemapState] = useState<DiffCommentRemapState>(createDiffCommentRemapState);

  const filesByKey = new Map(files.map((file) => [file.fileKey, file]));
  const filesByPath = new Map(files.map((file) => [file.filePath, file]));
  const pendingFilePaths = new Set(pendingFiles.map(resolveFileDiffPath));

  const matchedDraftFile = draft
    ? (filesByKey.get(draft.fileKey) ??
      files.find(
        (file) =>
          file.filePath === draft.filePath &&
          resolveFileDiffPreviousPath(file.fileDiff) === draft.previousFilePath,
      ))
    : undefined;
  const draftStillPending =
    draft !== null &&
    !matchedDraftFile &&
    // Lazy placeholders have provisional change types, so match both paths instead.
    pendingFiles.some(
      (file) =>
        resolveFileDiffPath(file) === draft.filePath &&
        resolveFileDiffPreviousPath(file) === draft.previousFilePath,
    );
  const effectiveDraft = draft !== null && (matchedDraftFile || draftStillPending) ? draft : null;
  if (draft !== null && effectiveDraft === null) {
    setDraft(null);
    setDraftText("");
    setSelectedLines(null);
  }

  const selectedFilePath = selectedLines
    ? (filesByKey.get(selectedLines.id)?.filePath ??
      (effectiveDraft?.fileKey === selectedLines.id ? effectiveDraft.filePath : undefined))
    : undefined;
  const reconciled = reconcileDiffCommentRemapState({
    state: remapState,
    files,
    pendingFilePaths,
    sectionId,
    sectionTitle,
    reviewComments,
    draft: effectiveDraft
      ? { id: effectiveDraft.id, filePath: effectiveDraft.filePath, range: effectiveDraft.range }
      : null,
    selectedLines:
      selectedLines && selectedFilePath
        ? { id: selectedLines.id, filePath: selectedFilePath, range: selectedLines.range }
        : null,
  });

  if (reconciled.changed) {
    setRemapState(reconciled.state);
  }
  const activeDraftRange = effectiveDraft
    ? (reconciled.resolvedRangesById.get(effectiveDraft.id) ?? null)
    : null;
  if (
    effectiveDraft !== null &&
    matchedDraftFile &&
    (matchedDraftFile.fileKey !== effectiveDraft.fileKey ||
      !isSameSelectedLineRange(effectiveDraft.range, activeDraftRange))
  ) {
    setDraft({
      ...effectiveDraft,
      fileKey: matchedDraftFile.fileKey,
      range: activeDraftRange,
    });
  }
  const nextSelectedLines =
    effectiveDraft === null && draft !== null ? null : reconciled.nextSelectedLines;
  const selectedLinesChanged =
    (selectedLines === null) !== (nextSelectedLines === null) ||
    (selectedLines !== null &&
      nextSelectedLines !== null &&
      (selectedLines.id !== nextSelectedLines.id ||
        !isSameSelectedLineRange(selectedLines.range, nextSelectedLines.range)));
  if (selectedLinesChanged) {
    setSelectedLines(nextSelectedLines);
  }

  useEffect(() => {
    for (const updated of reconciled.storeUpdates) {
      addReviewComment(composerDraftTarget, updated, { appendReference: false });
    }
  }, [addReviewComment, composerDraftTarget, reconciled.storeUpdates]);

  const items: CodeViewDiffItem<DiffCommentAnnotationGroup>[] = files.map(
    ({ fileDiff, filePath, fileKey, fileVersion, collapsed }) => {
      let annotations = reviewComments
        .filter(
          (comment) =>
            comment.sectionId === sectionId &&
            comment.filePath === filePath &&
            (comment.fenceLanguage ?? "diff") === "diff",
        )
        .reduce<DiffCommentLineAnnotation[]>((list, comment) => {
          const range = reconciled.resolvedRangesById.get(comment.id) ?? null;
          if (!range) return list;
          const rebuilt = buildDiffReviewComment({
            id: comment.id,
            sectionId,
            sectionTitle,
            filePath,
            fileDiff,
            range,
            text: comment.text,
          });
          return appendAnnotationEntry(list, range, {
            id: comment.id,
            kind: "comment",
            range,
            rangeLabel: rebuilt?.rangeLabel ?? comment.rangeLabel,
            text: comment.text,
          });
        }, []);

      if (effectiveDraft && matchedDraftFile?.fileKey === fileKey && activeDraftRange !== null) {
        const draftComment = buildDiffReviewComment({
          id: effectiveDraft.id,
          sectionId,
          sectionTitle,
          filePath,
          fileDiff,
          range: activeDraftRange,
          text: "",
        });
        if (draftComment) {
          annotations = appendAnnotationEntry(annotations, activeDraftRange, {
            id: effectiveDraft.id,
            kind: "draft",
            range: activeDraftRange,
            rangeLabel: draftComment.rangeLabel,
            text: "",
          });
        }
      }

      return {
        id: fileKey,
        type: "diff",
        fileDiff,
        annotations,
        collapsed,
        version: fnv1a32(
          `${fileVersion}:${collapsed ? "1" : "0"}:${annotations
            .flatMap((annotation) =>
              annotation.metadata.entries.map((entry) => {
                const normalized = normalizeSelectedLineRange(entry.range);
                return `${annotation.side}:${annotation.lineNumber}:${normalized.side}:${normalized.start}:${normalized.endSide}:${normalized.end}:${entry.id}:${entry.rangeLabel}:${entry.text}`;
              }),
            )
            .join(":")}`,
        ),
      };
    },
  );

  const removeEntry = (entryId: string) => {
    setSelectedLines(null);
    if (effectiveDraft?.id === entryId) {
      setDraft(null);
      setDraftText("");
    } else {
      removeReviewComment(composerDraftTarget, entryId);
    }
  };

  const submitEntry = (entryId: string, text: string) => {
    if (!effectiveDraft || effectiveDraft.id !== entryId || !activeDraftRange) return;
    const file = matchedDraftFile ?? filesByPath.get(effectiveDraft.filePath);
    if (!file) return;
    const comment = buildDiffReviewComment({
      id: effectiveDraft.id,
      sectionId,
      sectionTitle,
      filePath: file.filePath,
      fileDiff: file.fileDiff,
      range: activeDraftRange,
      text,
    });
    if (comment) addReviewComment(composerDraftTarget, comment);
    setSelectedLines(null);
    setDraft(null);
    setDraftText("");
  };

  const beginComment = (range: SelectedLineRange | null, context: DiffSelectionContext) => {
    if (!range) return;
    const item = context.item;
    if (item.type !== "diff") return;
    const id = nextFileCommentId();
    const filePath = resolveFileDiffPath(item.fileDiff);
    const normalizedRange = normalizeSelectedLineRange(range);
    const comment = buildDiffReviewComment({
      id,
      sectionId,
      sectionTitle,
      filePath,
      fileDiff: item.fileDiff,
      range: normalizedRange,
      text: "",
    });
    if (!comment) return;
    setDraftText("");
    setSelectedLines({ id: item.id, range: normalizedRange });
    setDraft({
      id,
      fileKey: item.id,
      filePath,
      previousFilePath: resolveFileDiffPreviousPath(item.fileDiff),
      range: normalizedRange,
    });
  };

  return (
    <StyledDiffCodeView<DiffCommentAnnotationGroup>
      key={codeViewKey}
      {...(viewerRef ? { viewerRef } : {})}
      {...(onScroll ? { onScroll } : {})}
      {...(className ? { className } : {})}
      {...(unsafeCSSExtra ? { unsafeCSSExtra } : {})}
      {...(renderHeaderMetadata
        ? {
            renderHeaderMetadata: (item: CodeViewItem<DiffCommentAnnotationGroup>) =>
              item.type === "diff" ? renderHeaderMetadata(item.fileDiff) : null,
          }
        : {})}
      {...(renderCodeViewFooter ? { renderCodeViewFooter } : {})}
      items={items}
      selectedLines={selectedLines}
      onSelectedLinesChange={setSelectedLines}
      options={{
        ...options,
        enableGutterUtility: activeDraftRange === null,
        enableLineSelection: activeDraftRange === null,
        onGutterUtilityClick: beginComment,
        onItemCollapsedChange: (_item, nextItem) =>
          onFileCollapsedChange(nextItem.id, nextItem.collapsed === true),
      }}
      renderHeaderFilenameSuffix={(item) =>
        item.type === "diff" ? renderHeaderFilenameSuffix(item.fileDiff) : null
      }
      renderHeaderPrefix={(item) =>
        item.type === "diff"
          ? renderHeaderPrefix(item.fileDiff, item.id, item.collapsed === true)
          : null
      }
      renderAnnotation={(...[annotation]) => {
        const hasDraft = annotation.metadata.entries.some((entry) => entry.kind === "draft");
        return (
          <div className={hasDraft ? "py-1" : "divide-y divide-hairline border-y border-hairline"}>
            {annotation.metadata.entries.map((entry) => (
              <DiffCommentAnnotation
                key={entry.id}
                environmentId={environmentId}
                projectId={projectId}
                ownerKey={JSON.stringify([
                  environmentId,
                  composerDraftTarget,
                  codeViewKey,
                  entry.id,
                ])}
                kind={entry.kind}
                rangeLabel={entry.rangeLabel}
                text={entry.kind === "draft" ? draftText : entry.text}
                onTextChange={setDraftText}
                onCancel={() => removeEntry(entry.id)}
                onComment={(text) => submitEntry(entry.id, text)}
                onDelete={() => removeEntry(entry.id)}
              />
            ))}
          </div>
        );
      }}
    />
  );
}
