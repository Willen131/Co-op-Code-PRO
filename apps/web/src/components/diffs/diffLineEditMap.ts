import { parseDiffFromFile, type FileDiffMetadata, type SelectionSide } from "@pierre/diffs";

import { fnv1a32 } from "~/lib/diffRendering";

export interface LineEditHunk {
  /** 1-based line number in previous sequence (1..prevLength + 1). */
  readonly oldStart: number;
  readonly oldCount: number;
  /** 1-based line number in next sequence (1..nextLength + 1). */
  readonly newStart: number;
  readonly newCount: number;
}

export interface DiffSideSnapshot {
  readonly isPartial: boolean;
  /** 1-based line number -> line content with trailing newline removed. */
  readonly lines: ReadonlyMap<number, string>;
  /** Context lines: 1-based line number on this side -> counterpart on opposite side. */
  readonly counterpartByLine: ReadonlyMap<number, number>;
  /** Change-block lines: 1-based line number on this side -> peer on opposite side. */
  readonly changePeerByLine: ReadonlyMap<number, number>;
  readonly maxLine: number;
}

export interface FileDiffHunkBounds {
  readonly deletionStart: number;
  readonly deletionCount: number;
  readonly additionStart: number;
  readonly additionCount: number;
}

export interface FileDiffSnapshot {
  readonly fingerprint: string;
  readonly isPartial: boolean;
  readonly deletions: DiffSideSnapshot;
  readonly additions: DiffSideSnapshot;
  readonly hunks: ReadonlyArray<FileDiffHunkBounds>;
}

export type MappedLineResult =
  | { readonly status: "mapped"; readonly line: number; readonly edited: boolean }
  | { readonly status: "deleted"; readonly gapLine: number };

const MAX_MYERS_EDIT_DISTANCE = 1024;

function stripTrailingNewline(value: string): string {
  return value.endsWith("\n") ? value.slice(0, -1) : value;
}

function computeLineEditHunksFallback(
  prev: ReadonlyArray<string>,
  next: ReadonlyArray<string>,
  prefix: number,
): LineEditHunk[] {
  const prevText = prev.length > 0 ? `${prev.join("\n")}\n` : "";
  const nextText = next.length > 0 ? `${next.join("\n")}\n` : "";
  const parsed = parseDiffFromFile(
    { name: "remap.txt", contents: prevText },
    { name: "remap.txt", contents: nextText },
    { context: 0 },
  );
  const hunks: LineEditHunk[] = [];
  for (const hunk of parsed.hunks) {
    const oldStart =
      hunk.deletionCount === 0
        ? hunk.deletionStart === 0
          ? 1
          : hunk.deletionStart + 1
        : hunk.deletionStart;
    const newStart =
      hunk.additionCount === 0
        ? hunk.additionStart === 0
          ? 1
          : hunk.additionStart + 1
        : hunk.additionStart;
    hunks.push({
      oldStart: oldStart + prefix,
      oldCount: hunk.deletionCount,
      newStart: newStart + prefix,
      newCount: hunk.additionCount,
    });
  }
  return hunks;
}

/**
 * Computes minimal non-overlapping 1-based line edit hunks from `prev` to `next`.
 */
export function computeLineEditHunks(
  prev: ReadonlyArray<string>,
  next: ReadonlyArray<string>,
): LineEditHunk[] {
  let prefix = 0;
  const minLen = Math.min(prev.length, next.length);
  while (prefix < minLen && prev[prefix] === next[prefix]) {
    prefix += 1;
  }
  let suffix = 0;
  while (
    suffix < minLen - prefix &&
    prev[prev.length - 1 - suffix] === next[next.length - 1 - suffix]
  ) {
    suffix += 1;
  }
  const a = prev.slice(prefix, prev.length - suffix);
  const b = next.slice(prefix, next.length - suffix);
  const n = a.length;
  const m = b.length;
  if (n === 0 && m === 0) return [];
  if (n === 0 || m === 0) {
    return [{ oldStart: prefix + 1, oldCount: n, newStart: prefix + 1, newCount: m }];
  }
  return computeMyersHunks(a, b, prefix);
}

function computeMyersHunks(
  a: ReadonlyArray<string>,
  b: ReadonlyArray<string>,
  prefix: number,
): LineEditHunk[] {
  const n = a.length;
  const m = b.length;
  const maxD = Math.min(n + m, MAX_MYERS_EDIT_DISTANCE);
  const offset = maxD;
  const v = new Int32Array(2 * maxD + 1);
  const trace: Int32Array[] = [];
  let foundD = -1;

  for (let d = 0; d <= maxD; d += 1) {
    trace.push(v.slice());
    for (let k = -d; k <= d; k += 2) {
      const kIdx = k + offset;
      let x =
        k === -d || (k !== d && (v[kIdx - 1] ?? 0) < (v[kIdx + 1] ?? 0))
          ? (v[kIdx + 1] ?? 0)
          : (v[kIdx - 1] ?? 0) + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) {
        x += 1;
        y += 1;
      }
      v[kIdx] = x;
      if (x >= n && y >= m) {
        foundD = d;
        break;
      }
    }
    if (foundD >= 0) break;
  }

  if (foundD < 0) {
    return computeLineEditHunksFallback(a, b, prefix);
  }

  const ops: ("equal" | "delete" | "insert")[] = [];
  let x = n;
  let y = m;
  for (let d = foundD; d > 0; d -= 1) {
    const prevV = trace[d]!;
    const k = x - y;
    const kIdx = k + offset;
    const prevK =
      k === -d || (k !== d && (prevV[kIdx - 1] ?? 0) < (prevV[kIdx + 1] ?? 0)) ? k + 1 : k - 1;
    const prevX = prevV[prevK + offset] ?? 0;
    const prevY = prevX - prevK;
    while (x > prevX && y > prevY) {
      ops.push("equal");
      x -= 1;
      y -= 1;
    }
    if (x === prevX) {
      ops.push("insert");
      y -= 1;
    } else {
      ops.push("delete");
      x -= 1;
    }
  }
  while (x > 0 && y > 0) {
    ops.push("equal");
    x -= 1;
    y -= 1;
  }
  ops.reverse();

  const hunks: LineEditHunk[] = [];
  let oldPos = prefix + 1;
  let newPos = prefix + 1;
  let index = 0;
  while (index < ops.length) {
    if (ops[index] === "equal") {
      oldPos += 1;
      newPos += 1;
      index += 1;
      continue;
    }
    const oldStart = oldPos;
    const newStart = newPos;
    let oldCount = 0;
    let newCount = 0;
    while (index < ops.length && ops[index] !== "equal") {
      if (ops[index] === "delete") {
        oldCount += 1;
        oldPos += 1;
      } else {
        newCount += 1;
        newPos += 1;
      }
      index += 1;
    }
    hunks.push({ oldStart, oldCount, newStart, newCount });
  }
  return hunks;
}

function buildSideFingerprint(
  isPartial: boolean,
  lines: ReadonlyMap<number, string>,
  hunks: ReadonlyArray<FileDiffHunkBounds>,
): string {
  const parts: string[] = [isPartial ? "P" : "F"];
  for (const hunk of hunks) {
    parts.push(
      `${hunk.deletionStart},${hunk.deletionCount},${hunk.additionStart},${hunk.additionCount}`,
    );
  }
  for (const [lineNumber, text] of lines) {
    parts.push(`${lineNumber}:${text}`);
  }
  const joined = parts.join("\0");
  const primary = fnv1a32(joined).toString(36);
  const secondary = fnv1a32(joined, 0x9e3779b9, 0x85ebca6b).toString(36);
  return `${joined.length}:${primary}:${secondary}`;
}

export function buildFileDiffSnapshot(fileDiff: FileDiffMetadata): FileDiffSnapshot {
  const isPartial = fileDiff.isPartial;
  const delLines = new Map<number, string>();
  const addLines = new Map<number, string>();
  const delCounterpart = new Map<number, number>();
  const addCounterpart = new Map<number, number>();
  const delChangePeer = new Map<number, number>();
  const addChangePeer = new Map<number, number>();
  const hunks: FileDiffHunkBounds[] = [];

  let oldContextStart = 1;
  let newContextStart = 1;
  const fillContextGap = (oldStart: number, newStart: number, count: number) => {
    for (let offset = 0; offset < count; offset += 1) {
      const oldLine = oldStart + offset;
      const newLine = newStart + offset;
      const oldText = stripTrailingNewline(fileDiff.deletionLines[oldLine - 1] ?? "");
      const newText = stripTrailingNewline(fileDiff.additionLines[newLine - 1] ?? oldText);
      delLines.set(oldLine, oldText);
      addLines.set(newLine, newText);
      delCounterpart.set(oldLine, newLine);
      addCounterpart.set(newLine, oldLine);
    }
  };

  for (const hunk of fileDiff.hunks) {
    hunks.push({
      deletionStart: hunk.deletionStart,
      deletionCount: hunk.deletionCount,
      additionStart: hunk.additionStart,
      additionCount: hunk.additionCount,
    });
    if (!isPartial) {
      const oldHunkStart = hunk.deletionStart + (hunk.deletionCount === 0 ? 1 : 0);
      const newHunkStart = hunk.additionStart + (hunk.additionCount === 0 ? 1 : 0);
      const gapCount = Math.max(
        0,
        Math.min(oldHunkStart - oldContextStart, newHunkStart - newContextStart),
      );
      fillContextGap(oldContextStart, newContextStart, gapCount);
    }

    let oldLine = hunk.deletionStart;
    let newLine = hunk.additionStart;
    let delIdx = hunk.deletionLineIndex;
    let addIdx = hunk.additionLineIndex;

    for (const segment of hunk.hunkContent) {
      if (segment.type === "context") {
        for (let i = 0; i < segment.lines; i += 1) {
          const text = stripTrailingNewline(
            fileDiff.additionLines[addIdx] ?? fileDiff.deletionLines[delIdx] ?? "",
          );
          delLines.set(oldLine, text);
          addLines.set(newLine, text);
          delCounterpart.set(oldLine, newLine);
          addCounterpart.set(newLine, oldLine);
          oldLine += 1;
          newLine += 1;
          delIdx += 1;
          addIdx += 1;
        }
        continue;
      }

      const delStart = oldLine;
      const addStart = newLine;
      for (let i = 0; i < segment.deletions; i += 1) {
        delLines.set(oldLine, stripTrailingNewline(fileDiff.deletionLines[delIdx] ?? ""));
        oldLine += 1;
        delIdx += 1;
      }
      for (let i = 0; i < segment.additions; i += 1) {
        addLines.set(newLine, stripTrailingNewline(fileDiff.additionLines[addIdx] ?? ""));
        newLine += 1;
        addIdx += 1;
      }
      if (segment.deletions > 0 && segment.additions > 0) {
        for (let i = 0; i < segment.deletions; i += 1) {
          delChangePeer.set(delStart + i, addStart + Math.min(i, segment.additions - 1));
        }
        for (let i = 0; i < segment.additions; i += 1) {
          addChangePeer.set(addStart + i, delStart + Math.min(i, segment.deletions - 1));
        }
      }
    }

    oldContextStart = hunk.deletionStart + hunk.deletionCount + (hunk.deletionCount === 0 ? 1 : 0);
    newContextStart = hunk.additionStart + hunk.additionCount + (hunk.additionCount === 0 ? 1 : 0);
  }

  if (!isPartial) {
    const trailing = Math.max(
      0,
      Math.min(
        fileDiff.deletionLines.length - oldContextStart + 1,
        fileDiff.additionLines.length - newContextStart + 1,
      ),
    );
    fillContextGap(oldContextStart, newContextStart, trailing);
  }

  const maxOf = (map: ReadonlyMap<number, string>, fullLength: number) => {
    if (!isPartial) return fullLength;
    let max = 0;
    for (const key of map.keys()) {
      if (key > max) max = key;
    }
    return max;
  };
  const delMax = maxOf(delLines, fileDiff.deletionLines.length);
  const addMax = maxOf(addLines, fileDiff.additionLines.length);
  const delFp = buildSideFingerprint(isPartial, delLines, hunks);
  const addFp = buildSideFingerprint(isPartial, addLines, hunks);

  return {
    fingerprint: `${delFp}|${addFp}`,
    isPartial,
    deletions: {
      isPartial,
      lines: delLines,
      counterpartByLine: delCounterpart,
      changePeerByLine: delChangePeer,
      maxLine: delMax,
    },
    additions: {
      isPartial,
      lines: addLines,
      counterpartByLine: addCounterpart,
      changePeerByLine: addChangePeer,
      maxLine: addMax,
    },
    hunks,
  };
}

function hunkOldSpan(hunk: FileDiffHunkBounds): { start: number; end: number } {
  const start =
    hunk.deletionCount === 0
      ? hunk.deletionStart === 0
        ? 1
        : hunk.deletionStart + 1
      : hunk.deletionStart;
  return { start, end: start + hunk.deletionCount };
}

function mapOldBoundaryToNew(
  snapshot: FileDiffSnapshot,
  oldBoundary: number,
  boundaryKind: "start" | "end",
): number {
  let delta = 0;
  for (const hunk of snapshot.hunks) {
    const span = hunkOldSpan(hunk);
    const before =
      span.end < oldBoundary ||
      (span.end === oldBoundary && (boundaryKind === "end" || span.start < span.end));
    if (!before) break;
    delta += hunk.additionCount - hunk.deletionCount;
  }
  return oldBoundary + delta;
}

function newLineToOldLineOutsideHunks(snapshot: FileDiffSnapshot, newLine: number): number {
  let delta = 0;
  for (const hunk of snapshot.hunks) {
    const newStart =
      hunk.additionCount === 0
        ? hunk.additionStart === 0
          ? 1
          : hunk.additionStart + 1
        : hunk.additionStart;
    if (newStart + hunk.additionCount <= newLine) {
      delta += hunk.additionCount - hunk.deletionCount;
      continue;
    }
    break;
  }
  return newLine - delta;
}

function basesCompatible(prev: FileDiffSnapshot, next: FileDiffSnapshot): boolean {
  for (const [lineNumber, text] of prev.deletions.lines) {
    const other = next.deletions.lines.get(lineNumber);
    if (other !== undefined && other !== text) return false;
  }
  return true;
}

function denseLinesFromSide(side: DiffSideSnapshot): string[] {
  const lines: string[] = [];
  for (let line = 1; line <= side.maxLine; line += 1) {
    lines.push(side.lines.get(line) ?? "");
  }
  return lines;
}

function computeSparseDirectEditHunks(
  prevSide: DiffSideSnapshot,
  nextSide: DiffSideSnapshot,
): LineEditHunk[] {
  const prevEntries = [...prevSide.lines.entries()].sort((a, b) => a[0] - b[0]);
  const nextEntries = [...nextSide.lines.entries()].sort((a, b) => a[0] - b[0]);
  if (prevEntries.length === 0 && nextEntries.length === 0) return [];
  const raw = computeLineEditHunks(
    prevEntries.map(([, text]) => text),
    nextEntries.map(([, text]) => text),
  );
  const hunks: LineEditHunk[] = [];
  const firstPrevLine = prevEntries[0]?.[0];
  const firstNextLine = nextEntries[0]?.[0];
  if (
    firstPrevLine !== undefined &&
    firstNextLine !== undefined &&
    firstPrevLine !== firstNextLine
  ) {
    const initialDelta = firstNextLine - firstPrevLine;
    if (initialDelta > 0) {
      hunks.push({ oldStart: 1, oldCount: 0, newStart: 1, newCount: initialDelta });
    } else {
      hunks.push({ oldStart: 1, oldCount: -initialDelta, newStart: 1, newCount: 0 });
    }
  }
  for (const hunk of raw) {
    const oldStart =
      hunk.oldStart <= prevEntries.length
        ? prevEntries[hunk.oldStart - 1]![0]
        : (prevEntries.at(-1)?.[0] ?? 0) + 1;
    const newStart =
      hunk.newStart <= nextEntries.length
        ? nextEntries[hunk.newStart - 1]![0]
        : (nextEntries.at(-1)?.[0] ?? 0) + 1;
    hunks.push({
      oldStart,
      oldCount: hunk.oldCount,
      newStart,
      newCount: hunk.newCount,
    });
  }
  return hunks;
}

function computePartialAdditionsEditHunks(
  prev: FileDiffSnapshot,
  next: FileDiffSnapshot,
): LineEditHunk[] {
  const spans = [...prev.hunks, ...next.hunks]
    .map(hunkOldSpan)
    .sort((a, b) => a.start - b.start || a.end - b.end);
  if (spans.length === 0) return [];

  const merged: { start: number; end: number }[] = [];
  for (const span of spans) {
    const last = merged.at(-1);
    if (!last || span.start > last.end) {
      merged.push({ ...span });
    } else if (span.end > last.end) {
      last.end = span.end;
    }
  }

  const allHunks: LineEditHunk[] = [];
  for (const interval of merged) {
    const prevNewStart = mapOldBoundaryToNew(prev, interval.start, "start");
    const prevNewEnd = mapOldBoundaryToNew(prev, interval.end, "end");
    const nextNewStart = mapOldBoundaryToNew(next, interval.start, "start");
    const nextNewEnd = mapOldBoundaryToNew(next, interval.end, "end");

    const prevLines: string[] = [];
    for (let line = prevNewStart; line < prevNewEnd; line += 1) {
      const known = prev.additions.lines.get(line);
      if (known !== undefined) {
        prevLines.push(known);
      } else {
        const oldLine = newLineToOldLineOutsideHunks(prev, line);
        prevLines.push(next.deletions.lines.get(oldLine) ?? `\0gap:${oldLine}`);
      }
    }

    const nextLines: string[] = [];
    for (let line = nextNewStart; line < nextNewEnd; line += 1) {
      const known = next.additions.lines.get(line);
      if (known !== undefined) {
        nextLines.push(known);
      } else {
        const oldLine = newLineToOldLineOutsideHunks(next, line);
        nextLines.push(prev.deletions.lines.get(oldLine) ?? `\0gap:${oldLine}`);
      }
    }

    const localHunks = computeLineEditHunks(prevLines, nextLines);
    for (const hunk of localHunks) {
      allHunks.push({
        oldStart: prevNewStart + hunk.oldStart - 1,
        oldCount: hunk.oldCount,
        newStart: nextNewStart + hunk.newStart - 1,
        newCount: hunk.newCount,
      });
    }
  }
  return allHunks;
}

export function computeSideEditHunks(
  prev: FileDiffSnapshot,
  next: FileDiffSnapshot,
  side: SelectionSide,
): LineEditHunk[] {
  if (prev.fingerprint === next.fingerprint) return [];
  if (!prev.isPartial && !next.isPartial) {
    return computeLineEditHunks(denseLinesFromSide(prev[side]), denseLinesFromSide(next[side]));
  }
  if (side === "additions" && basesCompatible(prev, next)) {
    return computePartialAdditionsEditHunks(prev, next);
  }
  if (side === "deletions" && basesCompatible(prev, next)) {
    return [];
  }
  return computeSparseDirectEditHunks(prev[side], next[side]);
}

export function mapLineThroughHunks(
  line: number,
  hunks: ReadonlyArray<LineEditHunk>,
): MappedLineResult {
  let cumulativeDelta = 0;
  for (const hunk of hunks) {
    if (line < hunk.oldStart) {
      return { status: "mapped", line: line + cumulativeDelta, edited: false };
    }
    if (hunk.oldCount === 0) {
      cumulativeDelta += hunk.newCount;
      continue;
    }
    if (line >= hunk.oldStart + hunk.oldCount) {
      cumulativeDelta += hunk.newCount - hunk.oldCount;
      continue;
    }
    if (hunk.newCount === 0) {
      return { status: "deleted", gapLine: hunk.newStart };
    }
    const offset = Math.min(line - hunk.oldStart, hunk.newCount - 1);
    return { status: "mapped", line: hunk.newStart + offset, edited: true };
  }
  return { status: "mapped", line: line + cumulativeDelta, edited: false };
}
