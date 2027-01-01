import { describe, expect, it } from "vite-plus/test";

import { resolveExternalWebLinkHost } from "./externalLinkContextMenu";

describe("external chat link context menu", () => {
  it.each([
    ["https://example.com/docs?topic=security#links", "example.com"],
    ["HTTP://EXAMPLE.COM", "example.com"],
    ["//example.com/path", "example.com"],
  ])("resolves the safe external web-link host for %s as %s", (href, expected) => {
    expect(resolveExternalWebLinkHost(href)).toBe(expected);
  });

  it.each([
    "javascript:alert(document.domain)",
    " \nJaVaScRiPt:alert(document.domain)",
    "data:text/html,<script>alert(document.domain)</script>",
    "file:///tmp/example.txt",
    "mailto:hello@example.com",
    "/relative/path",
    "not a URL",
    "",
  ])("rejects unsafe external web-link href %s", (href) => {
    expect(resolveExternalWebLinkHost(href)).toBeNull();
  });
});
