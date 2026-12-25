import type { Element, Root } from "hast";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vite-plus/test";

import {
  renderHastWithIslands,
  withProperties,
  type MarkdownIslandOptions,
} from "./markdownIslands";

function makeElement(
  tagName: string,
  properties: Element["properties"],
  children: Element["children"],
): Element {
  return { type: "element", tagName, properties, children };
}

describe("renderHastWithIslands", () => {
  it("renders static subtrees via dangerouslySetInnerHTML while keeping React islands interactive", () => {
    const tree: Root = {
      type: "root",
      children: [
        makeElement("p", {}, [
          { type: "text", value: "Hello " },
          makeElement("strong", {}, [{ type: "text", value: "<world> & friends" }]),
        ]),
        makeElement("p", {}, [
          { type: "text", value: "See " },
          makeElement("a", { href: "https://example.com" }, [{ type: "text", value: "link" }]),
        ]),
      ],
    };
    const LinkIsland = vi.fn(
      ({ href, children }: { href?: string; children?: React.ReactNode }) => (
        <a data-island="true" href={href}>
          {children}
        </a>
      ),
    );
    const options: MarkdownIslandOptions = {
      components: { a: LinkIsland as never },
      isIsland: (node) => node.tagName === "a",
      staticElement: (node) => node,
      variant: "0",
    };

    const rendered = renderHastWithIslands(tree, options);
    const html = renderToStaticMarkup(<>{rendered}</>);

    expect(html).toContain("<p>Hello <strong>&lt;world&gt; &amp; friends</strong></p>");
    expect(html).toContain('<a data-island="true" href="https://example.com">link</a>');
    expect(LinkIsland).toHaveBeenCalledTimes(1);

    // Same tree + signature + components reuses cached React nodes.
    expect(renderHastWithIslands(tree, options)).toBe(rendered);
  });

  it("applies staticElement transforms and separates cached HTML by variant", () => {
    const tree: Root = {
      type: "root",
      children: [
        makeElement("div", {}, [
          makeElement("h2", {}, [{ type: "text", value: "Title" }]),
          makeElement("input", { type: "checkbox", checked: true }, []),
        ]),
      ],
    };
    const makeOptions = (offset: number): MarkdownIslandOptions => ({
      components: {},
      isIsland: () => false,
      staticElement: (node) => {
        if (node.tagName === "h2" && offset > 0) {
          return withProperties(node, { ariaLevel: Math.min(2 + offset, 6) });
        }
        if (node.tagName === "input" && node.properties.type === "checkbox") {
          return withProperties(node, { readOnly: true });
        }
        return node;
      },
      variant: String(offset),
    });

    const plainHtml = renderToStaticMarkup(<>{renderHastWithIslands(tree, makeOptions(0))}</>);
    const offsetHtml = renderToStaticMarkup(<>{renderHastWithIslands(tree, makeOptions(2))}</>);

    expect(plainHtml).toContain("<h2>Title</h2>");
    expect(plainHtml).toContain('type="checkbox"');
    expect(plainHtml).toContain("readonly");
    expect(offsetHtml).toContain('aria-level="4"');
  });
});
