import { RegistryProvider } from "@effect/atom-react";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { OpenSourceLicensesPanel } from "./OpenSourceLicenses";

function makeLicenseManifest(count: number) {
  return {
    schemaVersion: 1,
    generatedAt: "2026-01-01T00:00:00.000Z",
    entries: Array.from({ length: count }, (_, index) => ({
      kind: "package" as const,
      name: `pkg-${String(index).padStart(3, "0")}`,
      version: "1.0.0",
      license: "MIT",
      bundles: ["web"],
      sourceUrl: null,
      noticeText: `MIT License notice for pkg-${index}`,
    })),
  };
}

describe("OpenSourceLicensesPanel", () => {
  it("renders initial viewport rows immediately without aria-busy placeholders and virtualizes long lists cleanly", async () => {
    const manifest = makeLicenseManifest(180);
    using _fetch = vi.spyOn(globalThis, "fetch").mockResolvedValue(
      new Response(JSON.stringify(manifest), {
        status: 200,
        headers: { "content-type": "application/json" },
      }),
    );

    await using screen = await render(
      <RegistryProvider>
        <div className="flex h-[600px] flex-col">
          <OpenSourceLicensesPanel />
        </div>
      </RegistryProvider>,
      { router: "/settings/open-source-licenses" },
    );

    await expect.element(screen.getByText("pkg-000")).toBeVisible();
    await expect.element(screen.getByText("pkg-025")).toBeInTheDocument();
    expect(document.querySelectorAll('[aria-busy="true"]')).toHaveLength(0);
    // Tail rows far beyond initial window + overscan stay virtualized until scrolled.
    expect(document.body.textContent).not.toContain("pkg-179");

    // Expand a visible row and confirm its notice text renders.
    await userEvent.click(screen.getByText("pkg-000"));
    await expect.element(screen.getByText("MIT License notice for pkg-0")).toBeVisible();

    // Scroll to the bottom and confirm tail rows render cleanly.
    const scroller = document.querySelector<HTMLElement>("[data-settings-page-scroll]");
    expect(scroller).not.toBeNull();
    scroller!.scrollTop = scroller!.scrollHeight;
    scroller!.dispatchEvent(new Event("scroll"));
    await expect.element(screen.getByText("pkg-179")).toBeInTheDocument();

    // Filter down to a single tail entry and confirm immediate display with zero blank flash.
    await userEvent.click(page.getByRole("button", { name: "Search open-source licenses" }));
    await userEvent.fill(
      page.getByRole("searchbox", { name: "Search open-source licenses" }),
      "pkg-179",
    );
    await expect.element(screen.getByText("pkg-179")).toBeVisible();
  });
});
