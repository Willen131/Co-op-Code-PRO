import {
  retainedTerminalHistory,
  TERMINAL_SEQUENCE_GROUND,
  terminalSequenceEnd,
  terminalSequenceStateAfter,
} from "@coop-code/contracts";

export interface TerminalOutputChunk {
  readonly startOffset: number;
  readonly data: string;
  readonly byteLength: number;
}

export interface TerminalOutputState {
  readonly generation: number;
  readonly chunks: ReadonlyArray<TerminalOutputChunk>;
  readonly retainedBytes: number;
  readonly resetVersion: number;
  readonly nextOffset: number;
  // The terminal parser's state at the first retained code unit. Trimming can cut a control
  // sequence, and a replay has to skip the rest of it instead of printing it.
  readonly sequenceState: number;
  /** Chunks before this offset are replayed to emulators but are no longer displayed text. */
  readonly textStartOffset: number;
}

export interface TerminalOutputCursor {
  readonly generation: number;
  readonly resetVersion: number;
  readonly offset: number;
  // The cut control sequence still open at `offset`, which the reader's terminal never entered.
  readonly sequenceState: number;
}

export const INITIAL_TERMINAL_OUTPUT_CURSOR = Object.freeze<TerminalOutputCursor>({
  generation: -1,
  resetVersion: -1,
  offset: 0,
  sequenceState: TERMINAL_SEQUENCE_GROUND,
});

export type TerminalOutputUpdate =
  | {
      readonly type: "none";
      readonly cursor: TerminalOutputCursor;
    }
  | {
      readonly type: "reset";
      readonly data: string;
      readonly cursor: TerminalOutputCursor;
    }
  | {
      readonly type: "append";
      readonly cursor: TerminalOutputCursor;
      readonly data: string;
    };

const DEFAULT_TERMINAL_CHUNK_BYTES = 16 * 1024;
const SMALL_CHUNK_COALESCE_BYTES = 4 * 1024;
const MAX_TERMINAL_OUTPUT_CHUNKS = 1_024;

export const EMPTY_TERMINAL_OUTPUT_STATE = Object.freeze<TerminalOutputState>({
  generation: 0,
  chunks: Object.freeze([]),
  retainedBytes: 0,
  resetVersion: 0,
  nextOffset: 0,
  sequenceState: TERMINAL_SEQUENCE_GROUND,
  textStartOffset: 0,
});

interface Utf8Chunk {
  readonly data: string;
  readonly byteLength: number;
}

function utf8ByteLength(data: string): number {
  let bytes = 0;
  for (let index = 0; index < data.length; index += 1) {
    const code = data.charCodeAt(index);
    if (code <= 0x7f) {
      bytes += 1;
    } else if (code <= 0x7ff) {
      bytes += 2;
    } else if (code >= 0xd800 && code <= 0xdbff && index + 1 < data.length) {
      const next = data.charCodeAt(index + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        bytes += 4;
        index += 1;
      } else {
        bytes += 3;
      }
    } else {
      bytes += 3;
    }
  }
  return bytes;
}

function splitStringByUtf8Bytes(data: string, maxBytes: number): ReadonlyArray<Utf8Chunk> {
  if (data.length === 0) return [];
  // Every UTF-16 code unit encodes to at most 3 UTF-8 bytes (surrogate pairs take 4 bytes / 2 units).
  if (data.length * 3 <= maxBytes) {
    return [{ data, byteLength: utf8ByteLength(data) }];
  }

  const chunks: Utf8Chunk[] = [];
  let chunkStart = 0;
  let chunkBytes = 0;
  let index = 0;
  while (index < data.length) {
    const code = data.charCodeAt(index);
    let charBytes = 3;
    let codeUnits = 1;
    if (code <= 0x7f) {
      charBytes = 1;
    } else if (code <= 0x7ff) {
      charBytes = 2;
    } else if (code >= 0xd800 && code <= 0xdbff && index + 1 < data.length) {
      const next = data.charCodeAt(index + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        charBytes = 4;
        codeUnits = 2;
      }
    }
    // A degenerate budget smaller than one code point still has to advance by that code point.
    if (chunkBytes > 0 && chunkBytes + charBytes > maxBytes) {
      chunks.push({ data: data.slice(chunkStart, index), byteLength: chunkBytes });
      chunkStart = index;
      chunkBytes = 0;
    }
    chunkBytes += charBytes;
    index += codeUnits;
  }

  if (chunkStart === 0) {
    return [{ data, byteLength: chunkBytes }];
  }
  chunks.push({ data: data.slice(chunkStart), byteLength: chunkBytes });
  return chunks;
}

function splitOutputChunks(
  data: string,
  firstOffset: number,
  maxChunkBytes = DEFAULT_TERMINAL_CHUNK_BYTES,
): {
  readonly chunks: ReadonlyArray<TerminalOutputChunk>;
  readonly nextOffset: number;
  readonly byteLength: number;
} {
  const split = splitStringByUtf8Bytes(data, maxChunkBytes);
  let byteLength = 0;
  let nextOffset = firstOffset;
  const chunks = split.map((chunk) => {
    byteLength += chunk.byteLength;
    const startOffset = nextOffset;
    nextOffset += chunk.data.length;
    return {
      startOffset,
      data: chunk.data,
      byteLength: chunk.byteLength,
    };
  });

  return {
    chunks,
    nextOffset,
    byteLength,
  };
}

function compactRetainedChunks(
  chunks: ReadonlyArray<TerminalOutputChunk>,
  maxChunkBytes = DEFAULT_TERMINAL_CHUNK_BYTES,
) {
  const compacted: TerminalOutputChunk[] = [];
  for (const chunk of chunks) {
    const previous = compacted.at(-1);
    if (
      previous !== undefined &&
      previous.startOffset + previous.data.length === chunk.startOffset &&
      previous.byteLength + chunk.byteLength <= maxChunkBytes
    ) {
      compacted[compacted.length - 1] = {
        startOffset: previous.startOffset,
        data: `${previous.data}${chunk.data}`,
        byteLength: previous.byteLength + chunk.byteLength,
      };
    } else {
      compacted.push(chunk);
    }
  }
  return compacted;
}

function trimOutputChunkStart(
  chunk: TerminalOutputChunk,
  bytesToDrop: number,
): TerminalOutputChunk {
  let offset = 0;
  let droppedBytes = 0;
  while (droppedBytes < bytesToDrop && offset < chunk.data.length) {
    const codepoint = chunk.data.codePointAt(offset)!;
    droppedBytes += codepoint <= 0x7f ? 1 : codepoint <= 0x7ff ? 2 : codepoint <= 0xffff ? 3 : 4;
    offset += codepoint <= 0xffff ? 1 : 2;
  }
  return {
    ...chunk,
    startOffset: chunk.startOffset + offset,
    data: chunk.data.slice(offset),
    byteLength: chunk.byteLength - droppedBytes,
  };
}

function appendOutput(
  current: TerminalOutputState,
  data: string,
  maxBufferBytes: number,
): TerminalOutputState {
  if (data.length === 0) return current;
  if (maxBufferBytes <= 0) {
    return {
      generation: current.generation,
      chunks: [],
      retainedBytes: 0,
      resetVersion: current.resetVersion + 1,
      nextOffset: current.nextOffset + data.length,
      sequenceState: TERMINAL_SEQUENCE_GROUND,
      textStartOffset: current.textStartOffset,
    };
  }
  const chunkBudget = Math.min(DEFAULT_TERMINAL_CHUNK_BYTES, Math.max(1, maxBufferBytes));
  const appended = splitOutputChunks(data, current.nextOffset, chunkBudget);

  const coalesceBudget = Math.min(SMALL_CHUNK_COALESCE_BYTES, chunkBudget);
  const lastCurrent = current.chunks.at(-1);
  const firstAppended = appended.chunks[0];
  let chunks: TerminalOutputChunk[];
  if (
    lastCurrent !== undefined &&
    firstAppended !== undefined &&
    lastCurrent.startOffset + lastCurrent.data.length === firstAppended.startOffset &&
    lastCurrent.byteLength + firstAppended.byteLength <= coalesceBudget
  ) {
    chunks = current.chunks.slice();
    chunks[chunks.length - 1] = {
      startOffset: lastCurrent.startOffset,
      data: `${lastCurrent.data}${firstAppended.data}`,
      byteLength: lastCurrent.byteLength + firstAppended.byteLength,
    };
    for (let index = 1; index < appended.chunks.length; index += 1) {
      chunks.push(appended.chunks[index]!);
    }
  } else {
    chunks = [...current.chunks, ...appended.chunks];
  }
  let retainedBytes = current.retainedBytes + appended.byteLength;
  let sequenceState = current.sequenceState;
  let firstRetainedIndex = 0;
  while (retainedBytes > maxBufferBytes && firstRetainedIndex < chunks.length) {
    const first = chunks[firstRetainedIndex]!;
    const bytesToDrop = retainedBytes - maxBufferBytes;
    if (bytesToDrop < first.byteLength) {
      const trimmed = trimOutputChunkStart(first, bytesToDrop);
      sequenceState = terminalSequenceStateAfter(
        sequenceState,
        first.data,
        0,
        first.data.length - trimmed.data.length,
      );
      retainedBytes -= first.byteLength - trimmed.byteLength;
      if (trimmed.byteLength > 0) {
        chunks[firstRetainedIndex] = trimmed;
      } else {
        firstRetainedIndex += 1;
      }
      break;
    }
    sequenceState = terminalSequenceStateAfter(sequenceState, first.data);
    retainedBytes -= first.byteLength;
    firstRetainedIndex += 1;
  }

  let retainedChunks = firstRetainedIndex === 0 ? chunks : chunks.slice(firstRetainedIndex);
  if (retainedChunks.length > MAX_TERMINAL_OUTPUT_CHUNKS) {
    retainedChunks = compactRetainedChunks(retainedChunks, chunkBudget);
    const excessChunks = retainedChunks.length - MAX_TERMINAL_OUTPUT_CHUNKS;
    if (excessChunks > 0) {
      for (const chunk of retainedChunks.slice(0, excessChunks)) {
        sequenceState = terminalSequenceStateAfter(sequenceState, chunk.data);
        retainedBytes -= chunk.byteLength;
      }
      retainedChunks = retainedChunks.slice(excessChunks);
    }
  }

  return {
    generation: current.generation,
    chunks: retainedChunks,
    retainedBytes,
    resetVersion: current.resetVersion,
    nextOffset: appended.nextOffset,
    sequenceState,
    textStartOffset: current.textStartOffset,
  };
}

function resetOutput(
  current: TerminalOutputState,
  data: string,
  maxBufferBytes: number,
): TerminalOutputState {
  const retained = retainedTerminalHistory(data, maxBufferBytes);
  const reset = splitOutputChunks(
    retained,
    0,
    Math.min(DEFAULT_TERMINAL_CHUNK_BYTES, Math.max(1, maxBufferBytes)),
  );
  return {
    generation: current.generation,
    chunks: reset.chunks,
    retainedBytes: reset.byteLength,
    resetVersion: current.resetVersion + 1,
    nextOffset: reset.nextOffset,
    sequenceState: TERMINAL_SEQUENCE_GROUND,
    textStartOffset: 0,
  };
}

// Erases the screen and scrollback only. A full emulator reset would drop the
// screen and input modes the still-running program negotiated.
const CLEAR_TERMINAL_TEXT = "\u001b[H\u001b[2J\u001b[3J";

/** Earlier output stays retained so a replay from the start restores those modes. */
function clearOutput(current: TerminalOutputState, maxBufferBytes: number): TerminalOutputState {
  // The erase rides over the budget: trimming here would evict the output that set those modes.
  const cleared = appendOutput(
    current,
    CLEAR_TERMINAL_TEXT,
    maxBufferBytes <= 0
      ? maxBufferBytes
      : Math.max(maxBufferBytes, current.retainedBytes + CLEAR_TERMINAL_TEXT.length),
  );
  return { ...cleared, textStartOffset: cleared.nextOffset };
}

function joinChunkData(chunks: ReadonlyArray<TerminalOutputChunk>): string {
  if (chunks.length === 0) return "";
  if (chunks.length === 1) return chunks[0]!.data;
  let text = "";
  for (let index = 0; index < chunks.length; index += 1) {
    text += chunks[index]!.data;
  }
  return text;
}

/** The output as plain text, for surfaces that do not interpret escape sequences. */
export function terminalOutputText(output: TerminalOutputState): string {
  const text = joinChunkData(output.chunks);
  const firstOffset = output.chunks[0]?.startOffset ?? output.nextOffset;
  return text.slice(
    Math.max(terminalSequenceEnd(output.sequenceState, text), output.textStartOffset - firstOffset),
  );
}

export function readTerminalOutputUpdate(
  output: TerminalOutputState,
  cursor: TerminalOutputCursor,
): TerminalOutputUpdate {
  const position = {
    generation: output.generation,
    resetVersion: output.resetVersion,
    offset: output.nextOffset,
  };
  const firstChunk = output.chunks[0];
  const firstChunkStartOffset = firstChunk?.startOffset ?? output.nextOffset;
  if (
    cursor.generation !== output.generation ||
    cursor.resetVersion !== output.resetVersion ||
    cursor.offset < firstChunkStartOffset
  ) {
    const text = joinChunkData(output.chunks);
    const start = terminalSequenceEnd(output.sequenceState, text);
    return {
      type: "reset",
      data: text.slice(start),
      cursor: {
        ...position,
        sequenceState: terminalSequenceStateAfter(output.sequenceState, text, 0, start),
      },
    };
  }

  if (cursor.offset >= output.nextOffset) {
    return {
      type: "none",
      cursor: {
        ...position,
        sequenceState: cursor.sequenceState,
      },
    };
  }

  // Appends and compaction preserve offset order, so unread chunks form a suffix.
  let firstUnread = output.chunks.length;
  let firstUnreadStartOffset = output.nextOffset;
  if (output.chunks.length === 1) {
    firstUnread = 0;
    firstUnreadStartOffset = firstChunkStartOffset;
  } else {
    while (firstUnread > 0) {
      const chunk = output.chunks[firstUnread - 1]!;
      const startOffset = chunk.startOffset;
      if (!(startOffset + chunk.data.length > cursor.offset)) break;
      firstUnread -= 1;
      firstUnreadStartOffset = startOffset;
      if (startOffset <= cursor.offset) break;
    }
  }
  let text = "";
  if (firstUnread < output.chunks.length) {
    const firstSliceOffset = Math.max(0, cursor.offset - firstUnreadStartOffset);
    text = output.chunks[firstUnread]!.data.slice(firstSliceOffset);
    for (let index = firstUnread + 1; index < output.chunks.length; index += 1) {
      text += output.chunks[index]!.data;
    }
  }
  const start = terminalSequenceEnd(cursor.sequenceState, text);
  const nextCursor = {
    ...position,
    sequenceState: terminalSequenceStateAfter(cursor.sequenceState, text, 0, start),
  };
  if (start === text.length) {
    return { type: "none", cursor: nextCursor };
  }
  return { type: "append", data: text.slice(start), cursor: nextCursor };
}

export { appendOutput, clearOutput, resetOutput, utf8ByteLength };
