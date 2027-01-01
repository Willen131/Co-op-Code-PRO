import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { TrimmedNonEmptyString } from "./baseSchemas.ts";

export const WEB_CHAT_SITES = {
  chatgpt: { name: "ChatGPT", url: "https://chatgpt.com/" },
  claude: { name: "Claude", url: "https://claude.ai/" },
  gemini: { name: "Gemini", url: "https://gemini.google.com/" },
  deepseek: { name: "DeepSeek", url: "https://chat.deepseek.com/" },
} as const;

export const WebChatProvider = Schema.Literals(["chatgpt", "claude", "gemini", "deepseek"]);
export type WebChatProvider = typeof WebChatProvider.Type;
const WebChatCustomSiteId = Schema.TemplateLiteral(["custom-", Schema.String]).check(
  Schema.isPattern(/^custom-[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/u),
);
// Older desktop settings store user-added Chat bookmarks here.
export const WebChatSettings = Schema.Struct({
  customSites: Schema.Array(
    Schema.Struct({
      id: WebChatCustomSiteId,
      name: TrimmedNonEmptyString.check(Schema.isMaxLength(80)),
      url: Schema.String.check(Schema.makeFilter((url) => normalizeWebChatCustomUrl(url) === url)),
    }),
  ).pipe(Schema.withDecodingDefault(Effect.succeed([]))),
});
export type WebChatSettings = typeof WebChatSettings.Type;
export const DEFAULT_WEB_CHAT_SETTINGS: WebChatSettings = { customSites: [] };

function matchWebChatProvider(url: string): WebChatProvider | undefined {
  const parsed = URL.parse(url);
  if (!parsed || parsed.username || parsed.password) return undefined;
  return WebChatProvider.literals.find(
    (provider) => new URL(WEB_CHAT_SITES[provider].url).origin === parsed.origin,
  );
}

function normalizeWebChatCustomUrl(input: string): string | null {
  const url = URL.parse(input.trim());
  return url?.protocol === "https:" &&
    !url.username &&
    !url.password &&
    url.href.length <= 2048 &&
    matchWebChatProvider(url.href) === undefined
    ? url.href
    : null;
}
