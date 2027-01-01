import { resolveLocale } from "@coop-code/client-runtime/locales";
import { describe, expect, it } from "vite-plus/test";

import { DEFAULT_LOCALE, SUPPORTED_LOCALES, collectPreferredSystemLocales } from "./locales";

describe("collectPreferredSystemLocales", () => {
  it("prefers desktopBridge preferred system languages ahead of pinned en-US navigator.languages", () => {
    const locales = collectPreferredSystemLocales(
      {
        getPreferredSystemLanguages: () => ["zh-CN", "en-US"],
        getSystemLocale: () => "de-DE",
      },
      ["en-US"],
      "en-US",
    );

    expect(locales).toEqual(["zh-CN", "en-US", "en-US"]);
    expect(resolveLocale("system", locales, SUPPORTED_LOCALES, DEFAULT_LOCALE)).toBe("zh-CN");
  });

  it("falls back to desktopBridge.getSystemLocale when preferred languages list is empty", () => {
    const locales = collectPreferredSystemLocales(
      {
        getPreferredSystemLanguages: () => [],
        getSystemLocale: () => "ja-JP",
      },
      ["en-US"],
      "en-US",
    );

    expect(locales).toEqual(["ja-JP", "en-US"]);
    expect(resolveLocale("system", locales, SUPPORTED_LOCALES, DEFAULT_LOCALE)).toBe("ja");
  });

  it("falls back to navigator.languages and navigator.language on web", () => {
    expect(collectPreferredSystemLocales(undefined, ["fr-FR", "en-US"], "en-US")).toEqual([
      "fr-FR",
      "en-US",
    ]);
    expect(collectPreferredSystemLocales(undefined, [], "de-DE")).toEqual(["de-DE"]);
  });
});
