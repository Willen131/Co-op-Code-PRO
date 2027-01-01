import { expect, it } from "@effect/vitest";

import { toolActivityFaviconUrl } from "./favicon.ts";

it("renders only embedded tool icons without contacting sites in a conversation", () => {
  const pageUrl = "https://example.com/private";
  expect(toolActivityFaviconUrl({ pageUrl }, "light")).toBeNull();
  expect(toolActivityFaviconUrl({ pageUrl, faviconUrl: pageUrl }, "dark")).toBeNull();
  const faviconUrl = "data:image/png;base64,AAAA";
  expect(toolActivityFaviconUrl({ pageUrl, faviconUrl }, "light")).toBe(faviconUrl);
});
