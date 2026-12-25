import { msg } from "gt-react";

import { m, type MessageResolver } from "~/i18n/messages";
import {
  readAloudBlockFrom,
  readAloudPosition,
  readAloudSpeech,
  splitReadAloudSpans,
  spokenWordAt,
  type ReadAloudPosition,
  type ReadAloudSpeech,
} from "./readAloudText";

export interface LocalReadAloudSettings {
  /** Voice URI from `speechSynthesis.getVoices()`, or empty string for browser default. */
  readonly voice: string;
  /** Utterance playback rate (clamped to Web Speech API range). */
  readonly speed: number;
  /** BCP-47 language tag, or `"auto"` to inherit the voice/document language. */
  readonly language: string;
  readonly skipCodeBlocks: boolean;
}

export const DEFAULT_LOCAL_READ_ALOUD_SETTINGS: LocalReadAloudSettings = {
  voice: "",
  speed: 1,
  language: "auto",
  skipCodeBlocks: true,
};

/** A word as UTF-16 offsets in the text a playback speaks. */
export type SpokenWord = { readonly start: number; readonly end: number };

export type SpeechPlayback = {
  play: () => Promise<void>;
  pause: () => void;
  stop: () => void;
  finished: Promise<void>;
  /** Reports each word as it is spoken, and null when none is; returns the unsubscribe. */
  words?: (listener: (word: SpokenWord | null) => void) => () => void;
  /** Moves to the word at offset `at` of the text it speaks; false while unsupported. */
  seek?: (at: number) => boolean;
  /** Plays at `speed` from now on, for players that can change rate mid-speech. */
  setSpeed?: (speed: number) => void;
};

type ReadAloudState = {
  readonly id: string | null;
  readonly status: "idle" | "loading" | "playing" | "paused" | "error";
  readonly error?: string;
};

/** What a read-aloud message is reading now, for clients to highlight. */
export type ReadAloudHighlight = ReadAloudPosition & { readonly id: string };

export function readAloudButtonAction(state: ReadAloudState, id: string) {
  if (state.id !== id) return "read" as const;
  if (state.status === "loading") return "cancel" as const;
  if (state.status === "playing") return "stop" as const;
  return state.status === "paused" ? ("resume" as const) : ("read" as const);
}

function systemPlayback(
  text: string,
  settings: LocalReadAloudSettings,
  resolve: MessageResolver = m,
): SpeechPlayback {
  if (
    typeof window === "undefined" ||
    !("speechSynthesis" in window) ||
    typeof SpeechSynthesisUtterance === "undefined"
  ) {
    throw new Error(resolve(msg("System voices are not available in this browser.")));
  }
  const synth = window.speechSynthesis;
  const utterance = new SpeechSynthesisUtterance(text);
  utterance.rate = Math.min(10, Math.max(0.1, settings.speed));
  if (settings.language !== "auto" && settings.language.trim() !== "") {
    utterance.lang = settings.language;
  }
  utterance.voice = synth.getVoices().find((entry) => entry.voiceURI === settings.voice) ?? null;
  let done: () => void = () => {};
  let reject: (error: Error) => void = () => {};
  const finished = new Promise<void>((resolveFinished, fail) => {
    done = resolveFinished;
    reject = fail;
  });
  utterance.onend = done;
  utterance.onerror = () =>
    reject(new Error(resolve(msg("The system voice could not read this response."))));
  const listeners = new Set<(word: SpokenWord | null) => void>();
  // Some browser voices omit word boundaries; those still read cleanly without highlighting.
  utterance.onboundary = (event) => {
    if (event.name !== "word") return;
    const word = spokenWordAt(text, event.charIndex);
    for (const listener of listeners) listener(word);
  };
  let started = false;
  return {
    play: async () => {
      if (started) synth.resume();
      else {
        started = true;
        synth.resume();
        synth.speak(utterance);
      }
    },
    pause: () => synth.pause(),
    stop: () => {
      utterance.onerror = null;
      synth.cancel();
      done();
    },
    finished,
    words: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

function spokenWordStart(speech: ReadAloudSpeech, from: number) {
  const at = speech.sources.findIndex((source) => source >= from);
  return at === -1 ? undefined : spokenWordAt(speech.text, at).start;
}

export function createReadAloudController(
  prepare: (
    text: string,
    settings: LocalReadAloudSettings,
    signal: AbortSignal,
  ) => Promise<SpeechPlayback> | SpeechPlayback,
  resolve: MessageResolver = m,
) {
  let state: ReadAloudState = { id: null, status: "idle" };
  let active: AbortController | null = null;
  let playback: SpeechPlayback | null = null;
  let disposing = false;
  const dispose = (current: SpeechPlayback) => {
    disposing = true;
    try {
      current.stop();
    } finally {
      disposing = false;
    }
  };
  let paused = false;
  let starting = false;
  let chunkStart = 0;
  let chunkEnd = 0;
  let spokenAt = 0;
  let resumePending: (() => void) | null = null;
  const waitForResume = async () => {
    if (paused)
      await new Promise<void>((resolveResume) => {
        resumePending = resolveResume;
      });
  };
  const listeners = new Set<() => void>();
  const publish = (next: ReadAloudState) => {
    state = next;
    for (const listener of listeners) listener();
  };
  let highlight: ReadAloudHighlight | null = null;
  let unfollow: (() => void) | null = null;
  const highlightListeners = new Set<() => void>();
  const publishHighlight = (next: ReadAloudHighlight | null) => {
    if (next === highlight) return;
    highlight = next;
    for (const listener of highlightListeners) listener();
  };
  const stopFollowing = () => {
    unfollow?.();
    unfollow = null;
    publishHighlight(null);
  };
  let reading: {
    readonly id: string;
    readonly markdown: string;
    readonly settings: LocalReadAloudSettings;
  } | null = null;
  let requests = 0;
  const release = () => {
    reading = null;
    stopFollowing();
    active?.abort();
    active = null;
    paused = false;
    starting = false;
    resumePending?.();
    resumePending = null;
    if (playback) dispose(playback);
    playback = null;
    publish({ id: null, status: "idle" });
  };
  const stop = () => {
    requests++;
    release();
  };
  const start = async (
    id: string,
    markdown: string,
    settings: LocalReadAloudSettings = DEFAULT_LOCAL_READ_ALOUD_SETTINGS,
    from?: number,
    fromWord = false,
    keepPaused = false,
  ) => {
    const request = ++requests;
    if (request !== requests) return;
    const speech = readAloudSpeech(markdown, settings.skipCodeBlocks);
    const offset =
      from === undefined
        ? 0
        : fromWord
          ? spokenWordStart(speech, from)
          : readAloudBlockFrom(speech, from)?.spokenStart;
    if (offset === undefined) return;
    const startPaused = keepPaused && paused;
    release();
    reading = { id, markdown, settings };
    const chunks = splitReadAloudSpans(speech.text.slice(offset)).map((chunk) => ({
      ...chunk,
      start: offset + chunk.start,
    }));
    if (!chunks.length) return;
    paused = startPaused;
    const owner = new AbortController();
    active = owner;
    try {
      for (const chunk of chunks) {
        publish({ id, status: paused ? "paused" : "loading" });
        const next = await prepare(chunk.text, reading?.settings ?? settings, owner.signal);
        if (active !== owner) {
          dispose(next);
          return;
        }
        playback = next;
        chunkStart = chunk.start;
        chunkEnd = chunk.start + chunk.text.length;
        spokenAt = chunk.start;
        if (next.words)
          unfollow = next.words((word) => {
            if (word) spokenAt = chunk.start + word.start;
            const position =
              word && readAloudPosition(speech, chunk.start + word.start, chunk.start + word.end);
            publishHighlight(position ? { id, ...position } : null);
          });
        void next.finished.catch(() => {});
        await waitForResume();
        if (active !== owner) return;
        for (;;) {
          starting = true;
          await next.play();
          if (active !== owner) return;
          starting = false;
          if (!paused) break;
          next.pause();
          await waitForResume();
          if (active !== owner) return;
        }
        publish({ id, status: "playing" });
        await next.finished;
        if (active !== owner) return;
        stopFollowing();
        dispose(next);
        playback = null;
      }
      if (active === owner) release();
    } catch (error) {
      if (active !== owner) return;
      release();
      publish({
        id,
        status: "error",
        error:
          error instanceof Error ? error.message : resolve(msg("Could not read this response.")),
      });
    }
  };
  const isReading = (id: string) =>
    reading?.id === id && state.status !== "idle" && state.status !== "error";
  const controller = {
    getSnapshot: () => state,
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    getHighlight: () => highlight,
    getReadingMarkdown: (id: string) => (reading?.id === id ? reading.markdown : undefined),
    subscribeHighlight: (listener: () => void) => {
      highlightListeners.add(listener);
      return () => {
        highlightListeners.delete(listener);
      };
    },
    stop,
    pause() {
      if (disposing || !active || (state.status !== "playing" && state.status !== "loading"))
        return;
      paused = true;
      publish({ ...state, status: "paused" });
      if (!starting) playback?.pause();
    },
    async resume() {
      if (state.status !== "paused" || !active) return;
      paused = false;
      if (resumePending) {
        const resumeNow = resumePending;
        resumePending = null;
        publish({ ...state, status: "loading" });
        resumeNow();
        return;
      }
      if (starting || !playback) {
        publish({ ...state, status: "loading" });
        return;
      }
      const owner = active;
      const id = state.id;
      try {
        starting = true;
        publish({ ...state, status: "loading" });
        await playback.play();
        if (active === owner) {
          starting = false;
          if (paused) playback.pause();
          else publish({ ...state, status: "playing" });
        }
      } catch {
        if (active === owner) {
          release();
          publish({ id, status: "error", error: resolve(msg("Could not resume speech.")) });
        }
      }
    },
    start,
    async toggle(
      id: string,
      markdown: string,
      settings: LocalReadAloudSettings = DEFAULT_LOCAL_READ_ALOUD_SETTINGS,
    ) {
      const action = readAloudButtonAction(state, id);
      if (action === "stop" || action === "cancel") stop();
      else if (action === "resume") await controller.resume();
      else await start(id, markdown, settings);
    },
    isReading,
    jump(id: string, from: number) {
      return reading && isReading(id) ? start(id, reading.markdown, reading.settings, from) : null;
    },
    seek(id: string, from: number) {
      if (!reading || !isReading(id)) return null;
      const speech = readAloudSpeech(reading.markdown, reading.settings.skipCodeBlocks);
      const at = spokenWordStart(speech, from);
      if (at === undefined) return null;
      if (at >= chunkStart && at < chunkEnd && playback?.seek?.(at - chunkStart))
        return Promise.resolve();
      return start(id, reading.markdown, reading.settings, from, true);
    },
    setSpeed(speed: number) {
      if (!reading) return null;
      const current = reading;
      reading = { ...current, settings: { ...current.settings, speed } };
      if (playback?.setSpeed) {
        playback.setSpeed(speed);
        return Promise.resolve();
      }
      const speech = readAloudSpeech(current.markdown, current.settings.skipCodeBlocks);
      const from = speech.sources.slice(spokenAt).find((source) => source >= 0);
      return from === undefined
        ? null
        : start(current.id, current.markdown, reading.settings, from, true, true);
    },
  };
  return controller;
}

export const readAloudController = createReadAloudController(
  (text, settings) => systemPlayback(text, settings, m),
  m,
);
