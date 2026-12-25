import type { Root } from "hast";
import { describe, expect, it, vi } from "vite-plus/test";

import {
  createReadAloudController,
  DEFAULT_LOCAL_READ_ALOUD_SETTINGS,
  readAloudButtonAction,
  type SpeechPlayback,
  type SpokenWord,
} from "./readAloud";
import {
  fileLinkLabelParts,
  readAloudPosition,
  readAloudSpeech,
  readAloudText,
  splitReadAloudSpans,
  spokenWordAt,
} from "./readAloudText";
import { rehypeSpeechOffsets } from "./rehypeSpeechOffsets";

function createFakePlayback() {
  let finish!: () => void;
  const finished = new Promise<void>((resolve) => {
    finish = resolve;
  });
  let wordListener: ((word: SpokenWord | null) => void) | null = null;
  const play = vi.fn(async () => {});
  const pause = vi.fn();
  const stop = vi.fn(() => finish());
  const playback: SpeechPlayback = {
    play,
    pause,
    stop,
    finished,
    words: (listener) => {
      wordListener = listener;
      return () => {
        wordListener = null;
      };
    },
  };
  return {
    playback,
    play,
    pause,
    stop,
    finish,
    emitWord: (word: SpokenWord | null) => wordListener?.(word),
  };
}

describe("readAloudText & rehypeSpeechOffsets", () => {
  it("extracts spoken text, block offsets, and word cues while optionally skipping code blocks", () => {
    const markdown = "# Heading\n\nHello **world**.\n\n```ts\nconst x = 1;\n```\n\nDone";
    const skipped = readAloudSpeech(markdown, true);
    expect(skipped.text).toBe("Heading.\nHello world.\nDone.");
    expect(skipped.blocks).toHaveLength(3);
    expect(readAloudText(markdown, false)).toContain("const x = 1;");

    const worldStart = skipped.text.indexOf("world");
    const pos = readAloudPosition(skipped, worldStart, worldStart + 5);
    expect(pos?.word.cue).toEqual({ text: "world", occurrence: 0 });
    expect(pos?.block.first).toEqual({ text: "Hello", occurrence: 0 });
  });

  it("splits long text at sentence boundaries and parses file-chip label parts", () => {
    const spans = splitReadAloudSpans("First sentence. Second sentence. Third sentence.", 20);
    expect(spans.map((span) => span.text)).toEqual([
      "First sentence.",
      "Second sentence.",
      "Third sentence.",
    ]);
    expect(spokenWordAt("alpha beta gamma", 7)).toEqual({ start: 6, end: 10 });
    expect(fileLinkLabelParts("readAloud.ts · src/speech · L10–25")).toEqual([
      { start: 0, end: 12 },
      { start: 29, end: 31 },
      { start: 32, end: 34 },
    ]);
  });

  it("tags speech block elements with markdown source offsets", () => {
    const tree: Root = {
      type: "root",
      children: [
        {
          type: "element",
          tagName: "p",
          properties: {},
          children: [],
          position: {
            start: { line: 1, column: 1, offset: 4 },
            end: { line: 1, column: 10, offset: 13 },
          },
        },
        {
          type: "element",
          tagName: "div",
          properties: {},
          children: [],
          position: {
            start: { line: 2, column: 1, offset: 15 },
            end: { line: 2, column: 5, offset: 19 },
          },
        },
      ],
    };
    rehypeSpeechOffsets()(tree);
    expect(tree.children[0]).toMatchObject({
      properties: { dataSpeechStart: 4, dataSpeechEnd: 13 },
    });
    expect(tree.children[1]).toMatchObject({ properties: {} });
  });
});

describe("createReadAloudController (local)", () => {
  it("tracks play, word highlights, pause, resume, and stop transitions", async () => {
    const fake = createFakePlayback();
    const controller = createReadAloudController(() => fake.playback);

    const playing = new Promise<void>((resolve) => {
      const unsubscribe = controller.subscribe(() => {
        if (controller.getSnapshot().status === "playing") {
          unsubscribe();
          resolve();
        }
      });
    });
    const run = controller.start("msg-1", "Hello world", DEFAULT_LOCAL_READ_ALOUD_SETTINGS);
    await playing;
    expect(controller.getSnapshot()).toEqual({ id: "msg-1", status: "playing" });
    expect(readAloudButtonAction(controller.getSnapshot(), "msg-1")).toBe("stop");

    fake.emitWord({ start: 6, end: 11 });
    expect(controller.getHighlight()?.word.cue).toEqual({ text: "world", occurrence: 0 });

    controller.pause();
    expect(controller.getSnapshot().status).toBe("paused");
    expect(fake.pause).toHaveBeenCalledTimes(1);

    await controller.resume();
    expect(controller.getSnapshot().status).toBe("playing");

    controller.stop();
    await run;
    expect(controller.getSnapshot()).toEqual({ id: null, status: "idle" });
    expect(controller.getHighlight()).toBeNull();
  });
});
