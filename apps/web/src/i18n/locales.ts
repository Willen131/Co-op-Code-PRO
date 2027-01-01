import gtConfig from "../../gt.config.json";

export const DEFAULT_LOCALE = gtConfig.defaultLocale;
export const SUPPORTED_LOCALES: ReadonlyArray<string> = [DEFAULT_LOCALE, ...gtConfig.locales];

interface DesktopLocaleBridge {
  readonly getPreferredSystemLanguages?: () => readonly string[];
  readonly getSystemLocale?: () => string | null;
}

/**
 * Packaged WebView2/Chromium runtimes often pin `navigator.languages` to `en-US`,
 * so prefer the OS language list from `desktopBridge` before falling back to browser locales.
 */
export function collectPreferredSystemLocales(
  bridge: DesktopLocaleBridge | undefined,
  browserLanguages: ReadonlyArray<string>,
  browserLanguage?: string | null,
): ReadonlyArray<string> {
  const candidates: string[] = [];
  const preferred = bridge?.getPreferredSystemLanguages?.() ?? [];
  for (const tag of preferred) {
    if (tag.trim().length > 0) candidates.push(tag);
  }
  if (candidates.length === 0) {
    const systemLocale = bridge?.getSystemLocale?.();
    if (systemLocale && systemLocale.trim().length > 0) {
      candidates.push(systemLocale);
    }
  }
  for (const tag of browserLanguages) {
    if (tag.trim().length > 0) candidates.push(tag);
  }
  if (browserLanguages.length === 0 && browserLanguage && browserLanguage.trim().length > 0) {
    candidates.push(browserLanguage);
  }
  return candidates;
}
