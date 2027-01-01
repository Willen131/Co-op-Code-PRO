import { initializeGTSPA } from "gt-react";

import { DEFAULT_LOCALE, SUPPORTED_LOCALES } from "./locales";

// Keep large catalogs as data. The entry bundle only needs the hashed URLs.
const catalogUrls = import.meta.glob<string>(["./translations/*.json", "!./translations/en.json"], {
  query: "?url",
  import: "default",
  eager: true,
});

async function loadTranslations(locale: string): Promise<unknown> {
  if (locale === DEFAULT_LOCALE) return {};
  const url = catalogUrls[`./translations/${locale}.json`];
  if (!url) return {};
  const response = await fetch(url);
  if (!response.ok) throw new Error(`Locale ${locale} unavailable (HTTP ${response.status})`);
  return response.json();
}

/** Sets up GT's singletons. `onLocaleRequest` receives GT's own locale changes. */
export function initializeI18n(onLocaleRequest: (locale: string) => void): void {
  void initializeGTSPA({
    defaultLocale: DEFAULT_LOCALE,
    locales: [...SUPPORTED_LOCALES],
    locale: DEFAULT_LOCALE,
    loadTranslations,
    // GT's default drops a catalog from its cache after 60 s; call-time `m()` reads that cache.
    cacheExpiryTime: null,
    _reload: (state) => onLocaleRequest(state.locale),
  });
}
