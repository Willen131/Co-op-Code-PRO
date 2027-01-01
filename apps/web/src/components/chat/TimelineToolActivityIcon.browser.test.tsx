import { EnvironmentId, type ToolActivityIcon } from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import { act, render } from "../../../test/render";
import { useAssetUrlState } from "../../assets/assetUrls";
import { TimelineRowCtx, type TimelineRowSharedState } from "./timelineRowContext";
import { ToolActivityIconView } from "./TimelineToolActivityIcon";

vi.mock(import("../../assets/assetUrls"), () => ({
  useAssetUrlState: vi.fn<typeof useAssetUrlState>(),
}));

const row = {
  resolvedTheme: "light",
  activeThreadEnvironmentId: EnvironmentId.make("icon-test"),
} as TimelineRowSharedState;

function image(id: string, padding = 0) {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><rect id="${id}" width="1" height="1"/>${" ".repeat(padding)}</svg>`;
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

function logo(logoUrl: string): ToolActivityIcon {
  return { _tag: "themed-logo", logoUrl };
}

function iconView(icon: ToolActivityIcon, key?: string) {
  return (
    <TimelineRowCtx key={key} value={row}>
      <ToolActivityIconView icon={icon} fallbackName="wrench" className="size-4" muted={false} />
    </TimelineRowCtx>
  );
}

async function loadLogos(...urls: string[]) {
  await using screen = await render(
    urls.map((url) => iconView(logo(url), url)),
    { router: false },
  );
  await vi.waitFor(() => {
    expect(screen.container.querySelectorAll("span > img")).toHaveLength(urls.length);
  });
}

async function expectInitialImage(icon: ToolActivityIcon, src: string, cached: boolean) {
  // Hold load events so even an instant browser cache hit cannot hide a cold component mount.
  const container = document.createElement("div");
  container.addEventListener("load", (event) => event.stopPropagation(), true);
  await using screen = await render(iconView(icon), { container, router: false });
  const selector = cached ? "span > img" : "img.hidden";
  expect(screen.container.querySelector(selector)?.getAttribute("src")).toBe(src);
  if (!cached) expect(screen.container.querySelector("span > img")).toBeNull();
}

it("keeps a recently remounted logo when a 129th icon displaces the least recent one", async () => {
  const recent = image("recent");
  const oldest = image("oldest");
  await loadLogos(recent);
  await loadLogos(oldest);
  await loadLogos(...Array.from({ length: 126 }, (_, index) => image(`icon-${index}`)));
  await expectInitialImage(logo(recent), recent, true);
  await loadLogos(image("extra"));
  await expectInitialImage(logo(oldest), oldest, false);
  await expectInitialImage(logo(recent), recent, true);
});

it("evicts by string size before reaching the entry limit and skips oversized logos", async () => {
  const first = image("first", 1200);
  const last = image("last", 1200);
  await loadLogos(first);
  await loadLogos(...Array.from({ length: 35 }, (_, index) => image(`large-${index}`, 1200)));
  await loadLogos(last);
  await expectInitialImage(logo(first), first, false);
  await expectInitialImage(logo(last), last, true);

  // Exercise the cache guard even for input larger than the provider contract allows.
  const oversized = image("oversized", 50_000);
  await loadLogos(oversized);
  await expectInitialImage(logo(oversized), oversized, false);
  await expectInitialImage(logo(last), last, true);
});

it("ignores a late failure of an old native icon but clears the failed current URL", async () => {
  const icon: ToolActivityIcon = { _tag: "native-app", app: { _tag: "app-id", appId: "test" } };
  // The native icon key uses the URL pathname, which is stable across these two URLs.
  const old = image("native");
  const current = `${old}#updated`;
  const asset = vi.mocked(useAssetUrlState);
  asset.mockReturnValue({ _tag: "Success", url: old, expiresAt: 1 });
  await using previous = await render(iconView(icon), { router: false });
  await vi.waitFor(() => {
    expect(previous.container.querySelector("span > img")?.getAttribute("src")).toBe(old);
  });
  asset.mockReturnValue({ _tag: "Success", url: current, expiresAt: 2 });
  await expectInitialImage(icon, old, true);
  await using next = await render(iconView(icon), { router: false });
  await vi.waitFor(() => {
    expect(next.container.querySelector("span > img")?.getAttribute("src")).toBe(current);
  });
  previous.container.addEventListener("load", (event) => event.stopPropagation(), true);
  await act(() =>
    previous.container.querySelector("span > img")!.dispatchEvent(new Event("error")),
  );
  expect(previous.container.querySelector("span > img")).toBeNull();
  await expectInitialImage(icon, current, true);

  next.container.addEventListener("load", (event) => event.stopPropagation(), true);
  await act(() => next.container.querySelector("span > img")!.dispatchEvent(new Event("error")));
  await expectInitialImage(icon, current, false);
});
