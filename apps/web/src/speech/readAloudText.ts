import type { Node, Root, RootContent } from "mdast";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import remarkParse from "remark-parse";
import { unified } from "unified";
import { remarkGithubAlerts } from "@coop-code/shared/markdownGithubAlerts";
import {
  inlineCodeFilePathCandidate,
  isMarkdownFileLinkLabel,
  parseMarkdownFileLink,
} from "@coop-code/shared/markdownLinks";
import { markdownMathRanges } from "@coop-code/shared/markdownMath";
import { fileBasename } from "@coop-code/shared/path";

const parser = unified().use(remarkParse).use(remarkGfm).freeze();
const mathParser = parser().use(remarkMath, { singleDollarTextMath: true }).freeze();

// Already ends a sentence, allowing closing quotes or brackets after the punctuation.
const SENTENCE_END = /[.!?؟۔…:;。！？：；]["'”’)\]]*$/u;
const SPACE = /\s/;
const PAUSE = /[,.;:!?…]/;

/** Marks a spoken character that the markdown does not contain, such as an added full stop. */
const ADDED = -1;

/** A spoken block: its range in the spoken text and the markdown range it was read from. */
export interface ReadAloudBlock {
  readonly spokenStart: number;
  readonly spokenEnd: number;
  readonly sourceStart: number;
  readonly sourceEnd: number;
}

export interface ReadAloudSpeech {
  readonly text: string;
  /** The markdown offset of each UTF-16 unit of `text`, or -1 for punctuation added for speech. */
  readonly sources: ReadonlyArray<number>;
  readonly blocks: ReadonlyArray<ReadAloudBlock>;
  /** Markdown ranges of formulas read as words; renderers show them as math, not as text. */
  readonly formulas: ReadonlyArray<{ readonly start: number; readonly end: number }>;
  /**
   * Markdown ranges of what is read as words no renderer shows: symbols read as names, such as
   * emoji and key glyphs, and the opening mark of a file's path, where its added words sit.
   */
  readonly named: ReadonlyArray<{ readonly start: number; readonly end: number }>;
}

/** A UTF-16 range of the text a renderer shows. */
export interface ReadAloudTextRange {
  readonly start: number;
  readonly end: number;
}

/** Words for a TeX formula, or undefined to read its source. */
export type SpeakMath = (tex: string) => string | undefined;

/** Words for an emoji, or undefined to leave it to the voice. */
export type SpeakEmoji = (emoji: string) => string | undefined;

/** Words for what a reply shows as something other than text. */
export interface ReadAloudWords {
  readonly math?: SpeakMath | undefined;
  readonly emoji?: SpeakEmoji | undefined;
}

type Run = { text: string; sources: number[] };
type Positioned = Pick<Node, "position">;

const added = (text: string): Run => ({ text, sources: Array.from(text, () => ADDED) });
const padded = (run: Run) => concat([added(" "), run, added(" ")]);

function concat(runs: ReadonlyArray<Run>): Run {
  return {
    text: runs.map((run) => run.text).join(""),
    sources: runs.flatMap((run) => run.sources),
  };
}

function trim(run: Run): Run {
  let start = 0;
  let end = run.text.length;
  while (start < end && SPACE.test(run.text.charAt(start))) start++;
  while (end > start && SPACE.test(run.text.charAt(end - 1))) end--;
  return { text: run.text.slice(start, end), sources: run.sources.slice(start, end) };
}

function spread(value: string, node: Positioned): Run {
  const start = node.position?.start.offset;
  const end = node.position?.end.offset;
  if (start === undefined || end === undefined) return added(value);
  const span = Math.max(end - start, 1);
  return {
    text: value,
    sources: Array.from(
      { length: value.length },
      (_, index) => start + Math.floor((index * span) / Math.max(value.length, 1)),
    ),
  };
}

function located(markdown: string, value: string, node: Positioned): Run {
  const start = node.position?.start.offset;
  const end = node.position?.end.offset;
  if (start === undefined || end === undefined) return added(value);
  const at = markdown.slice(start, end) === value ? start : markdown.indexOf(value, start);
  if (at !== -1 && at + value.length <= end)
    return { text: value, sources: Array.from({ length: value.length }, (_, index) => at + index) };
  const span = Math.max(end - start, 1);
  return {
    text: value,
    sources: Array.from(
      { length: value.length },
      (_, index) => start + Math.floor((index * span) / Math.max(value.length, 1)),
    ),
  };
}

function mayContainMath(text: string): boolean {
  let opened = false;
  for (let index = 0; index < text.length; index += 1) {
    const char = text[index];
    if (char === "\n" || char === "\r") opened = false;
    else if (char === "$") {
      if (opened && text[index - 1] !== " ") return true;
      opened = true;
    }
  }
  return text.includes("\\(") || text.includes("\\[") || /(?:`{3,}|~{3,})[ \t]*math\b/.test(text);
}

/** Where a file-chip label holds its name and line numbers, in order. */
export function fileLinkLabelParts(label: string): Array<ReadAloudTextRange> {
  const lines = / · L(\d+)(?:–(\d+)|:C\d+)?$/.exec(label);
  const head = lines ? label.slice(0, lines.index) : label;
  const folder = head.indexOf(" · ");
  const parts: Array<ReadAloudTextRange> = [
    { start: 0, end: folder === -1 ? head.length : folder },
  ];
  let at = (lines?.index ?? 0) + " · L".length;
  for (const line of lines?.slice(1) ?? []) {
    if (!line) continue;
    parts.push({ start: at, end: at + line.length });
    at += line.length + "–".length;
  }
  return parts;
}

const EMOJI =
  /\p{Regional_Indicator}{2}|[#*0-9]\uFE0F?\u20E3|\p{Extended_Pictographic}[\uFE0F\p{Emoji_Modifier}]*(?:\u200D\p{Extended_Pictographic}[\uFE0F\p{Emoji_Modifier}]*)*/gu;

function sayAs(
  run: Run,
  pattern: RegExp,
  wordsFor: (match: string) => string | undefined,
  named: Array<{ start: number; end: number }>,
): Run {
  const parts: Run[] = [];
  let from = 0;
  for (const match of run.text.matchAll(pattern)) {
    const said = wordsFor(match[0]);
    if (!said) continue;
    const sources = run.sources.slice(match.index, match.index + match[0].length);
    const shown = sources.filter((source) => source !== ADDED);
    if (shown.length) named.push({ start: Math.min(...shown), end: Math.max(...shown) + 1 });
    parts.push(
      { text: run.text.slice(from, match.index), sources: run.sources.slice(from, match.index) },
      padded({
        text: said,
        sources: Array.from(
          said,
          (_, index) => sources[Math.floor((index * sources.length) / said.length)] ?? ADDED,
        ),
      }),
    );
    from = match.index + match[0].length;
  }
  if (!parts.length) return run;
  parts.push({ text: run.text.slice(from), sources: run.sources.slice(from) });
  return concat(parts);
}

const KEY_NAMES: Record<string, string> = {
  "⌘": "Command",
  "⌥": "Option",
  "⇧": "Shift",
  "⌃": "Control",
  "⎋": "Escape",
  "⏎": "Return",
  "↵": "Return",
  "⌫": "Delete",
  "⌦": "Forward Delete",
  "⇥": "Tab",
  "↑": "Up",
  "↓": "Down",
  "←": "Left",
  "→": "Right",
};
const KEYS = /[⌘⌥⇧⌃]+[↑↓←→]?|[⎋⏎↵⌫⌦⇥]/gu;
const sayKeys = (keys: string) => Array.from(keys, (key) => KEY_NAMES[key]).join(" ");

interface SpokenFile {
  readonly name: string;
  readonly lines: ReadonlyArray<string>;
}

function spokenFile(href: string): SpokenFile | undefined {
  const file = parseMarkdownFileLink(href);
  if (!file) return undefined;
  const lines =
    file.line === undefined
      ? []
      : file.endLine === undefined
        ? [file.line]
        : [file.line, file.endLine];
  return { name: fileBasename(file.path).normalize("NFC"), lines: lines.map(String) };
}

const fileWords = ({ name, lines }: SpokenFile) => [
  name,
  ...lines.flatMap((line, index) => [index ? "to" : lines.length > 1 ? "lines" : "line", line]),
];

function fileParts(path: string, file: SpokenFile) {
  const parts: ReadAloudTextRange[] = [];
  let from = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1;
  for (const part of [file.name, ...file.lines]) {
    const start = path.indexOf(part, from);
    if (start === -1) return null;
    from = start + part.length;
    parts.push({ start, end: from });
  }
  return parts;
}

export function readAloudFileParts(code: string) {
  const path = inlineCodeFilePathCandidate(code);
  const file = path ? spokenFile(path) : undefined;
  return file ? fileParts(code, file) : null;
}

const WEB_URL =
  /^https?:\/\/(?:[^@/?#]*@)?(\[[0-9a-f.]*:[0-9a-f:.]*\]|[^/?#:[\]]+)(?::\d*)?(\/[^?#]*)?([?#].*)?$/i;
const SHORT_URL = 32;

function sourceControlPlace(host: string, path: ReadonlyArray<string>) {
  const site = host === "github.com" ? "GitHub" : host === "gitlab.com" ? "GitLab" : undefined;
  if (!site || path.length === 0) return undefined;
  const dash = site === "GitLab" ? path.indexOf("-") : -1;
  const project = dash > 0 ? path.slice(0, dash) : site === "GitLab" ? path : path.slice(0, 2);
  const [kind, id, ...rest] = dash > 0 ? path.slice(dash + 1) : path.slice(project.length);
  const repo = project.at(-1);
  if (kind === "pull" && id) return `${repo} pull request ${id}`;
  if (kind === "merge_requests" && id) return `${repo} merge request ${id}`;
  if (kind === "issues" && id) return `${repo} issue ${id}`;
  if (kind === "commit" && id) return `${repo} commit ${id.slice(0, 7)}`;
  if (kind === "blob" && rest.length) return `${rest.at(-1)} in ${repo}`;
  return `${repo} on ${site}`;
}

function spokenUrl(href: string) {
  const match = WEB_URL.exec(href);
  if (!match?.[1]) return href;
  const host = match[1].toLowerCase().replace(/^www\./, "");
  const path = (match[2] ?? "").split("/").filter(Boolean);
  const short = [host, ...path].join("/");
  return (
    sourceControlPlace(host, path) ??
    (!match[3] && path.length <= 1 && short.length <= SHORT_URL ? short : host)
  );
}

const nodeText = (node: RootContent): string =>
  "children" in node ? node.children.map(nodeText).join("") : "value" in node ? node.value : "";

export function readAloudSpeech(
  markdown: string,
  skipCodeBlocks: boolean,
  words: ReadAloudWords = {},
): ReadAloudSpeech {
  const speakMath = words.math;
  let text = "";
  const sources: number[] = [];
  const blocks: ReadAloudBlock[] = [];
  const formulas: Array<{ start: number; end: number }> = [];
  const named: Array<{ start: number; end: number }> = [];
  const formula = (tex: string, node: Positioned) => {
    const spoken = speakMath?.(tex);
    const start = node.position?.start.offset;
    const end = node.position?.end.offset;
    if (spoken !== undefined && start !== undefined && end !== undefined)
      formulas.push({ start, end });
    return spoken ?? tex;
  };
  const push = (run: Run) => {
    text += run.text;
    sources.push(...run.sources);
  };
  const speak = (run: Run, node: Positioned) => {
    let spokenStart: number | null = null;
    let lineStart = 0;
    while (lineStart <= run.text.length) {
      const newline = run.text.indexOf("\n", lineStart);
      const lineEnd = newline === -1 ? run.text.length : newline;
      const line: Run = { text: "", sources: [] };
      for (let index = lineStart; index < lineEnd; index++) {
        const character = run.text.charAt(index);
        const space = SPACE.test(character);
        if (space && line.text.endsWith(" ")) {
          const source = run.sources[index] ?? ADDED;
          if (source !== ADDED) line.sources[line.sources.length - 1] = source;
          continue;
        }
        const next = index + 1 < lineEnd ? run.text.charAt(index + 1) : " ";
        const ownSpace = line.sources.at(-1) !== ADDED || PAUSE.test(line.text.at(-2) ?? "");
        if (PAUSE.test(character) && SPACE.test(next) && line.text.endsWith(" ") && !ownSpace) {
          line.text = line.text.slice(0, -1);
          line.sources.pop();
        }
        line.text += space ? " " : character;
        line.sources.push(run.sources[index] ?? ADDED);
      }
      const sentence = trim(line);
      if (sentence.text) {
        if (text) push(added("\n"));
        spokenStart ??= text.length;
        push(sentence);
        if (!SENTENCE_END.test(sentence.text)) push(added("."));
      }
      lineStart = lineEnd + 1;
    }
    const sourceStart = node.position?.start.offset;
    const sourceEnd = node.position?.end.offset;
    if (spokenStart !== null && sourceStart !== undefined && sourceEnd !== undefined)
      blocks.push({ spokenStart, spokenEnd: text.length, sourceStart, sourceEnd });
  };
  const sayFile = (file: SpokenFile, node: Positioned): Run => {
    const wordsList = fileWords(file);
    const start = node.position?.start.offset;
    const end = node.position?.end.offset;
    const parts =
      start === undefined || end === undefined ? null : fileParts(markdown.slice(start, end), file);
    if (start === undefined || !parts) return spread(wordsList.join(" "), node);
    if (wordsList.length > 1) named.push({ start, end: start + 1 });
    const run: Run = { text: "", sources: [] };
    wordsList.forEach((word, index) => {
      if (index) {
        run.text += " ";
        run.sources.push(run.sources.at(-1) ?? start);
      }
      const part = index % 2 ? undefined : parts[index / 2];
      run.text += word;
      for (let at = 0; at < word.length; at++)
        run.sources.push(start + (part ? part.start + at : 0));
    });
    return run;
  };
  const inline = (node: RootContent): Run => {
    if (node.type === "break") return added("\n");
    if (node.type === "html" || node.type === "image" || node.type === "imageReference")
      return added("");
    if (node.type === "inlineMath") return padded(spread(formula(node.value, node), node));
    if (node.type === "inlineCode") {
      const path = inlineCodeFilePathCandidate(node.value);
      const file = path ? spokenFile(path) : undefined;
      if (file) return sayFile(file, node);
    }
    if (node.type === "link") {
      const label = nodeText(node);
      const file = isMarkdownFileLinkLabel(label, node.url) ? spokenFile(node.url) : undefined;
      if (file) return sayFile(file, node);
      const bare =
        WEB_URL.test(node.url) && [label, `http://${label}`, `https://${label}`].includes(node.url);
      if (bare) return padded(spread(spokenUrl(node.url), node));
    }
    if ("children" in node) return concat(node.children.map(inline));
    if (node.type === "text" || node.type === "inlineCode") {
      const keys = sayAs(located(markdown, node.value, node), KEYS, sayKeys, named);
      const emoji = words.emoji;
      return node.type === "text" && emoji ? sayAs(keys, EMOJI, emoji, named) : keys;
    }
    return "value" in node ? located(markdown, node.value, node) : added("");
  };
  const block = (node: Root | RootContent) => {
    if (node.type === "paragraph" || node.type === "heading") speak(inline(node), node);
    else if (node.type === "table")
      for (const row of node.children) {
        const cells = row.children.slice(0, node.align?.length || undefined);
        const runs = cells.map((cell) => trim(inline(cell))).filter((cell) => cell.text);
        speak(concat(runs.flatMap((cell, index) => (index ? [added(", "), cell] : [cell]))), row);
      }
    else if (node.type === "math" || (speakMath && node.type === "code" && node.lang === "math"))
      speak(spread(formula(node.value, node), node), node);
    else if (node.type === "code") {
      if (!skipCodeBlocks && node.lang !== "mermaid")
        speak(located(markdown, node.value, node), node);
    } else if (node.type !== "html" && node.type !== "definition" && "children" in node)
      for (const child of node.children) block(child);
  };
  const used = speakMath && mayContainMath(markdown) ? mathParser : parser;
  const tree = used.parse(markdown);
  used.runSync(tree, { value: markdown });
  remarkGithubAlerts()(tree as Parameters<ReturnType<typeof remarkGithubAlerts>>[0]);
  block(tree);
  return { text, sources, blocks, formulas, named };
}

export function readAloudText(markdown: string, skipCodeBlocks: boolean, words?: ReadAloudWords) {
  return readAloudSpeech(markdown, skipCodeBlocks, words).text;
}

export function splitReadAloudSpans(text: string, limit = 3500) {
  const spans: Array<{ readonly start: number; readonly text: string }> = [];
  let rest = text.trim();
  let offset = text.length - text.trimStart().length;
  while (rest.length > limit) {
    const part = rest.slice(0, limit);
    const sentence = [...part.matchAll(/[.!?؟۔](?:\s|$)|[。！？]["'”’）」』]?/gu)].at(-1);
    let at = sentence ? sentence.index + sentence[0].length : part.lastIndexOf(" ");
    if (at <= 0) at = limit;
    if (/[\uD800-\uDBFF]/.test(rest[at - 1] ?? "")) at--;
    spans.push({ start: offset, text: rest.slice(0, at).trim() });
    const next = rest.slice(at);
    rest = next.trim();
    offset += at + next.length - next.trimStart().length;
  }
  if (rest) spans.push({ start: offset, text: rest });
  return spans;
}

export function spokenWordAt(text: string, index: number) {
  let start = Math.max(0, Math.min(index, text.length));
  while (start < text.length && SPACE.test(text.charAt(start))) start++;
  let end = start;
  while (start > 0 && !SPACE.test(text.charAt(start - 1))) start--;
  while (end < text.length && !SPACE.test(text.charAt(end))) end++;
  return { start, end };
}

export interface ReadAloudCue {
  readonly text: string;
  readonly occurrence: number;
}

export interface ReadAloudPosition {
  readonly block: {
    readonly start: number;
    readonly end: number;
    readonly first: ReadAloudCue | null;
    readonly last: ReadAloudCue | null;
  };
  readonly word: {
    readonly start: number;
    readonly end: number;
    readonly cue: ReadAloudCue | null;
  };
}

const occurrences = (text: string, find: string) => {
  let count = 0;
  for (let at = text.indexOf(find); at !== -1; at = text.indexOf(find, at + find.length)) count++;
  return count;
};

export function readAloudPosition(
  speech: ReadAloudSpeech,
  spokenStart: number,
  spokenEnd: number,
): ReadAloudPosition | null {
  const block = speech.blocks.find(
    (entry) => spokenStart >= entry.spokenStart && spokenStart < entry.spokenEnd,
  );
  if (!block) return null;
  const hidden = [...speech.formulas, ...speech.named];
  const shownAt = (index: number) => {
    const source = speech.sources[index] ?? ADDED;
    return source !== ADDED && !hidden.some((range) => source >= range.start && source < range.end);
  };
  const shown = (start: number, end: number) => {
    let result = "";
    for (let index = start; index < end; index++) if (shownAt(index)) result += speech.text[index];
    return result;
  };
  const cue = (start: number, end: number) => {
    const text = shown(start, end);
    return text
      ? { text, occurrence: occurrences(shown(block.spokenStart, start), text) }
      : undefined;
  };
  const spoken = speech.text.slice(block.spokenStart, block.spokenEnd);
  const cues = [...spoken.replace(/(?:\s[,.;:!?…]+)+$/, "").matchAll(/\S+/g)]
    .map((word) =>
      cue(block.spokenStart + word.index, block.spokenStart + word.index + word[0].length),
    )
    .filter((entry) => entry !== undefined);
  const wordSources = speech.sources
    .slice(spokenStart, spokenEnd)
    .filter((source) => source !== ADDED);
  if (wordSources.length === 0) return null;
  return {
    block: {
      start: block.sourceStart,
      end: block.sourceEnd,
      first: cues[0] ?? null,
      last: cues.at(-1) ?? null,
    },
    word: {
      start: Math.min(...wordSources),
      end: Math.max(...wordSources) + 1,
      cue: cue(spokenStart, spokenEnd) ?? null,
    },
  };
}

type ComparedWord = ReadAloudTextRange & { readonly key: string };
const ALIGN_WINDOW = 8;
const RESYNC_RUN = 3;

function comparedWords(text: string): ComparedWord[] {
  const words: ComparedWord[] = [];
  for (const match of text.matchAll(/\S+/g)) {
    const key = match[0].toLowerCase().replace(/[^\p{L}\p{N}]/gu, "");
    if (key) words.push({ key, start: match.index, end: match.index + match[0].length });
  }
  return words;
}

function alignWords(spoken: ReadonlyArray<ComparedWord>, shown: ReadonlyArray<ComparedWord>) {
  const anchors = Array.from(spoken, () => -1);
  const agrees = (from: number, to: number, length: number) => {
    for (let offset = 0; offset < length; offset++) {
      const a = spoken[from + offset];
      const b = shown[to + offset];
      if (!a || !b) return offset > 0;
      if (a.key !== b.key) return false;
    }
    return true;
  };
  let i = 0;
  let j = 0;
  let synced = false;
  while (i < spoken.length && j < shown.length) {
    let next: { i: number; j: number } | null = null;
    for (let distance = 0; distance <= ALIGN_WINDOW && !next; distance++)
      for (let skip = 0; skip <= distance && !next; skip++)
        if (agrees(i + skip, j + distance - skip, distance === 0 && synced ? 1 : 2))
          next = { i: i + skip, j: j + distance - skip };
    if (!next)
      for (let at = j + 1; at < shown.length && !next; at++)
        if (agrees(i, at, RESYNC_RUN)) next = { i, j: at };
    synced = next !== null;
    if (!next) {
      i++;
      continue;
    }
    anchors[next.i] = next.j;
    i = next.i + 1;
    j = next.j + 1;
  }
  return anchors;
}

export interface ReadAloudShownOptions {
  readonly math?: boolean;
}

function alignShown(markdown: string, shown: string, options: ReadAloudShownOptions) {
  const speech = readAloudSpeech(markdown, false);
  const formulas = options.math ? markdownMathRanges(markdown) : [];
  const spoken = comparedWords(speech.text).map((word) => {
    const sources = speech.sources.slice(word.start, word.end).filter((at) => at !== ADDED);
    const sourceStart = Math.min(...sources);
    const sourceEnd = Math.max(...sources) + 1;
    const drawn = formulas.some((range) => sourceStart < range.end && sourceEnd > range.start);
    return { ...word, sourceStart, sourceEnd, drawn };
  });
  const shownWords = comparedWords(shown);
  const matchable = spoken.flatMap((word, index) => (word.drawn ? [] : [index]));
  const matched = alignWords(
    matchable.map((index) => spoken[index]!),
    shownWords,
  );
  const anchors = Array.from(spoken, () => -1);
  matchable.forEach((index, at) => {
    anchors[index] = matched[at] ?? -1;
  });
  return { spoken, shownWords, anchors };
}

function shownLine(text: string, range: ReadAloudTextRange): ReadAloudTextRange {
  const end = text.indexOf("\n", range.end);
  return {
    start: text.lastIndexOf("\n", range.start - 1) + 1,
    end: end === -1 ? text.length : end,
  };
}

export function readAloudShownText(
  markdown: string,
  shown: string,
  options: ReadAloudShownOptions = {},
) {
  const { spoken, shownWords, anchors } = alignShown(markdown, shown, options);
  const matched = (index: number) => shownWords[anchors[index] ?? -1];
  const span = (inside: (word: (typeof spoken)[number]) => boolean): ReadAloudTextRange | null => {
    let start = Infinity;
    let end = -Infinity;
    let first = -1;
    let last = -1;
    spoken.forEach((word, index) => {
      if (!inside(word)) return;
      if (first === -1) first = index;
      last = index;
      const match = matched(index);
      if (!match) return;
      start = Math.min(start, match.start);
      end = Math.max(end, match.end);
    });
    if (start < end) return { start, end };
    if (first === -1) return null;
    let before = 0;
    for (let index = first - 1; index >= 0 && !before; index--) before = matched(index)?.end ?? 0;
    let after = shown.length;
    for (let index = last + 1; index < spoken.length && after === shown.length; index++)
      after = matched(index)?.start ?? shown.length;
    const between = shown.slice(before, after);
    const lead = between.length - between.trimStart().length;
    const text = between.trim();
    return text && !text.includes("\n")
      ? { start: before + lead, end: before + lead + text.length }
      : null;
  };
  return (position: ReadAloudPosition) => {
    const word = span(
      (entry) => entry.sourceStart < position.word.end && entry.sourceEnd > position.word.start,
    );
    const block =
      span(
        (entry) =>
          entry.sourceStart >= position.block.start && entry.sourceEnd <= position.block.end,
      ) ?? word;
    return { block: block && shownLine(shown, block), word };
  };
}

export function readAloudSourceAtShown(
  markdown: string,
  shown: string,
  offset: number,
  options: ReadAloudShownOptions = {},
) {
  const { spoken, shownWords, anchors } = alignShown(markdown, shown, options);
  for (const [index, word] of spoken.entries()) {
    const match = shownWords[anchors[index] ?? -1];
    if (match && match.end > offset) return word.sourceStart;
  }
  return null;
}

export function readAloudBlockFrom(speech: ReadAloudSpeech, from: number) {
  return speech.blocks.find((block) => block.sourceEnd > from);
}
