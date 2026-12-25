import { readAloudController, type ReadAloudHighlight } from "./readAloud";
import {
  fileLinkLabelParts,
  readAloudFileParts,
  readAloudShownText,
  readAloudSourceAtShown,
  spokenWordAt,
  type ReadAloudCue,
} from "./readAloudText";

const BLOCK_HIGHLIGHT = "coop-read-aloud-block";
const WORD_HIGHLIGHT = "coop-read-aloud-word";
const HOVER_HIGHLIGHT = "coop-read-aloud-hover";
/** On the root while a reply is read aloud; the `::highlight` rules match only under it. */
const HIGHLIGHT_MARKER = "data-read-aloud-highlights";
/** Text a listener never hears: controls, icons, labels the UI adds, footnote marks, and math markup. */
const UNSPOKEN_SELECTOR =
  "svg, button, [role=button], [data-thread-find-ignore], [aria-hidden=true], .katex, [data-footnote-ref]";
/** A file chip. Read aloud says the ones marked spoken, as the name and lines in their label. */
const FILE_CHIP_SELECTOR = ".chat-markdown-file-link";
const FILE_LABEL_SELECTOR = "[data-slot=context-chip-label]";
/** After the user scrolls, following waits this long and for the word to be back in view. */
const FOLLOW_PAUSE_MS = 3_000;
/** Following holds still this long after the pointer lands on a word, so a click hits that word. */
const HOVER_HOLD_MS = 1_500;
/** The word stays in the middle of the timeline; leaving that band scrolls it to 40%. */
const FOLLOW_BAND = { top: 0.2, bottom: 0.8, target: 0.4 };
/** The elements read aloud as one block each; matches `rehypeSpeechOffsets`. */
const SPEECH_BLOCK_SELECTOR = "p, li, h1, h2, h3, h4, h5, h6, tr, pre";
/** Elements that keep their own clicks: links, controls, code blocks, and math. */
const INTERACTIVE_SELECTOR =
  "a, button, input, textarea, select, summary, label, pre, [role=button], [role=link], [contenteditable=true], .katex";
const SCROLL_KEYS = new Set(["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "]);
/**
 * Rendered formulas, tinted whole through their element's background: a text highlight through
 * their SVG paints over the glyphs it crosses.
 */
const MATH_SELECTOR = "[data-markdown-math]";

const roots = new Map<string, HTMLElement>();
let highlights: {
  readonly block: Highlight;
  readonly word: Highlight;
  readonly hover: Highlight;
} | null = null;
let scroller: HTMLElement | null = null;
let userScrolledAt: number | null = null;
let hoveredAt: number | null = null;
let readingId: string | null = null;
let alignedBlock: { root: HTMLElement; start: number; element: HTMLElement } | null = null;
let readingRange: Range | null = null;
let tinted: HTMLElement[] = [];

const supported = () =>
  typeof CSS !== "undefined" && "highlights" in CSS && typeof Highlight !== "undefined";

/**
 * A ref for the element that renders message `id`'s markdown. Rows mount and unmount as the
 * timeline virtualizes, so the highlight is painted again whenever the row returns.
 */
export function readAloudHighlightRoot(id: string) {
  return (element: HTMLElement | null) => {
    if (!element || !supported()) return;
    if (!highlights) {
      highlights = { block: new Highlight(), word: new Highlight(), hover: new Highlight() };
      // Thread find paints over read aloud where they overlap.
      highlights.block.priority = -2;
      highlights.word.priority = -1;
      CSS.highlights.set(BLOCK_HIGHLIGHT, highlights.block);
      CSS.highlights.set(WORD_HIGHLIGHT, highlights.word);
      CSS.highlights.set(HOVER_HIGHLIGHT, highlights.hover);
      readAloudController.subscribeHighlight(paint);
      readAloudController.subscribe(markReading);
      markReading();
    }
    roots.set(id, element);
    paint();
    return () => {
      if (roots.get(id) === element) roots.delete(id);
    };
  };
}

function tint(element: HTMLElement, level: "block" | "word") {
  element.dataset.readAloud = level;
  tinted.push(element);
}

/** Adds `range` to `highlight` around the formulas in it, which get the block tint instead. */
function addAroundMath(highlight: Highlight, range: Range) {
  const ancestor = range.commonAncestorContainer;
  const container = ancestor instanceof Element ? ancestor : ancestor.parentElement;
  let rest = range.cloneRange();
  for (const formula of container?.querySelectorAll<HTMLElement>(MATH_SELECTOR) ?? []) {
    if (!range.intersectsNode(formula)) continue;
    rest.setEndBefore(formula);
    if (!rest.collapsed) highlight.add(rest);
    tint(formula, "block");
    rest = range.cloneRange();
    rest.setStartAfter(formula);
  }
  if (!rest.collapsed) highlight.add(rest);
}

function formulaAt(root: HTMLElement, start: number, end: number) {
  for (const formula of root.querySelectorAll<HTMLElement>(MATH_SELECTOR)) {
    if (Number(formula.dataset.mathStart) < end && Number(formula.dataset.mathEnd) > start)
      return formula;
  }
  return null;
}

function markReading() {
  const { status } = readAloudController.getSnapshot();
  document.documentElement.toggleAttribute(
    HIGHLIGHT_MARKER,
    status !== "idle" && status !== "error",
  );
}

function paint() {
  if (!highlights) return;
  const highlight = readAloudController.getHighlight();
  highlights.block.clear();
  highlights.word.clear();
  for (const element of tinted) delete element.dataset.readAloud;
  tinted = [];
  if (!highlight) {
    readingId = null;
    alignedBlock = null;
    readingRange = null;
    highlights.hover.clear();
    watchScroller(null);
    return;
  }
  if (highlight.id !== readingId) {
    readingId = highlight.id;
    userScrolledAt = null;
  }
  const root = roots.get(highlight.id);
  const block = root?.isConnected ? blockElement(root, highlight) : null;
  const formula =
    root?.isConnected && !highlight.word.cue
      ? formulaAt(root, highlight.word.start, highlight.word.end)
      : null;
  if (!block) {
    readingRange = null;
    if (formula) {
      tint(formula, "word");
      readingRange = document.createRange();
      readingRange.selectNode(formula);
      watchScroller(formula.closest<HTMLElement>(".messages-timeline-scroll"));
      follow(readingRange);
    }
    return;
  }
  const text = spokenText(block);
  const first = locate(text, highlight.block.first);
  const last = locate(text, highlight.block.last);
  const word = highlight.word.cue && locate(text, highlight.word.cue);
  const tail = last && /^(?:[^\S\n]*[,.;:!?…])+/.exec(text.value.slice(last.end))?.[0].length;
  let blockRange =
    first && last && first.start < last.end
      ? range(text, first.start, last.end + (tail || 0))
      : null;
  if (!blockRange) {
    blockRange = document.createRange();
    blockRange.selectNodeContents(block);
  }
  addAroundMath(highlights.block, blockRange);
  const wordRange = word ? range(text, word.start, word.end) : null;
  if (wordRange) highlights.word.add(wordRange);
  const formulaRange = formula && document.createRange();
  if (formula && formulaRange) {
    tint(formula, "word");
    formulaRange.selectNode(formula);
  }
  watchScroller(block.closest<HTMLElement>(".messages-timeline-scroll"));
  readingRange = wordRange ?? formulaRange ?? blockRange;
  follow(readingRange);
}

function blockElement(root: HTMLElement, highlight: ReadAloudHighlight) {
  const { block } = highlight;
  let best: { element: HTMLElement; start: number } | null = null;
  for (const element of root.querySelectorAll<HTMLElement>("[data-speech-start]")) {
    const start = Number(element.dataset.speechStart);
    const end = Number(element.dataset.speechEnd);
    if (start <= block.start && end >= block.end && (!best || start >= best.start))
      best = { element, start };
  }
  if (!best) return blockElementByText(root, highlight);
  const markdown = readAloudController.getReadingMarkdown(highlight.id);
  if (
    !best.element.querySelector(":scope > p") &&
    !markdown?.slice(best.start, block.start).includes("\n")
  )
    return best.element;
  return blockElementByText(root, highlight, best.element) ?? best.element;
}

function blockElementByText(root: HTMLElement, highlight: ReadAloudHighlight, scope = root) {
  const { block } = highlight;
  if (
    alignedBlock?.root === root &&
    alignedBlock.start === block.start &&
    root.contains(alignedBlock.element)
  ) {
    return alignedBlock.element;
  }
  const { first: firstCue, last: lastCue } = block;
  if (!firstCue || !lastCue) return null;
  const candidates = [...scope.querySelectorAll<HTMLElement>(SPEECH_BLOCK_SELECTOR)]
    .filter((element) => !element.querySelector(SPEECH_BLOCK_SELECTOR))
    .filter((element) => scope === root || element.closest("[data-speech-start]") === scope)
    .map((element) => ({ element, text: spokenText(element) }));
  const matches = candidates.filter(({ text }) => {
    const first = locate(text, firstCue);
    const last = locate(text, lastCue);
    return first && last && first.start <= last.start;
  });
  if (matches.length > 1) {
    const markdown = readAloudController.getReadingMarkdown(highlight.id);
    if (markdown !== undefined) {
      const shown = spokenText(root);
      const mapping = readAloudShownText(markdown, shown.value, {
        math: root.querySelector(MATH_SELECTOR) !== null,
      })(highlight);
      const anchor = mapping.word ?? mapping.block;
      const target = anchor && point(shown, anchor.start, false);
      const element = target?.node.parentElement?.closest<HTMLElement>(SPEECH_BLOCK_SELECTOR);
      if (element && matches.some((match) => match.element === element)) {
        alignedBlock = { root, start: block.start, element };
        return element;
      }
    }
  }
  if (matches[0]) return matches[0].element;
  const edge = (text: string) => text.trim().replace(/[^\p{L}\p{N}]+$/u, "");
  return (
    candidates.find(({ text }) => text.value.trimStart().startsWith(firstCue.text))?.element ??
    candidates.find(({ text }) => edge(text.value).endsWith(edge(lastCue.text)))?.element ??
    null
  );
}

function readAloudSourceAt(id: string, markdown: string, node: Node, offset: number) {
  const root = roots.get(id);
  if (!root?.isConnected || !root.contains(node)) return null;
  const element = node instanceof Element ? node : node.parentElement;
  const block = element?.closest<HTMLElement>(SPEECH_BLOCK_SELECTOR);
  const own =
    block && root.contains(block) && block.dataset.speechStart !== undefined
      ? { start: Number(block.dataset.speechStart), end: Number(block.dataset.speechEnd) }
      : null;
  const text = spokenText(root);
  const at = textOffset(text, node, offset);
  const from =
    at === null
      ? null
      : readAloudSourceAtShown(markdown, text.value, at, {
          math: root.querySelector(MATH_SELECTOR) !== null,
        });
  if (!own) return from;
  return from !== null && from >= own.start && from < own.end ? from : own.start;
}

function wordAtPoint(id: string, event: MouseEvent) {
  const target = event.target;
  if (
    !readAloudController.isReading(id) ||
    !(target instanceof Element) ||
    target.closest(INTERACTIVE_SELECTOR) ||
    target.closest(UNSPOKEN_SELECTOR)
  )
    return null;
  const caret = caretAt(event.clientX, event.clientY);
  const root = roots.get(id);
  if (!caret || !(caret.node instanceof Text) || !root?.contains(caret.node)) return null;
  const { start, end } = spokenWordAt(caret.node.data, caret.offset);
  if (start === end) return null;
  const word = document.createRange();
  word.setStart(caret.node, start);
  word.setEnd(caret.node, end);
  const box = word.getBoundingClientRect();
  return event.clientX >= box.left &&
    event.clientX <= box.right &&
    event.clientY >= box.top &&
    event.clientY <= box.bottom
    ? word
    : null;
}

function caretAt(x: number, y: number) {
  if ("caretPositionFromPoint" in document) {
    const position = document.caretPositionFromPoint(x, y);
    return position && { node: position.offsetNode, offset: position.offset };
  }
  const legacy = (
    document as Document & { caretRangeFromPoint?: (x: number, y: number) => Range | null }
  ).caretRangeFromPoint?.(x, y);
  return legacy ? { node: legacy.startContainer, offset: legacy.startOffset } : null;
}

export function hoverReadAloudWord(id: string, event: MouseEvent) {
  if (!highlights) return;
  const word = wordAtPoint(id, event);
  highlights.hover.clear();
  if (word) highlights.hover.add(word);
  hoveredAt = word ? performance.now() : null;
  const root = roots.get(id);
  if (root) root.style.cursor = word ? "pointer" : "";
}

export function clearReadAloudHover(id: string) {
  highlights?.hover.clear();
  hoveredAt = null;
  const root = roots.get(id);
  if (root) root.style.cursor = "";
}

export function jumpReadAloudOnClick(id: string, markdown: string, event: MouseEvent) {
  if (
    event.defaultPrevented ||
    event.button !== 0 ||
    event.detail > 1 ||
    event.altKey ||
    event.ctrlKey ||
    event.metaKey ||
    event.shiftKey ||
    !readAloudController.isReading(id) ||
    window.getSelection()?.isCollapsed === false
  )
    return null;
  const target = event.target;
  if (!(target instanceof Element) || target.closest(INTERACTIVE_SELECTOR)) return null;
  const word = wordAtPoint(id, event);
  if (word) {
    const from = readAloudSourceAt(id, markdown, word.startContainer, word.startOffset);
    if (from !== null) return readAloudController.seek(id, from);
  }
  const block = target.closest<HTMLElement>(SPEECH_BLOCK_SELECTOR);
  const from = block ? readAloudSourceAt(id, markdown, block, 0) : null;
  return from === null ? null : readAloudController.jump(id, from);
}

type SpokenText = {
  readonly value: string;
  readonly nodes: ReadonlyArray<{
    readonly node: Text;
    readonly at: number;
    readonly from: number;
    readonly length: number;
  }>;
};

function spokenParts(node: Text, block: HTMLElement) {
  const parent = node.parentElement;
  const chip = parent?.closest<HTMLElement>(FILE_CHIP_SELECTOR);
  if (chip && block.contains(chip))
    return "spokenFile" in chip.dataset && parent?.matches(FILE_LABEL_SELECTOR)
      ? fileLinkLabelParts(node.data)
      : [];
  const unspoken = parent?.closest(UNSPOKEN_SELECTOR);
  if (unspoken && block.contains(unspoken)) return [];
  const path = parent?.localName === "code" && !parent.closest("pre");
  return (path && readAloudFileParts(node.data)) || [{ start: 0, end: node.length }];
}

function spokenText(block: HTMLElement): SpokenText {
  const nodes: Array<SpokenText["nodes"][number]> = [];
  let value = "";
  let previous: Element | null = null;
  const walker = document.createTreeWalker(block, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (!(node instanceof Text)) continue;
    for (const [index, part] of spokenParts(node, block).entries()) {
      const container = node.parentElement?.closest(`td, th, ${SPEECH_BLOCK_SELECTOR}`) ?? null;
      if (container !== previous && value && !/\s$/.test(value)) value += "\n";
      else if (index) value += " ";
      previous = container;
      nodes.push({ node, at: value.length, from: part.start, length: part.end - part.start });
      value += node.data.slice(part.start, part.end);
    }
  }
  return { value, nodes };
}

function textOffset(text: SpokenText, node: Node, offset: number) {
  const at = document.createRange();
  at.setStart(node, offset);
  for (const entry of text.nodes) {
    if (entry.node === node && offset <= entry.from + entry.length)
      return entry.at + Math.max(offset - entry.from, 0);
    if (at.comparePoint(entry.node, 0) > 0) return entry.at;
  }
  return null;
}

function locate(text: SpokenText, cue: ReadAloudCue | null) {
  if (!cue) return null;
  let at = text.value.indexOf(cue.text);
  for (let seen = 0; at !== -1 && seen < cue.occurrence; seen++)
    at = text.value.indexOf(cue.text, at + cue.text.length);
  return at === -1 ? null : { start: at, end: at + cue.text.length };
}

function point(text: SpokenText, offset: number, end: boolean) {
  for (let index = text.nodes.length - 1; index >= 0; index--) {
    const entry = text.nodes[index];
    if (entry && (entry.at < offset || (!end && entry.at === offset)))
      return { node: entry.node, offset: entry.from + Math.min(offset - entry.at, entry.length) };
  }
  return null;
}

function range(text: SpokenText, start: number, end: number) {
  const from = point(text, start, false);
  const to = point(text, end, true);
  if (!from || !to) return null;
  const result = document.createRange();
  result.setStart(from.node, from.offset);
  result.setEnd(to.node, to.offset);
  return result;
}

function follow(target: Range | null, force = false) {
  if (!target || !scroller) return;
  if (!force && hoveredAt !== null && performance.now() - hoveredAt < HOVER_HOLD_MS) return;
  const rect = target.getClientRects()[0] ?? target.getBoundingClientRect();
  if (rect.width === 0 && rect.height === 0) return;
  const view = scroller.getBoundingClientRect();
  if (userScrolledAt !== null && !force) {
    if (performance.now() - userScrolledAt < FOLLOW_PAUSE_MS) return;
    if (rect.bottom < view.top || rect.top > view.bottom) return;
    userScrolledAt = null;
  }
  if (
    rect.top >= view.top + view.height * FOLLOW_BAND.top &&
    rect.bottom <= view.top + view.height * FOLLOW_BAND.bottom
  )
    return;
  scroller.scrollBy({
    top: rect.top - (view.top + view.height * FOLLOW_BAND.target),
    behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth",
  });
}

const onScroll = () => {
  highlights?.hover.clear();
};
const markUserScroll = () => {
  userScrolledAt = performance.now();
};
const markScrollKey = (event: KeyboardEvent) => {
  if (SCROLL_KEYS.has(event.key)) markUserScroll();
};
const markScrollbarDrag = (event: PointerEvent) => {
  if (event.target === scroller) markUserScroll();
};

function watchScroller(next: HTMLElement | null) {
  if (next === scroller) return;
  scroller?.removeEventListener("wheel", markUserScroll);
  scroller?.removeEventListener("touchmove", markUserScroll);
  scroller?.removeEventListener("keydown", markScrollKey);
  scroller?.removeEventListener("pointerdown", markScrollbarDrag);
  scroller?.removeEventListener("scroll", onScroll);
  scroller = next;
  next?.addEventListener("scroll", onScroll, { passive: true });
  next?.addEventListener("wheel", markUserScroll, { passive: true });
  next?.addEventListener("touchmove", markUserScroll, { passive: true });
  next?.addEventListener("keydown", markScrollKey);
  next?.addEventListener("pointerdown", markScrollbarDrag);
}
