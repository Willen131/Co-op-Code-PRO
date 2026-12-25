import { normalizePreviewUrl } from "@coop-code/shared/preview";
import { WEB_CHAT_SITES, type WebChatProvider } from "@coop-code/contracts";
import * as Schema from "effect/Schema";
import { useEffect, useState } from "react";
import {
  dispatchLocalStorageChange,
  getLocalStorageItem,
  readLocalStorageValue,
  removeLocalStorageItem,
  setLocalStorageItem,
  useLocalStorage,
  writeLocalStorageValue,
} from "../hooks/useLocalStorage";
import { persistClientSettingsUpdate, useClientSettings } from "../hooks/useSettings";

export function normalizeChatSiteUrl(value: string): string | null {
  try {
    const url = new URL(normalizePreviewUrl(value));
    return url.username || url.password ? null : url.href;
  } catch {
    return null;
  }
}

const ChatSiteSchema = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  url: Schema.String.check(Schema.makeFilter((url) => normalizeChatSiteUrl(url) === url)),
});
export type ChatSite = typeof ChatSiteSchema.Type;

const presetOrder: ReadonlyArray<WebChatProvider> = ["chatgpt", "gemini", "claude", "deepseek"];
const presets: readonly ChatSite[] = presetOrder.map((id) => ({ id, ...WEB_CHAT_SITES[id] }));
const workspaceSite: ChatSite = {
  id: "aws-quick",
  name: "AWS Quick",
  url: "https://profile.aws.amazon.com/#/discovery/quicksight?autologin=true",
};
const defaultSites = [...presets, workspaceSite];
export const NEW_CHAT_SITE: ChatSite = { id: "", name: "", url: "" };

const SITE_STORAGE_KEY = "coop.chat.sites.v3";
const LEGACY_SITE_KEY = "coop.chat.sites.v1";
const PREVIOUS_SITE_KEY = "coop.chat.sites.v2";
const siteList = Schema.Array(ChatSiteSchema);
const nullableSites = Schema.NullOr(siteList);

function missingSites(sites: readonly ChatSite[], candidates: readonly ChatSite[]) {
  return candidates.filter(
    ({ id, url }) => !sites.some((site) => site.id === id || site.url === url),
  );
}

let bookmarkMigration: Promise<void> | undefined;

function migrateDeviceBookmarks(fallback: readonly ChatSite[]) {
  bookmarkMigration ??= persistClientSettingsUpdate((settings) => {
    const stored = getLocalStorageItem(SITE_STORAGE_KEY, siteList);
    const current = stored ?? fallback;
    const additions = missingSites(current, settings.webChat.customSites);
    if (stored === null || additions.length > 0) {
      setLocalStorageItem(SITE_STORAGE_KEY, [...current, ...additions], siteList);
      dispatchLocalStorageChange(SITE_STORAGE_KEY);
    }
    return { ...settings, webChat: { ...settings.webChat, customSites: [] } };
  })
    .then(
      () => undefined,
      (error) => console.warn("Could not migrate device Chat bookmarks", error),
    )
    .finally(() => {
      bookmarkMigration = undefined;
    });
}

function readLegacySites(): readonly ChatSite[] | null {
  if (readLocalStorageValue(SITE_STORAGE_KEY, null, nullableSites) !== null) return null;
  const previous = readLocalStorageValue(PREVIOUS_SITE_KEY, null, nullableSites);
  if (previous !== null) {
    return previous.filter(
      (site) =>
        !(
          site.id === "claude-desktop" &&
          site.url === "https://claude.ai/code" &&
          site.name === "Claude Desktop · Remote Control"
        ),
    );
  }
  const legacy = readLocalStorageValue(LEGACY_SITE_KEY, null, nullableSites);
  return legacy === null ? null : [...legacy, ...missingSites(legacy, [workspaceSite])];
}

export function useChatSites() {
  const [migratedSites] = useState(readLegacySites);
  const [sites, setSites] = useLocalStorage(
    SITE_STORAGE_KEY,
    migratedSites ?? defaultSites,
    siteList,
  );
  const legacyBookmarks = useClientSettings((settings) => settings.webChat.customSites);
  const deviceBookmarks =
    window.desktopBridge && legacyBookmarks.length > 0 ? legacyBookmarks : null;

  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Save migrated bookmarks before retiring their old keys.
  useEffect(() => {
    try {
      if (getLocalStorageItem(SITE_STORAGE_KEY, siteList) === null) {
        if (migratedSites === null) return;
        setLocalStorageItem(SITE_STORAGE_KEY, migratedSites, siteList);
      }
      removeLocalStorageItem(LEGACY_SITE_KEY);
      removeLocalStorageItem(PREVIOUS_SITE_KEY);
    } catch (error) {
      console.warn("Could not migrate Chat sites", error);
    }
  }, [migratedSites]);
  // oxlint-disable-next-line coop/no-unreasoned-state-sync -- Move hydrated device bookmarks only after their local copy can be saved.
  useEffect(() => {
    if (deviceBookmarks) migrateDeviceBookmarks(migratedSites ?? defaultSites);
  }, [deviceBookmarks, migratedSites]);

  return {
    sites: deviceBookmarks ? [...sites, ...missingSites(sites, deviceBookmarks)] : sites,
    saveSite: (site: ChatSite) =>
      setSites((current) =>
        current.some(({ id }) => id === site.id)
          ? current.map((entry) => (entry.id === site.id ? site : entry))
          : [...current, site],
      ),
    removeSite: (id: string) => setSites((current) => current.filter((site) => site.id !== id)),
    hasMissingPresets: missingSites(sites, defaultSites).length > 0,
    restorePresets: () =>
      setSites((current) => [...current, ...missingSites(current, defaultSites)]),
  };
}

export const TAB_STORAGE_KEY = "coop.chat.tabs.v1";
export const chatTabList = Schema.Array(
  Schema.Struct({ ...ChatSiteSchema.fields, zoomLevel: Schema.optional(Schema.Finite) }),
);
export type ChatTab = (typeof chatTabList.Type)[number];
export const EMPTY_CHAT_TABS: readonly ChatTab[] = [];

export function closeAllChatTabs(): void {
  writeLocalStorageValue(TAB_STORAGE_KEY, EMPTY_CHAT_TABS, EMPTY_CHAT_TABS, chatTabList);
}
