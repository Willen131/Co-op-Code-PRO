import * as NodeAssert from "node:assert/strict";
import { dismissProviderWarning } from "./helpers.mjs";

export async function runChatChecks(page, recorder) {
  await recorder.run("chat-open-and-final-turn", page, "01-chat-initial.png", async () => {
    await page.getByText("Preview Journey Thread", { exact: true }).first().click();
    await page.getByRole("heading", { name: "Preview Journey Thread", exact: true }).waitFor();
    await dismissProviderWarning(page);
    await page.getByText("PREVIEW_FINAL_TURN_READY").first().waitFor({ timeout: 15000 });
    const linkCount = await page.locator("a.chat-markdown-file-link").count();
    NodeAssert.ok(linkCount >= 10, `Expected >= 10 markdown file links, found ${linkCount}`);
    return { linkCount };
  });

  await recorder.run("active-todo-list", page, "02-todo-list.png", async () => {
    const trigger = page.locator("[data-task-plan-header-trigger]").last();
    await trigger.waitFor({ state: "visible", timeout: 12000 });
    if ((await trigger.getAttribute("aria-expanded")) !== "true") {
      await trigger.click();
    }
    const body = page.locator("[data-task-plan-body]").last();
    await body.waitFor({ state: "visible" });
    const completedDetails = body.locator("details:not([open]) > summary");
    if ((await completedDetails.count()) > 0 && (await completedDetails.first().isVisible())) {
      await completedDetails.first().click();
    }
    const expected = [
      ["Audit workspace fixtures", "completed"],
      ["Verify file previews and work groups", "pending"],
      ["Confirm disconnect recovery and stress loop", "pending"],
    ];
    for (const [title, status] of expected) {
      await body
        .locator(`[data-task-plan-step-title][data-status="${status}"]`)
        .filter({ hasText: title })
        .first()
        .waitFor({ state: "visible", timeout: 8000 });
    }
    const summaryText = (await trigger.innerText()).trim();
    NodeAssert.match(
      summaryText,
      /1\s*\/\s*3/,
      `Expected 1/3 active todo progress, got: ${summaryText}`,
    );
    await trigger.click();
    return { summaryText, stepsVerified: expected.length };
  });

  await recorder.run("failed-work-group-expand", page, "03-failed-work-group.png", async () => {
    await page.getByText("FAILED_GROUP_SUMMARY").first().scrollIntoViewIfNeeded();
    const failRun = page
      .locator("button[aria-expanded]")
      .filter({ hasText: /工作了|Worked for/i })
      .nth(1);
    await failRun.scrollIntoViewIfNeeded();
    if ((await failRun.getAttribute("aria-expanded")) !== "true") {
      await failRun.click();
    }
    const failedGroupBtn = page
      .locator(
        'button[aria-expanded][aria-label*="工具调用失败"], button[aria-expanded][aria-label*="tool call failed"]',
      )
      .last();
    await failedGroupBtn.waitFor({ state: "visible", timeout: 10000 });
    const groupLabel = await failedGroupBtn.getAttribute("aria-label");
    await failedGroupBtn.click();
    const failedCmdRow = page.getByText(/执行 verify-checksum 命令|verify-checksum/i).first();
    await failedCmdRow.waitFor({ state: "visible", timeout: 10000 });
    await failedCmdRow.click();
    await page
      .getByText("FAILED_TOOL_OUTPUT_MARKER_E42")
      .first()
      .waitFor({ state: "visible", timeout: 10000 });
    await page
      .getByText(/verify-follow-up --unfinished/)
      .first()
      .waitFor({ state: "visible", timeout: 8000 });
    await failedGroupBtn.click();
    await failRun.click();
    return { groupLabel, verifiedFailedOutput: "FAILED_TOOL_OUTPUT_MARKER_E42" };
  });

  await recorder.run(
    "deferred-210-tools-work-expand",
    page,
    "04-work-210-expanded.png",
    async () => {
      await page.getByText("BULK_SWEEP_DONE").first().scrollIntoViewIfNeeded();
      const bulkRun = page
        .locator("button[aria-expanded]")
        .filter({ hasText: /工作了|Worked for/i })
        .first();
      await bulkRun.scrollIntoViewIfNeeded();
      if ((await bulkRun.getAttribute("aria-expanded")) !== "true") {
        await bulkRun.click();
      }
      const innerGroupBtn = page
        .locator("button[aria-expanded]")
        .filter({ hasText: /210/ })
        .first();
      await innerGroupBtn.waitFor({ state: "visible", timeout: 15000 });
      const summaryLabel = (await innerGroupBtn.innerText()).trim();
      await innerGroupBtn.click();
      const scrollRegion = page.locator("[data-tool-group-scroll]").first();
      await scrollRegion.waitFor({ state: "visible", timeout: 15000 });
      const firstCmdRow = scrollRegion.getByText(/执行 echo 命令|echo/i).first();
      await firstCmdRow.waitFor({ state: "visible", timeout: 15000 });
      await firstCmdRow.click();
      await page
        .getByText(/BULK_TOOL_OUT_\d{3}/)
        .first()
        .waitFor({ state: "visible", timeout: 12000 });
      const visibleToolRows = await scrollRegion.getByText(/执行 echo 命令|echo/i).count();
      NodeAssert.ok(
        visibleToolRows >= 3,
        `Expected visible tool rows >= 3, got ${visibleToolRows}`,
      );
      await innerGroupBtn.click();
      await bulkRun.click();
      return { summaryLabel, visibleToolRows };
    },
  );

  await recorder.run("history-load-earlier-turns", page, "05-history-loaded.png", async () => {
    await dismissProviderWarning(page);
    const earlyMarker = page.getByText("EARLY_TURN_01_MARKER").first();
    NodeAssert.equal(
      await earlyMarker.count(),
      0,
      "EARLY_TURN_01_MARKER should not be present before paging",
    );
    const loadBtn = page
      .getByRole("button", { name: /Load earlier turns|加载更早的轮次/i })
      .first();
    let pagesTriggered = 0;
    const scrollTimelineTop = async () => {
      await page.evaluate(() => {
        for (const el of document.querySelectorAll("div")) {
          if (el.scrollHeight > el.clientHeight + 200 && el.scrollTop > 0) {
            el.scrollTop = 0;
          }
        }
      });
    };
    while (pagesTriggered < 6) {
      await scrollTimelineTop();
      await page.waitForTimeout(250);
      if ((await earlyMarker.count()) > 0) break;
      if ((await loadBtn.count()) > 0 && (await loadBtn.isVisible())) {
        await loadBtn.click();
        pagesTriggered += 1;
        await page.waitForFunction(
          () => {
            const btn = document.querySelector(
              'button[aria-label="Load earlier turns"], button[aria-label="加载更早的轮次"]',
            );
            return btn === null || !btn.hasAttribute("disabled");
          },
          null,
          { timeout: 15000 },
        );
      } else {
        pagesTriggered += 1;
      }
      await scrollTimelineTop();
      if ((await earlyMarker.count()) > 0) break;
    }
    await scrollTimelineTop();
    await earlyMarker.waitFor({ state: "visible", timeout: 10000 });
    return { pagesTriggered, loadedEarlyTurn01: true };
  });
}
