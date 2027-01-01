import { describe, expect, it } from "vite-plus/test";

import {
  appendOutput,
  clearOutput,
  EMPTY_TERMINAL_OUTPUT_STATE,
  INITIAL_TERMINAL_OUTPUT_CURSOR,
  readTerminalOutputUpdate,
  terminalOutputText,
  utf8ByteLength,
} from "./terminalOutput.ts";

describe("terminalOutput UTF-8 counting and small chunk coalescing", () => {
  it("matches TextEncoder UTF-8 byte lengths across BMP, surrogate pairs, BOM, and lone surrogates", () => {
    const encoder = new TextEncoder();
    const samples = [
      "",
      "ascii output\r\n",
      "éçñ",
      "你好世界\uFEFFtail",
      "🙂🚀🧪",
      "mix-é-界-🙂-end",
      `lone-high:\ud800-and-low:\udc00`,
      `high-followed-by-ascii:\ud83d!`,
    ];
    for (const sample of samples) {
      expect(utf8ByteLength(sample)).toBe(encoder.encode(sample).byteLength);
    }
  });

  it("coalesces consecutive small packets into bounded chunks without breaking cursor reads", () => {
    let state = EMPTY_TERMINAL_OUTPUT_STATE;
    let cursor = INITIAL_TERMINAL_OUTPUT_CURSOR;
    let replayed = "";

    for (let index = 0; index < 500; index += 1) {
      const piece = `line-${index}\r\n`;
      state = appendOutput(state, piece, 128 * 1024);
      const update = readTerminalOutputUpdate(state, cursor);
      expect(update.type).toBe(index === 0 ? "reset" : "append");
      if (update.type !== "none") replayed += update.data;
      cursor = update.cursor;
    }

    const expected = Array.from({ length: 500 }, (_, index) => `line-${index}\r\n`).join("");
    expect(replayed).toBe(expected);
    expect(terminalOutputText(state)).toBe(expected);
    expect(state.retainedBytes).toBe(utf8ByteLength(expected));
    // 500 small packets (~5 KB total) coalesce into a handful of chunks instead of 500.
    expect(state.chunks.length).toBeLessThanOrEqual(4);
    expect(readTerminalOutputUpdate(state, cursor).type).toBe("none");
  });

  it("trims coalesced multi-byte chunks cleanly and preserves post-clear text boundaries", () => {
    let state = EMPTY_TERMINAL_OUTPUT_STATE;
    state = appendOutput(state, "é", 12);
    state = appendOutput(state, "界", 12);
    state = appendOutput(state, "🙂", 12);
    state = appendOutput(state, "end", 12);
    expect(state.chunks.length).toBe(1);
    expect(state.retainedBytes).toBe(12);

    const cursor = readTerminalOutputUpdate(state, INITIAL_TERMINAL_OUTPUT_CURSOR).cursor;
    state = appendOutput(state, "x", 12);
    expect(terminalOutputText(state)).toBe("界🙂endx");
    expect(state.retainedBytes).toBe(11);
    expect(readTerminalOutputUpdate(state, cursor)).toMatchObject({ type: "append", data: "x" });

    const cleared = clearOutput(state, 64);
    const afterClear = appendOutput(cleared, "ok", 64);
    expect(terminalOutputText(afterClear)).toBe("ok");
  });
});
