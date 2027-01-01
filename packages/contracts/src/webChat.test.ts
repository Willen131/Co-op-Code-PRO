import { expect, it } from "vite-plus/test";
import * as Schema from "effect/Schema";
import { WebChatSettings } from "./webChat.ts";

const decode = Schema.decodeUnknownSync(WebChatSettings);

it("keeps existing Chat bookmarks when website delegation settings are read", () => {
  const bookmark = {
    id: "custom-14b94ae1-24bf-4264-9928-c8fcb14df06f",
    name: "Example",
    url: "https://example.test/new",
  };
  expect(
    decode({
      mode: "automatic",
      providers: [bookmark.id],
      customSites: [{ ...bookmark, selectors: { send: "button" } }],
      delegation: { enabled: true, provider: bookmark.id },
    }),
  ).toEqual({ customSites: [bookmark] });
});
