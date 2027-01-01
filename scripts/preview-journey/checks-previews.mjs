import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import { clickChatLink, waitForCodeText } from "./helpers.mjs";

export async function runPreviewChecks(page, recorder, assetResponses) {
  await recorder.run("preview-zip-archive", page, "13-preview-zip.png", async () => {
    await clickChatLink(page, "sample.zip");
    const table = page
      .locator('table[aria-label="Archive entries"], table[aria-label="压缩包条目"]')
      .first();
    await table.waitFor({ state: "visible", timeout: 10000 });
    const manifestBtn = table.getByRole("button", { name: "manifest.txt" }).first();
    await manifestBtn.waitFor({ state: "visible", timeout: 8000 });
    await manifestBtn.click();
    await waitForCodeText(page, "ZIP_INNER_MANIFEST_TOKEN_42", 10000);
    return { archiveEntryOpened: "manifest.txt", verifiedToken: "ZIP_INNER_MANIFEST_TOKEN_42" };
  });

  await recorder.run("preview-image-png", page, "14-preview-image.png", async () => {
    await clickChatLink(page, "sample.png");
    const img = page.locator('img[alt*="sample.png"]').first();
    await img.waitFor({ state: "visible", timeout: 10000 });
    await page.waitForFunction(
      () => {
        const el = document.querySelector('img[alt*="sample.png"]');
        return el instanceof HTMLImageElement && el.complete && el.naturalWidth > 0;
      },
      null,
      { timeout: 10000 },
    );
    const dims = await img.evaluate((el) => ({
      naturalWidth: el.naturalWidth,
      naturalHeight: el.naturalHeight,
    }));
    NodeAssert.equal(dims.naturalWidth, 64, "Expected PNG width 64");
    NodeAssert.equal(dims.naturalHeight, 48, "Expected PNG height 48");
    await page
      .getByText(/64\s*×\s*48/)
      .first()
      .waitFor({ state: "visible", timeout: 6000 });
    return dims;
  });

  await recorder.run("preview-pdf-document", page, "15-preview-pdf.png", async () => {
    const beforeCount = assetResponses.length;
    await clickChatLink(page, "sample.pdf");
    const frame = page.locator('iframe[title*="sample.pdf"]').first();
    const pdfCanvas = page.locator("canvas").first();
    await Promise.race([
      frame.waitFor({ state: "visible", timeout: 10000 }),
      pdfCanvas.waitFor({ state: "visible", timeout: 10000 }),
    ]);
    await page.waitForTimeout(400);
    if ((await frame.count()) > 0 && (await frame.isVisible())) {
      const box = await frame.boundingBox();
      NodeAssert.ok(
        box && box.width > 100 && box.height > 100,
        `PDF iframe empty: ${JSON.stringify(box)}`,
      );
      const src = await frame.getAttribute("src");
      NodeAssert.ok(src, "PDF iframe missing src");
      const fetchResp = await page.request.get(src.split("#", 1)[0]);
      NodeAssert.equal(fetchResp.status(), 200, `PDF asset HTTP ${fetchResp.status()}`);
      const ctype = fetchResp.headers()["content-type"] ?? "";
      NodeAssert.ok(ctype.includes("application/pdf"), `Expected application/pdf, got ${ctype}`);
      const bytes = await fetchResp.body();
      NodeAssert.ok(bytes.toString("latin1").includes("PDF_PREVIEW_VERIFIED_CONTENT_2026"));
      return { renderer: "native-iframe", box, contentType: ctype, byteLength: bytes.length };
    }
    const canvasBox = await pdfCanvas.boundingBox();
    NodeAssert.ok(canvasBox && canvasBox.width > 50 && canvasBox.height > 50, "PDF canvas empty");
    return {
      renderer: "pdfjs-canvas",
      canvasBox,
      responsesObserved: assetResponses.length - beforeCount,
    };
  });

  await recorder.run("preview-large-text-over-1mb", page, "16-preview-large-text.png", async () => {
    const fullAssetPromise = page.waitForResponse(
      (res) => res.url().includes("/api/assets/") && res.url().includes("large.log"),
      { timeout: 12000 },
    );
    await clickChatLink(page, "large.log");
    await page
      .getByText(/Full file|完整文件/i)
      .first()
      .waitFor({ state: "visible", timeout: 10000 });
    await waitForCodeText(page, "LARGE_HEAD_MARKER_LINE_1", 10000);
    const fullResp = await fullAssetPromise;
    NodeAssert.equal(fullResp.status(), 200, `Large text asset HTTP ${fullResp.status()}`);
    const fullText = await fullResp.text();
    NodeAssert.ok(
      fullText.includes("LARGE_TAIL_MARKER_PAST_1MB"),
      "Full large.log asset response missing tail marker past 1MB",
    );
    return { status: fullResp.status(), byteLength: fullText.length, tailVerified: true };
  });

  await recorder.run("preview-binary-bundle", page, "17-preview-bundle.png", async () => {
    await clickChatLink(page, "release.bundle");
    await page
      .getByText(/No preview for this file|此文件无法预览/i)
      .first()
      .waitFor({ state: "visible", timeout: 10000 });
    await page
      .getByText(/bundle/i)
      .first()
      .waitFor({ state: "visible", timeout: 6000 });
    const saveBtn = page.getByRole("button", { name: /Save file|保存文件/i }).first();
    await saveBtn.waitFor({ state: "visible", timeout: 8000 });
    const assetPromise = page.waitForResponse(
      (res) => res.url().includes("/api/assets/") && res.url().includes("release.bundle"),
      { timeout: 10000 },
    );
    const downloadPromise = page.waitForEvent("download", { timeout: 10000 });
    await saveBtn.click();
    const [assetResp, download] = await Promise.all([assetPromise, downloadPromise]);
    NodeAssert.equal(
      assetResp.status(),
      200,
      `Expected 200 download for .bundle, got ${assetResp.status()}`,
    );
    const needle = Buffer.from("PREVIEW_BUNDLE_BINARY_PAYLOAD");
    const savedPath = await download.path();
    NodeAssert.ok(savedPath, "Expected downloaded file path for release.bundle");
    const savedBytes = NodeFS.readFileSync(savedPath);
    const contentLength = assetResp.headers()["content-length"] ?? "";
    const method = assetResp.request().method();
    NodeAssert.ok(
      savedBytes.includes(needle),
      `Bundle saved file mismatch (method=${method}, cl=${contentLength}, len=${savedBytes.length}, head=${savedBytes.subarray(0, 32).toString("hex")})`,
    );
    await download.delete();
    return {
      status: assetResp.status(),
      method,
      contentLength,
      byteLength: savedBytes.length,
      suggestedFilename: download.suggestedFilename(),
    };
  });
}
