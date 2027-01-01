import { MOBILE_FILES_PATH, type MobileFileRequest } from "@coop-code/contracts";
import { FILE_TEXT_PREVIEW_MAX_BYTES } from "@coop-code/shared/filePreview";
import { describe, expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";
import "~/index.css";
import { render, stubGlobal } from "../../../test/render";
import { MobileFileLink } from "../files/MobileFileLink";
import { MobileSharedFiles } from "./MobileSharedFiles";
import {
  MOBILE_FILE_READ_MAX_BYTES,
  type MobileNativeBridgePayload,
} from "./mobileSharedFiles.logic";

function stubMobileBridgeUa() {
  return vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 CoopMobileFiles/1");
}

function stubFiles(
  reply: (request: typeof MobileFileRequest.Type) => Response | Promise<Response>,
) {
  return stubGlobal("fetch", async (url: string, init: RequestInit) => {
    expect(url).toBe(MOBILE_FILES_PATH);
    return reply(JSON.parse(String(init.body)));
  });
}

describe("MobileSharedFiles bridge stat & native viewer handoff", () => {
  it.each([
    ["report.pdf", 2 * 1024 * 1024, "PDF · 2.0MB"],
    ["doc.docx", 512 * 1024, "DOCX · 512KB"],
    ["sheet.xlsx", 64 * 1024, "XLSX · 64KB"],
    ["deck.pptx", 128 * 1024, "PPTX · 128KB"],
    ["memo.odt", 32 * 1024, "ODT · 32KB"],
    ["calc.ods", 48 * 1024, "ODS · 48KB"],
    ["slides.odp", 96 * 1024, "ODP · 96KB"],
    ["bundle.zip", 4 * 1024 * 1024, "ZIP · 4.0MB"],
    ["huge.log", FILE_TEXT_PREVIEW_MAX_BYTES + 1, "LOG · 1.0MB"],
    ["movie.mp4", MOBILE_FILE_READ_MAX_BYTES + 1, "MP4 · 16.0MB"],
  ] as const)(
    "stats %s without calling read, shows metadata and a >=48px native CTA",
    async (name, size, expectedMeta) => {
      await page.viewport(390, 844);
      using _ua = stubMobileBridgeUa();
      const actions: string[] = [];
      using _http = stubFiles((request) => {
        actions.push(request.action);
        if (request.action === "stat") {
          return Response.json({ size, revision: `rev-${name}` });
        }
        throw new Error(`Unexpected action ${request.action}`);
      });

      await using screen = await render(
        <div className="flex h-[640px] w-[390px] flex-col">
          <MobileSharedFiles
            embedded
            initialLocation={{ root: "/repo", parts: ["docs", name], file: true }}
          />
        </div>,
      );

      const cta = screen.getByRole("link", { name: "Open in native viewer" });
      await expect.element(cta).toBeVisible();
      expect(actions).toEqual(["stat"]);
      expect(cta.element().getBoundingClientRect().height).toBeGreaterThanOrEqual(48);
      await expect.element(screen.getByText(expectedMeta).first()).toBeVisible();

      const actionBar = page.elementLocator(
        screen.container.querySelector("[data-mobile-action-bar]")!,
      );
      await expect.element(actionBar.getByRole("link", { name: "Native preview" })).toBeVisible();
      await expect.element(actionBar.getByRole("link", { name: "Download" })).toBeVisible();
      await expect.element(actionBar.getByRole("link", { name: "Reveal in Files" })).toBeVisible();
    },
  );
});

describe("MobileSharedFiles native chunked bridge and 413/null preview fallbacks", () => {
  it("invokes coopMobileFiles/coopMobileChrome with chunked stat metadata and falls back safely", async () => {
    await page.viewport(390, 844);
    const chromePreview = vi.fn((_payload: MobileNativeBridgePayload) => true);
    const failingFiles = vi.fn(() => {
      throw new Error("boom");
    });
    using _files = stubGlobal("coopMobileFiles", { previewFile: failingFiles });
    using _chrome = stubGlobal("coopMobileChrome", { previewFile: chromePreview });
    using _http = stubFiles((request) => {
      if (request.action === "stat") {
        return Response.json({ size: 2_500_000, revision: "dev.ino.2500000" });
      }
      throw new Error(`Unexpected action ${request.action}`);
    });

    await using screen = await render(
      <div className="flex h-[640px] w-[390px] flex-col">
        <MobileSharedFiles
          embedded
          initialLocation={{ root: "/repo", parts: ["spec.pdf"], file: true }}
        />
      </div>,
    );

    const cta = screen.getByRole("link", { name: "Open in native viewer" });
    await expect.element(cta).toBeVisible();
    await cta.click();

    expect(failingFiles).toHaveBeenCalledOnce();
    expect(chromePreview).toHaveBeenCalledWith(
      expect.objectContaining({
        type: "coop-mobile-file",
        root: "/repo",
        path: "spec.pdf",
        kind: "file",
        mode: "preview",
        name: "spec.pdf",
        size: 2_500_000,
        revision: "dev.ino.2500000",
        chunked: true,
      }),
    );
  });

  it("keeps native preview, download, and reveal after locate when read returns 413 too_large or null preview", async () => {
    await page.viewport(390, 844);
    using _ua = stubMobileBridgeUa();
    let mode: "too-large" | "binary" = "too-large";
    using _http = stubFiles((request) => {
      if (request.action === "locate") {
        return Response.json({
          root: "/repo",
          path: request.path.slice("/repo/".length),
          directory: false,
        });
      }
      if (request.action === "stat") {
        return Response.json({ size: 1024, revision: "rev-1" });
      }
      if (request.action === "read") {
        if (mode === "too-large") {
          return Response.json({ code: "too_large" }, { status: 413 });
        }
        return new Response(new Uint8Array([0, 1, 2, 3]), {
          headers: { "content-type": "application/octet-stream" },
        });
      }
      return new Response(null, { status: 404 });
    });

    {
      await using screen = await render(
        <div className="flex h-[640px] w-[390px] flex-col">
          <MobileFileLink absolutePath="/repo/growing.txt" />
        </div>,
      );
      await expect
        .element(screen.getByRole("link", { name: "Open in native viewer" }))
        .toBeVisible();
      const bar = page.elementLocator(screen.container.querySelector("[data-mobile-action-bar]")!);
      await expect.element(bar.getByRole("link", { name: "Native preview" })).toBeVisible();
      await expect.element(bar.getByRole("link", { name: "Download" })).toBeVisible();
      await expect.element(bar.getByRole("link", { name: "Reveal in Files" })).toBeVisible();
    }

    mode = "binary";
    {
      await using screen = await render(
        <div className="flex h-[640px] w-[390px] flex-col">
          <MobileFileLink absolutePath="/repo/data.bin" />
        </div>,
      );
      await expect.element(screen.getByText(/Binary file preview unavailable/)).toBeVisible();
      await expect
        .element(screen.getByRole("link", { name: "Open in native viewer" }))
        .toBeVisible();
      const bar = page.elementLocator(screen.container.querySelector("[data-mobile-action-bar]")!);
      await expect.element(bar.getByRole("link", { name: "Native preview" })).toBeVisible();
      await expect
        .element(bar.getByRole("link", { name: "Download" }))
        .toHaveAttribute("download", "data.bin");
      await expect.element(bar.getByRole("link", { name: "Reveal in Files" })).toBeVisible();
    }
  });
});
