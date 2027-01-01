import type { Element, ElementContent, Nodes, Properties, Root, RootContent } from "hast";
import { toJsxRuntime, type Components } from "hast-util-to-jsx-runtime";
import { urlAttributes } from "html-url-attributes";
import { createElement, Fragment as ReactFragment, type ReactNode } from "react";
import { Fragment, jsx, jsxs } from "react/jsx-runtime";
import remarkParse from "remark-parse";
import remarkRehype from "remark-rehype";
import { type PluggableList, unified } from "unified";
import { VFile } from "vfile";

import { remarkParseWithoutUnusedSyntax } from "./markdownSyntaxGates";

export type MarkdownUrlTransform = (url: string, key: string, node: Element) => string;

export interface MarkdownIslandOptions {
  readonly components: Partial<Components>;
  /** Elements that need their React component; everything else renders as static HTML. */
  readonly isIsland: (node: Element) => boolean;
  /** What a static element's component would have added, or the node itself when nothing. */
  readonly staticElement: (node: Element) => Element;
  /** Separates static HTML that `staticElement` renders differently, such as a heading offset. */
  readonly variant: string;
  /** Shallow-compared inputs read by `isIsland`; unchanged values short-circuit tree walks. */
  readonly islandInputs?: ReadonlyArray<unknown> | undefined;
}

const VOID_ELEMENTS = new Set(
  "area base br col embed hr img input link meta source track wbr".split(" "),
);

const jsxOptions = (components: Partial<Components>) =>
  ({
    Fragment,
    components,
    ignoreInvalidStyle: true,
    jsx,
    jsxs,
    passKeys: true,
    passNode: true,
  }) as const;

// Static HTML depends only on the cached, immutable tree and the variant.
const innerHtmlCache = new WeakMap<Element, { variant: string; html: string }>();

function transformStatic(
  node: ElementContent,
  staticElement: MarkdownIslandOptions["staticElement"],
): ElementContent {
  if (node.type !== "element") return node;
  const element = staticElement(node);
  let children: ElementContent[] | undefined;
  for (let index = 0; index < element.children.length; index++) {
    const child = element.children[index]!;
    const next = transformStatic(child, staticElement);
    if (next !== child) {
      children ??= element.children.slice();
      children[index] = next;
    }
  }
  return children ? { ...element, children } : element;
}

function innerHtml(node: Element, options: MarkdownIslandOptions): string {
  const cached = innerHtmlCache.get(node);
  if (cached?.variant === options.variant) return cached.html;
  let html = "";
  for (const child of node.children) {
    html += serialize(transformStatic(child, options.staticElement));
  }
  innerHtmlCache.set(node, { variant: options.variant, html });
  return html;
}

interface AttributeInfo {
  readonly name: string;
  readonly boolean: boolean;
  readonly separator: string;
}

const attributeInfo = new Map<string, AttributeInfo>();

const HTML_PROPERTY_ALIASES: Record<string, string> = {
  className: "class",
  htmlFor: "for",
  acceptCharset: "accept-charset",
  httpEquiv: "http-equiv",
};

const HTML_BOOLEAN_ATTRIBUTES = new Set([
  "allowfullscreen",
  "async",
  "autofocus",
  "autoplay",
  "checked",
  "controls",
  "default",
  "defer",
  "disabled",
  "hidden",
  "inert",
  "ismap",
  "itemscope",
  "loop",
  "multiple",
  "muted",
  "nomodule",
  "novalidate",
  "open",
  "playsinline",
  "readonly",
  "required",
  "reversed",
  "selected",
]);

const COMMA_SEPARATED_ATTRIBUTES = new Set(["accept", "coords", "imagesrcset", "srcset"]);

const SVG_CAMEL_ATTRIBUTES = new Set([
  "baseFrequency",
  "clipPathUnits",
  "filterUnits",
  "gradientTransform",
  "gradientUnits",
  "lengthAdjust",
  "markerHeight",
  "markerUnits",
  "markerWidth",
  "maskContentUnits",
  "maskUnits",
  "numOctaves",
  "pathLength",
  "patternContentUnits",
  "patternTransform",
  "patternUnits",
  "preserveAspectRatio",
  "primitiveUnits",
  "refX",
  "refY",
  "spreadMethod",
  "startOffset",
  "stdDeviation",
  "tableValues",
  "textLength",
  "viewBox",
]);

const toKebabCase = (value: string) =>
  value.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`);

// SVG names its attributes differently (`fontSize` is `font-size`), so its lookups key apart.
function infoFor(property: string, inSvg: boolean): AttributeInfo {
  const key = inSvg ? `svg:${property}` : property;
  let info = attributeInfo.get(key);
  if (!info) {
    const alias = HTML_PROPERTY_ALIASES[property];
    const name =
      alias ??
      (property.startsWith("data") || property.startsWith("aria")
        ? toKebabCase(property)
        : inSvg
          ? SVG_CAMEL_ATTRIBUTES.has(property)
            ? property
            : toKebabCase(property)
          : property.toLowerCase());
    info = {
      name,
      boolean: !inSvg && HTML_BOOLEAN_ATTRIBUTES.has(name),
      separator: COMMA_SEPARATED_ATTRIBUTES.has(name) ? ", " : " ",
    };
    attributeInfo.set(key, info);
  }
  return info;
}

const escapeText = (value: string) =>
  value.includes("&") || value.includes("<") || value.includes(">")
    ? value.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
    : value;
const escapeAttribute = (value: string) =>
  value.includes("&") || value.includes('"')
    ? value.replace(/&/g, "&amp;").replace(/"/g, "&quot;")
    : value;

/** HTML for the elements and text this pipeline builds; the DOM matches hast-util-to-html's. */
function serialize(node: ElementContent, inSvg = false): string {
  if (node.type === "text") return escapeText(node.value);
  if (node.type !== "element") return "";
  const svg = inSvg || node.tagName === "svg";
  let html = `<${node.tagName}`;
  const { properties } = node;
  for (const key in properties) {
    const value = properties[key];
    if (value === null || value === undefined || value === false || Number.isNaN(value)) continue;
    const info = infoFor(key, svg);
    if (info.boolean && value) {
      html += ` ${info.name}`;
      continue;
    }
    const text = Array.isArray(value)
      ? value.join(info.separator)
      : value === true
        ? ""
        : String(value);
    html += ` ${info.name}="${escapeAttribute(text)}"`;
  }
  html += ">";
  if (VOID_ELEMENTS.has(node.tagName)) return html;
  for (const child of node.children) html += serialize(child, svg);
  return `${html}</${node.tagName}>`;
}

/** React props for an element, converted as hast-util-to-jsx-runtime converts them. */
function shallowProps(node: Element, components: Partial<Components>): Record<string, unknown> {
  const element = toJsxRuntime(
    { ...node, children: [] },
    { ...jsxOptions(components), components: {}, passNode: false },
  ) as { props: Record<string, unknown> };
  const { children: _children, ...props } = element.props;
  return props;
}

interface Plan {
  readonly islands: Set<Element>;
  /** Elements with an island somewhere below them. */
  readonly ancestors: Set<Element>;
}

function renderContent(
  node: RootContent,
  key: number,
  options: MarkdownIslandOptions,
  plan: Plan,
): ReactNode {
  if (node.type === "text") return node.value;
  if (node.type !== "element") return null;
  if (plan.islands.has(node)) {
    return createElement(
      ReactFragment,
      { key },
      toJsxRuntime(node, jsxOptions(options.components)),
    );
  }
  const element = options.staticElement(node);
  const props: Record<string, unknown> = { ...shallowProps(element, options.components), key };
  if (plan.ancestors.has(node)) {
    return createElement(
      element.tagName,
      props,
      ...element.children.map((child, index) => renderContent(child, index, options, plan)),
    );
  }
  if (element.children.length > 0 && !VOID_ELEMENTS.has(element.tagName)) {
    props.dangerouslySetInnerHTML = { __html: innerHtml(node, options) };
  }
  return createElement(element.tagName, props);
}

function sameInputs(
  left: ReadonlyArray<unknown> | undefined,
  right: ReadonlyArray<unknown> | undefined,
): boolean {
  if (left === right) return true;
  if (!left || !right || left.length !== right.length) return false;
  for (let index = 0; index < left.length; index += 1) {
    if (!Object.is(left[index], right[index])) return false;
  }
  return true;
}

/**
 * Renders a hast tree with React only on the path to elements that need a component: subtrees
 * without one become static HTML, which the browser builds without React reconciling each node.
 */
export function renderHastWithIslands(tree: Root, options: MarkdownIslandOptions): ReactNode {
  const cached = renderedTrees.get(tree)?.deref();
  if (
    cached !== undefined &&
    cached.components === options.components &&
    cached.variant === options.variant &&
    options.islandInputs !== undefined &&
    sameInputs(cached.islandInputs, options.islandInputs)
  ) {
    return cached.node;
  }
  // The same elements again let React skip the block; islands still follow their context.
  let signature = options.variant;
  const plan: Plan = { islands: new Set(), ancestors: new Set() };
  const visit = (node: Root | Element): boolean => {
    let below = false;
    for (const child of node.children) {
      if (child.type !== "element") continue;
      const island = options.isIsland(child);
      signature += island ? "1" : "0";
      if (island) {
        plan.islands.add(child);
        below = true;
        continue;
      }
      if (visit(child)) {
        plan.ancestors.add(child);
        below = true;
      }
    }
    return below;
  };
  visit(tree);
  const node =
    cached?.signature === signature && cached.components === options.components
      ? cached.node
      : tree.children.map((child, index) => renderContent(child, index, options, plan));
  renderedTrees.set(
    tree,
    new WeakRef({
      signature,
      variant: options.variant,
      components: options.components,
      islandInputs: options.islandInputs,
      node,
    }),
  );
  return node;
}

// Parsed roots outlive their view; React nodes can retain the entire rendering fiber tree.
const renderedTrees = new WeakMap<
  Root,
  WeakRef<{
    signature: string;
    variant: string;
    components: Partial<Components>;
    islandInputs: ReadonlyArray<unknown> | undefined;
    node: ReactNode;
  }>
>();

export function withProperties(node: Element, properties: Properties): Element {
  return { ...node, properties: { ...node.properties, ...properties } };
}

const MAX_CACHED_HAST_CHARS = 500_000;
const ENTRY_OVERHEAD_CHARS = 200;
const parsedTrees = new Map<string, Root>();
let cachedHastChars = 0;
let nextParserId = 0;

const hastEntrySize = (key: string) => key.length + ENTRY_OVERHEAD_CHARS;

function rememberTree(key: string, tree: Root) {
  if (hastEntrySize(key) > MAX_CACHED_HAST_CHARS / 4) return;
  parsedTrees.set(key, tree);
  cachedHastChars += hastEntrySize(key);
  for (const oldest of parsedTrees.keys()) {
    if (cachedHastChars <= MAX_CACHED_HAST_CHARS) break;
    parsedTrees.delete(oldest);
    cachedHastChars -= hastEntrySize(oldest);
  }
}

export interface MarkdownHastParserOptions {
  readonly remarkPlugins: PluggableList;
  readonly rehypePlugins: PluggableList;
  readonly urlTransform: MarkdownUrlTransform;
  readonly useCache?: boolean;
}

/** Parses Markdown to a prepared hast Root with a bounded LRU cache for island rendering. */
export function createMarkdownHastParser({
  remarkPlugins,
  rehypePlugins,
  urlTransform,
  useCache = true,
}: MarkdownHastParserOptions) {
  const processor = unified()
    .use(remarkParse)
    .use(remarkParseWithoutUnusedSyntax)
    .use(remarkPlugins)
    .use(remarkRehype, { allowDangerousHtml: true })
    .use(rehypePlugins)
    .freeze();
  const keyPrefix = `${nextParserId++}\u0000`;

  const prepare = (node: Nodes) => {
    if (!("children" in node)) return;
    const { children } = node;
    for (let index = 0; index < children.length; index++) {
      const child = children[index]!;
      if (child.type === "raw") {
        children[index] = { type: "text", value: child.value };
        continue;
      }
      if (child.type !== "element") continue;
      const { properties } = child;
      for (const key in properties) {
        if (!Object.hasOwn(urlAttributes, key)) continue;
        const tags = urlAttributes[key];
        if (tags === null || tags?.includes(child.tagName)) {
          properties[key] = urlTransform(String(properties[key] || ""), key, child);
        }
      }
      prepare(child);
    }
  };

  return {
    parse(text: string): Root {
      if (useCache) {
        const key = keyPrefix + text;
        const cached = parsedTrees.get(key);
        if (cached !== undefined) {
          parsedTrees.delete(key);
          parsedTrees.set(key, cached);
          return cached;
        }
      }
      const file = new VFile(text);
      const tree = processor.runSync(processor.parse(file), file) as Root;
      prepare(tree);
      return tree;
    },
    remember(text: string, tree: Root) {
      if (!useCache) return;
      const key = keyPrefix + text;
      if (!parsedTrees.has(key)) rememberTree(key, tree);
    },
  };
}
