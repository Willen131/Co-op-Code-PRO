export function toolActivityFaviconUrl(
  icon: {
    readonly pageUrl: string;
    readonly faviconUrl?: string | undefined;
    readonly faviconUrlDark?: string | undefined;
  },
  appearance: "light" | "dark",
  _size = 32,
): string | null {
  const urls = appearance === "dark" ? [icon.faviconUrlDark, icon.faviconUrl] : [icon.faviconUrl];
  return urls.find((url) => url?.startsWith("data:image/")) ?? null;
}
