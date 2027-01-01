import type { FileDiffMetadata, SelectedLineRange, SelectionSide } from "@pierre/diffs";

import {
  buildDiffReviewComment,
  restoreDiffReviewCommentRange,
  type ReviewCommentContext,
} from "~/reviewCommentContext";

import {
  buildFileDiffSnapshot,
  computeSideEditHunks,
  mapLineThroughHunks,
  type FileDiffSnapshot,
  type LineEditHunk,
} from "./diffLineEditMap";

export type DiffCommentRemapStatus = "unchanged" | "remapped" | "side-switched" | "deleted";

export interface DetachedCommentAnchor {
  readonly side: SelectionSide;
  /** 1-based line slot in the current diff where the deleted lines used to sit. */
  readonly gapLine: number;
  readonly deletedLines: ReadonlyArray<string>;
  readonly reversed: boolean;
}

export interface RemappedRangeResult {
  readonly status: DiffCommentRemapStatus;
  readonly range: SelectedLineRange | null;
  readonly detachedAnchor?: DetachedCommentAnchor;
}

export interface TrackedCommentState {
  readonly filePath: string;
  readonly range: SelectedLineRange | null;
  readonly detachedAnchor?: DetachedCommentAnchor | undefined;
  readonly revisionRanges: ReadonlyMap<string, SelectedLineRange>;
}

export interface DiffCommentRemapState {
  readonly snapshotsByFilePath: ReadonlyMap<string, FileDiffSnapshot>;
  readonly commentsById: ReadonlyMap<string, TrackedCommentState>;
}

const MAX_REVISION_HISTORY = 32;

export function createDiffCommentRemapState(): DiffCommentRemapState {
  return {
    snapshotsByFilePath: new Map(),
    commentsById: new Map(),
  };
}

export function normalizeSelectedLineRange(range: SelectedLineRange): {
  readonly start: number;
  readonly side: SelectionSide;
  readonly end: number;
  readonly endSide: SelectionSide;
} {
  const side = range.side ?? "additions";
  const endSide = range.endSide ?? side;
  return { start: range.start, side, end: range.end, endSide };
}

export function isSameSelectedLineRange(
  left: SelectedLineRange | null | undefined,
  right: SelectedLineRange | null | undefined,
): boolean {
  if (left === right) return true;
  if (!left || !right) return false;
  const a = normalizeSelectedLineRange(left);
  const b = normalizeSelectedLineRange(right);
  return a.start === b.start && a.side === b.side && a.end === b.end && a.endSide === b.endSide;
}

function isRangeValidInSnapshot(snapshot: FileDiffSnapshot, range: SelectedLineRange): boolean {
  const normalized = normalizeSelectedLineRange(range);
  return (
    snapshot[normalized.side].lines.has(normalized.start) &&
    snapshot[normalized.endSide].lines.has(normalized.end)
  );
}

function recordRevisionRange(
  history: ReadonlyMap<string, SelectedLineRange>,
  fingerprint: string,
  range: SelectedLineRange,
): ReadonlyMap<string, SelectedLineRange> {
  const normalized = normalizeSelectedLineRange(range);
  const existing = history.get(fingerprint);
  if (existing && isSameSelectedLineRange(existing, normalized)) {
    return history;
  }
  const next = new Map(history);
  next.delete(fingerprint);
  next.set(fingerprint, normalized);
  while (next.size > MAX_REVISION_HISTORY) {
    const oldest = next.keys().next().value;
    if (oldest === undefined) break;
    next.delete(oldest);
  }
  return next;
}

function oppositeSide(side: SelectionSide): SelectionSide {
  return side === "additions" ? "deletions" : "additions";
}

function collectDeletedLines(
  snapshot: FileDiffSnapshot,
  side: SelectionSide,
  lo: number,
  hi: number,
): string[] {
  const lines: string[] = [];
  for (let line = lo; line <= hi; line += 1) {
    const text = snapshot[side].lines.get(line);
    if (text !== undefined) lines.push(text);
  }
  return lines;
}

function mapGapLine(gapLine: number, hunks: ReadonlyArray<LineEditHunk>): number {
  let delta = 0;
  for (const hunk of hunks) {
    if (gapLine < hunk.oldStart) return Math.max(1, gapLine + delta);
    if (hunk.oldCount === 0) {
      delta += hunk.newCount;
      continue;
    }
    if (gapLine >= hunk.oldStart + hunk.oldCount) {
      delta += hunk.newCount - hunk.oldCount;
      continue;
    }
    return Math.max(1, hunk.newStart);
  }
  return Math.max(1, gapLine + delta);
}

function findSequenceInSide(
  snapshot: FileDiffSnapshot,
  side: SelectionSide,
  sequence: ReadonlyArray<string>,
  startLine: number,
  endLine: number,
): number | null {
  if (sequence.length === 0) return null;
  for (let candidate = startLine; candidate <= endLine - sequence.length + 1; candidate += 1) {
    let matched = true;
    for (let offset = 0; offset < sequence.length; offset += 1) {
      if (snapshot[side].lines.get(candidate + offset) !== sequence[offset]) {
        matched = false;
        break;
      }
    }
    if (matched) return candidate;
  }
  return null;
}

function fallbackCounterpartRange(
  prevSnapshot: FileDiffSnapshot,
  nextSnapshot: FileDiffSnapshot,
  side: SelectionSide,
  lo: number,
  hi: number,
  reversed: boolean,
): RemappedRangeResult | null {
  const otherSide = oppositeSide(side);
  const otherHunks = computeSideEditHunks(prevSnapshot, nextSnapshot, otherSide);
  const mappedOther: number[] = [];
  for (let line = lo; line <= hi; line += 1) {
    const counterpart = prevSnapshot[side].counterpartByLine.get(line);
    if (counterpart === undefined) continue;
    const mapped = mapLineThroughHunks(counterpart, otherHunks);
    if (mapped.status === "mapped" && nextSnapshot[otherSide].lines.has(mapped.line)) {
      mappedOther.push(mapped.line);
    }
  }
  if (mappedOther.length === 0) return null;
  const nextLo = Math.min(...mappedOther);
  const nextHi = Math.max(...mappedOther);
  return {
    status: "side-switched",
    range: {
      start: reversed ? nextHi : nextLo,
      side: otherSide,
      end: reversed ? nextLo : nextHi,
      endSide: otherSide,
    },
  };
}

export function remapDiffCommentRange(
  prevSnapshot: FileDiffSnapshot,
  nextSnapshot: FileDiffSnapshot,
  range: SelectedLineRange,
): RemappedRangeResult {
  const normalized = normalizeSelectedLineRange(range);
  if (prevSnapshot.fingerprint === nextSnapshot.fingerprint) {
    return isRangeValidInSnapshot(nextSnapshot, normalized)
      ? { status: "unchanged", range: normalized }
      : { status: "deleted", range: null };
  }

  if (normalized.side === normalized.endSide) {
    const side = normalized.side;
    const reversed = normalized.start > normalized.end;
    const lo = Math.min(normalized.start, normalized.end);
    const hi = Math.max(normalized.start, normalized.end);
    const hunks = computeSideEditHunks(prevSnapshot, nextSnapshot, side);
    const mappedLines: number[] = [];
    let anyEdited = false;
    let firstGapLine: number | null = null;

    for (let line = lo; line <= hi; line += 1) {
      const mapped = mapLineThroughHunks(line, hunks);
      if (mapped.status === "deleted") {
        firstGapLine ??= mapped.gapLine;
        continue;
      }
      if (nextSnapshot[side].lines.has(mapped.line)) {
        mappedLines.push(mapped.line);
        if (mapped.edited) anyEdited = true;
      } else {
        firstGapLine ??= mapped.line;
      }
    }

    if (mappedLines.length > 0) {
      const nextLo = Math.min(...mappedLines);
      const nextHi = Math.max(...mappedLines);
      const nextRange: SelectedLineRange = {
        start: reversed ? nextHi : nextLo,
        side,
        end: reversed ? nextLo : nextHi,
        endSide: side,
      };
      const unchanged = !anyEdited && isSameSelectedLineRange(normalized, nextRange);
      return { status: unchanged ? "unchanged" : "remapped", range: nextRange };
    }

    const counterpartFallback = fallbackCounterpartRange(
      prevSnapshot,
      nextSnapshot,
      side,
      lo,
      hi,
      reversed,
    );
    if (counterpartFallback) return counterpartFallback;

    return {
      status: "deleted",
      range: null,
      detachedAnchor: {
        side,
        gapLine: Math.max(1, firstGapLine ?? mapGapLine(lo, hunks)),
        deletedLines: collectDeletedLines(prevSnapshot, side, lo, hi),
        reversed,
      },
    };
  }

  const startHunks = computeSideEditHunks(prevSnapshot, nextSnapshot, normalized.side);
  const endHunks = computeSideEditHunks(prevSnapshot, nextSnapshot, normalized.endSide);
  const mappedStart = mapLineThroughHunks(normalized.start, startHunks);
  const mappedEnd = mapLineThroughHunks(normalized.end, endHunks);
  const startAlive =
    mappedStart.status === "mapped" && nextSnapshot[normalized.side].lines.has(mappedStart.line);
  const endAlive =
    mappedEnd.status === "mapped" && nextSnapshot[normalized.endSide].lines.has(mappedEnd.line);

  if (startAlive && endAlive) {
    const nextRange: SelectedLineRange = {
      start: mappedStart.line,
      side: normalized.side,
      end: mappedEnd.line,
      endSide: normalized.endSide,
    };
    const unchanged =
      !mappedStart.edited && !mappedEnd.edited && isSameSelectedLineRange(normalized, nextRange);
    return { status: unchanged ? "unchanged" : "remapped", range: nextRange };
  }
  if (endAlive) {
    return {
      status: "remapped",
      range: {
        start: mappedEnd.line,
        side: normalized.endSide,
        end: mappedEnd.line,
        endSide: normalized.endSide,
      },
    };
  }
  if (startAlive) {
    return {
      status: "remapped",
      range: {
        start: mappedStart.line,
        side: normalized.side,
        end: mappedStart.line,
        endSide: normalized.side,
      },
    };
  }
  return {
    status: "deleted",
    range: null,
    detachedAnchor: {
      side: normalized.endSide,
      gapLine: Math.max(
        1,
        mappedEnd.status === "deleted" ? mappedEnd.gapLine : mapGapLine(normalized.end, endHunks),
      ),
      deletedLines: collectDeletedLines(
        prevSnapshot,
        normalized.endSide,
        normalized.end,
        normalized.end,
      ),
      reversed: false,
    },
  };
}

export function remapDetachedCommentAnchor(
  prevSnapshot: FileDiffSnapshot,
  nextSnapshot: FileDiffSnapshot,
  anchor: DetachedCommentAnchor,
): RemappedRangeResult {
  if (prevSnapshot.fingerprint === nextSnapshot.fingerprint) {
    return { status: "deleted", range: null, detachedAnchor: anchor };
  }
  const hunks = computeSideEditHunks(prevSnapshot, nextSnapshot, anchor.side);
  const nextGapLine = mapGapLine(anchor.gapLine, hunks);

  if (anchor.deletedLines.length > 0) {
    for (const hunk of hunks) {
      if (hunk.newCount < anchor.deletedLines.length) continue;
      const nearGap =
        anchor.gapLine >= hunk.oldStart - 1 && anchor.gapLine <= hunk.oldStart + hunk.oldCount + 1;
      if (!nearGap) continue;
      const matchStart = findSequenceInSide(
        nextSnapshot,
        anchor.side,
        anchor.deletedLines,
        hunk.newStart,
        hunk.newStart + hunk.newCount - 1,
      );
      if (matchStart !== null) {
        const matchEnd = matchStart + anchor.deletedLines.length - 1;
        return {
          status: "remapped",
          range: {
            start: anchor.reversed ? matchEnd : matchStart,
            side: anchor.side,
            end: anchor.reversed ? matchStart : matchEnd,
            endSide: anchor.side,
          },
        };
      }
    }

    const directMatch = findSequenceInSide(
      nextSnapshot,
      anchor.side,
      anchor.deletedLines,
      Math.max(1, nextGapLine - 1),
      nextGapLine + anchor.deletedLines.length,
    );
    if (directMatch !== null) {
      const matchEnd = directMatch + anchor.deletedLines.length - 1;
      return {
        status: "remapped",
        range: {
          start: anchor.reversed ? matchEnd : directMatch,
          side: anchor.side,
          end: anchor.reversed ? directMatch : matchEnd,
          endSide: anchor.side,
        },
      };
    }
  }

  return {
    status: "deleted",
    range: null,
    detachedAnchor: {
      ...anchor,
      gapLine: nextGapLine,
    },
  };
}

function mapEndpointToOppositeSide(
  snapshot: FileDiffSnapshot,
  lineNumber: number,
  fromSide: SelectionSide,
): number | null {
  const sideSnapshot = snapshot[fromSide];
  const counterpart = sideSnapshot.counterpartByLine.get(lineNumber);
  if (counterpart !== undefined && snapshot[oppositeSide(fromSide)].lines.has(counterpart)) {
    return counterpart;
  }
  const peer = sideSnapshot.changePeerByLine.get(lineNumber);
  if (peer !== undefined && snapshot[oppositeSide(fromSide)].lines.has(peer)) {
    return peer;
  }
  return null;
}

/**
 * Switches a diff comment line range between the left (`deletions`) and right (`additions`) sides,
 * respecting line-number offsets on context lines and paired change blocks.
 */
export function switchDiffCommentRangeSide(
  fileDiff: FileDiffMetadata,
  range: SelectedLineRange,
  targetSide?: SelectionSide,
): SelectedLineRange | null {
  const normalized = normalizeSelectedLineRange(range);
  const nextSide = targetSide ?? oppositeSide(normalized.endSide);
  const snapshot = buildFileDiffSnapshot(fileDiff);

  const nextStart =
    normalized.side === nextSide
      ? snapshot[nextSide].lines.has(normalized.start)
        ? normalized.start
        : null
      : mapEndpointToOppositeSide(snapshot, normalized.start, normalized.side);
  const nextEnd =
    normalized.endSide === nextSide
      ? snapshot[nextSide].lines.has(normalized.end)
        ? normalized.end
        : null
      : mapEndpointToOppositeSide(snapshot, normalized.end, normalized.endSide);

  if (nextStart === null || nextEnd === null) return null;
  return {
    start: nextStart,
    side: nextSide,
    end: nextEnd,
    endSide: nextSide,
  };
}

export interface ReconcileDiffCommentRemapInput {
  readonly state: DiffCommentRemapState;
  readonly files: ReadonlyArray<{
    readonly fileDiff: FileDiffMetadata;
    readonly filePath: string;
    readonly fileKey: string;
  }>;
  readonly pendingFilePaths: ReadonlySet<string>;
  readonly sectionId: string;
  readonly sectionTitle: string;
  readonly reviewComments: ReadonlyArray<ReviewCommentContext>;
  readonly draft: {
    readonly id: string;
    readonly filePath: string;
    readonly range: SelectedLineRange | null;
  } | null;
  readonly selectedLines: {
    readonly id: string;
    readonly filePath: string;
    readonly range: SelectedLineRange;
  } | null;
}

export interface ReconcileDiffCommentRemapResult {
  readonly state: DiffCommentRemapState;
  readonly changed: boolean;
  readonly resolvedRangesById: ReadonlyMap<string, SelectedLineRange | null>;
  readonly storeUpdates: ReadonlyArray<ReviewCommentContext>;
  readonly nextSelectedLines: { readonly id: string; readonly range: SelectedLineRange } | null;
}

function commentNeedsStoreSync(
  current: ReviewCommentContext,
  rebuilt: ReviewCommentContext,
): boolean {
  return (
    current.startIndex !== rebuilt.startIndex ||
    current.endIndex !== rebuilt.endIndex ||
    current.rangeLabel !== rebuilt.rangeLabel ||
    current.diff !== rebuilt.diff ||
    !isSameSelectedLineRange(current.selection, rebuilt.selection)
  );
}

function advanceTrackedComment(
  tracked: TrackedCommentState,
  prevSnapshot: FileDiffSnapshot,
  nextSnapshot: FileDiffSnapshot,
): TrackedCommentState {
  const restoredFromHistory = tracked.revisionRanges.get(nextSnapshot.fingerprint);
  if (restoredFromHistory && isRangeValidInSnapshot(nextSnapshot, restoredFromHistory)) {
    return {
      filePath: tracked.filePath,
      range: restoredFromHistory,
      detachedAnchor: undefined,
      revisionRanges: recordRevisionRange(
        tracked.revisionRanges,
        nextSnapshot.fingerprint,
        restoredFromHistory,
      ),
    };
  }
  const remapped =
    tracked.range !== null
      ? remapDiffCommentRange(prevSnapshot, nextSnapshot, tracked.range)
      : tracked.detachedAnchor !== undefined
        ? remapDetachedCommentAnchor(prevSnapshot, nextSnapshot, tracked.detachedAnchor)
        : ({ status: "deleted", range: null } satisfies RemappedRangeResult);
  return {
    filePath: tracked.filePath,
    range: remapped.range,
    detachedAnchor: remapped.detachedAnchor,
    revisionRanges:
      remapped.range !== null
        ? recordRevisionRange(tracked.revisionRanges, nextSnapshot.fingerprint, remapped.range)
        : tracked.revisionRanges,
  };
}

export function reconcileDiffCommentRemapState(
  input: ReconcileDiffCommentRemapInput,
): ReconcileDiffCommentRemapResult {
  const filesByPath = new Map(input.files.map((file) => [file.filePath, file]));
  const nextSnapshots = new Map<string, FileDiffSnapshot>();
  const currentSnapshotsByPath = new Map<string, FileDiffSnapshot>();
  let snapshotsChanged = false;

  for (const file of input.files) {
    const nextSnapshot = buildFileDiffSnapshot(file.fileDiff);
    currentSnapshotsByPath.set(file.filePath, nextSnapshot);
    nextSnapshots.set(file.filePath, nextSnapshot);
    const prev = input.state.snapshotsByFilePath.get(file.filePath);
    if (!prev || prev.fingerprint !== nextSnapshot.fingerprint) {
      snapshotsChanged = true;
    }
  }
  for (const [filePath, snapshot] of input.state.snapshotsByFilePath) {
    if (nextSnapshots.has(filePath)) continue;
    if (input.pendingFilePaths.has(filePath)) {
      nextSnapshots.set(filePath, snapshot);
    } else {
      snapshotsChanged = true;
    }
  }

  const activeComments = input.reviewComments.filter(
    (comment) =>
      comment.sectionId === input.sectionId && (comment.fenceLanguage ?? "diff") === "diff",
  );
  const nextComments = new Map<string, TrackedCommentState>();
  const resolvedRangesById = new Map<string, SelectedLineRange | null>();
  const storeUpdates: ReviewCommentContext[] = [];
  let commentsChanged = false;

  const trackEntry = (
    id: string,
    filePath: string,
    initialRange: () => SelectedLineRange | null,
  ): TrackedCommentState | null => {
    const existing = input.state.commentsById.get(id);
    const prevSnapshot = input.state.snapshotsByFilePath.get(filePath);
    const nextSnapshot = currentSnapshotsByPath.get(filePath);

    if (!nextSnapshot) {
      if (existing) {
        nextComments.set(id, existing);
        resolvedRangesById.set(id, existing.range);
        return existing;
      }
      return null;
    }

    let nextTracked: TrackedCommentState;
    if (!existing || existing.filePath !== filePath) {
      const range = initialRange();
      const validRange = range && isRangeValidInSnapshot(nextSnapshot, range) ? range : null;
      nextTracked = {
        filePath,
        range: validRange,
        detachedAnchor: undefined,
        revisionRanges: validRange
          ? recordRevisionRange(new Map(), nextSnapshot.fingerprint, validRange)
          : new Map(),
      };
      commentsChanged = true;
    } else if (prevSnapshot && prevSnapshot.fingerprint !== nextSnapshot.fingerprint) {
      nextTracked = advanceTrackedComment(existing, prevSnapshot, nextSnapshot);
      commentsChanged = true;
    } else {
      nextTracked = existing;
    }

    nextComments.set(id, nextTracked);
    resolvedRangesById.set(id, nextTracked.range);
    return nextTracked;
  };

  for (const comment of activeComments) {
    const file = filesByPath.get(comment.filePath);
    const tracked = trackEntry(comment.id, comment.filePath, () =>
      file ? restoreDiffReviewCommentRange(file.fileDiff, comment) : (comment.selection ?? null),
    );
    if (file && tracked?.range) {
      const rebuilt = buildDiffReviewComment({
        id: comment.id,
        sectionId: input.sectionId,
        sectionTitle: input.sectionTitle,
        filePath: file.filePath,
        fileDiff: file.fileDiff,
        range: tracked.range,
        text: comment.text,
      });
      if (rebuilt && commentNeedsStoreSync(comment, rebuilt)) {
        storeUpdates.push(rebuilt);
      }
    }
  }

  if (input.draft) {
    trackEntry(input.draft.id, input.draft.filePath, () => input.draft?.range ?? null);
  }

  if (nextComments.size !== input.state.commentsById.size) {
    commentsChanged = true;
  }

  let nextSelectedLines: { readonly id: string; readonly range: SelectedLineRange } | null =
    input.selectedLines ? { id: input.selectedLines.id, range: input.selectedLines.range } : null;

  if (input.draft) {
    const draftFile = filesByPath.get(input.draft.filePath);
    const draftRange = resolvedRangesById.get(input.draft.id) ?? null;
    if (draftFile) {
      nextSelectedLines = draftRange ? { id: draftFile.fileKey, range: draftRange } : null;
    }
  } else if (input.selectedLines) {
    const selectedFile = filesByPath.get(input.selectedLines.filePath);
    const prevSnapshot = input.state.snapshotsByFilePath.get(input.selectedLines.filePath);
    const nextSnapshot = currentSnapshotsByPath.get(input.selectedLines.filePath);
    if (
      selectedFile &&
      prevSnapshot &&
      nextSnapshot &&
      prevSnapshot.fingerprint !== nextSnapshot.fingerprint
    ) {
      const remapped = remapDiffCommentRange(prevSnapshot, nextSnapshot, input.selectedLines.range);
      nextSelectedLines = remapped.range
        ? { id: selectedFile.fileKey, range: remapped.range }
        : null;
    }
  }

  const changed = snapshotsChanged || commentsChanged;
  return {
    state: changed
      ? { snapshotsByFilePath: nextSnapshots, commentsById: nextComments }
      : input.state,
    changed,
    resolvedRangesById,
    storeUpdates,
    nextSelectedLines,
  };
}
