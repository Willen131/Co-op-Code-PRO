import * as NodeAssert from "node:assert/strict";
import { clickChatLink, clickTreeRow, waitForCodeText } from "./helpers.mjs";

export async function runFileChecks(page, recorder) {
  await recorder.run(
    "workspace-file-line-col-reveal",
    page,
    "06-workspace-line-col.png",
    async () => {
      await clickChatLink(page, "service.ts");
      await waitForCodeText(page, "PREVIEW_LINE_42_EXACT_TOKEN");
      const revealedLine = await page.evaluate(() => {
        const scan = (root) => {
          const hit = root.querySelector('[data-file-link-reveal][data-line="42"]');
          if (hit) return hit.getAttribute("data-line");
          for (const el of root.querySelectorAll("*")) {
            if (el.shadowRoot) {
              const nested = scan(el.shadowRoot);
              if (nested) return nested;
            }
          }
          return null;
        };
        return scan(document);
      });
      NodeAssert.equal(revealedLine, "42", "Expected line 42 to carry data-file-link-reveal");
      const crumbs = await page
        .locator("[data-file-breadcrumbs] [data-file-crumb]")
        .allInnerTexts();
      NodeAssert.ok(
        crumbs.some((c) => c.includes("service.ts")),
        `Breadcrumbs missing service.ts: ${crumbs}`,
      );
      return { revealedLine, crumbs };
    },
  );

  await recorder.run("directory-breadcrumbs-navigation", page, "07-breadcrumbs.png", async () => {
    const browseAlpha = page.getByRole("button", { name: /Browse alpha|浏览 alpha/i }).first();
    await browseAlpha.waitFor({ state: "visible", timeout: 10000 });
    await browseAlpha.click();
    const helperItem = page.getByRole("menuitemradio", { name: /helper\.ts/i }).first();
    await helperItem.waitFor({ state: "visible", timeout: 10000 });
    await helperItem.click();
    await waitForCodeText(page, "SIBLING_HELPER_VERIFIED");

    const alphaCrumb = page
      .locator("[data-file-breadcrumbs] button")
      .filter({ hasText: /^alpha$/ })
      .first();
    await alphaCrumb.click();
    await page
      .locator("[data-file-browser-panel]")
      .first()
      .waitFor({ state: "visible", timeout: 10000 });
    await clickTreeRow(page, "src/alpha/service.ts");
    await waitForCodeText(page, "PREVIEW_LINE_42_EXACT_TOKEN");
    return { siblingOpened: "helper.ts", folderNavigated: "alpha" };
  });

  await recorder.run("context-menu-chat-and-tree", page, "08-context-menu.png", async () => {
    const link = page.locator('a.chat-markdown-file-link[href*="service.ts"]').last();
    await link.scrollIntoViewIfNeeded();
    await link.click({ button: "right" });
    const copyPathItem = page.getByRole("menuitem", { name: /Copy .*path|复制.*路径/i }).first();
    await copyPathItem.waitFor({ state: "visible", timeout: 8000 });
    await page.keyboard.press("Escape");

    await clickTreeRow(page, "src/alpha/service.ts", { rightClick: true });
    const copyMention = page.getByRole("menuitem", { name: /Copy mention|复制提及/i }).first();
    await copyMention.waitFor({ state: "visible", timeout: 8000 });
    const addToChat = page.getByRole("menuitem", { name: /Add to chat|添加到对话/i }).first();
    await addToChat.click();
    const editor = page.locator('[contenteditable="true"]:visible').first();
    const composerText = (await editor.innerText()).trim();
    NodeAssert.ok(
      composerText.includes("service.ts"),
      `Expected composer mention of service.ts, got: ${composerText}`,
    );
    await editor.fill("");
    return { composerMentionAdded: composerText };
  });

  await recorder.run("workspace-directory-click", page, "09-workspace-dir.png", async () => {
    await clickChatLink(page, "nested");
    await page
      .locator("[data-file-browser-panel]")
      .first()
      .waitFor({ state: "visible", timeout: 10000 });
    await clickTreeRow(page, "docs/nested/guide.md");
    await waitForCodeText(page, "NESTED_GUIDE_CONTENT_OK");
    return { openedFromDir: "docs/nested/guide.md" };
  });

  await recorder.run("host-regular-file-preview", page, "10-host-regular.png", async () => {
    await clickChatLink(page, "host-regular.txt");
    await waitForCodeText(page, "HOST_REGULAR_CONTENT_VERIFIED_777");
    return { content: "HOST_REGULAR_CONTENT_VERIFIED_777" };
  });

  await recorder.run("host-hardlink-preview", page, "11-host-hardlink.png", async () => {
    await clickChatLink(page, "host-hardlink.txt");
    await waitForCodeText(page, "HOST_HARDLINK_CONTENT_VERIFIED_991", 8000);
    return { content: "HOST_HARDLINK_CONTENT_VERIFIED_991" };
  });

  await recorder.run("host-folder-breadcrumbs", page, "12-host-folder.png", async () => {
    await clickChatLink(page, "host-folder");
    await page
      .locator("[data-file-browser-panel]")
      .first()
      .waitFor({ state: "visible", timeout: 8000 });
    await clickTreeRow(page, "chapter/");
    await clickTreeRow(page, "chapter/leaf.txt");
    await waitForCodeText(page, "HOST_NESTED_LEAF_OK");
    const parent = page
      .locator("[data-file-breadcrumbs] button")
      .filter({ hasText: /^host-folder$/ });
    await parent.click();
    await page.locator("[data-file-browser-panel]").first().waitFor();
    await clickTreeRow(page, "inside.txt");
    await waitForCodeText(page, "HOST_FOLDER_INSIDE_OK");
    return { nested: "chapter/leaf.txt", openedFromHostFolder: "inside.txt" };
  });
}
