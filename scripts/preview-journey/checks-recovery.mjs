import * as NodeAssert from "node:assert/strict";
import { clickChatLink, waitForCodeText } from "./helpers.mjs";

async function waitForNextSubscription(page, timeoutMs = 15000) {
  const socket = await page.waitForEvent("websocket", { timeout: timeoutMs });
  await socket.waitForEvent("framesent", {
    predicate: ({ payload }) => String(payload).includes("orchestration.subscribeThread"),
    timeout: timeoutMs,
  });
  return socket;
}

async function triggerRealDisconnectAndReconnect(page, context, clients, expectRetryButton) {
  const dropped = clients.size;
  NodeAssert.ok(dropped > 0, "Expected live TCP proxy connections before disconnect");
  let resubscribed;
  try {
    await context.setOffline(true);
    for (const client of clients) client.destroy();
    if (expectRetryButton) {
      const retryBtn = page.getByRole("button", { name: /Retry now|立即重试/i }).first();
      await retryBtn.waitFor({ state: "visible", timeout: 12000 });
    }
    resubscribed = waitForNextSubscription(page, 15000);
  } finally {
    await context.setOffline(false);
  }
  await resubscribed;
  if (expectRetryButton) {
    const retryBtn = page.getByRole("button", { name: /Retry now|立即重试/i }).first();
    await retryBtn.waitFor({ state: "hidden", timeout: 15000 });
  }
  return dropped;
}

export async function runRecoveryAndStressChecks(page, context, clients, recorder, stressCycles) {
  await recorder.run("disconnect-and-real-ws-recovery", page, "18-reconnected.png", async () => {
    const droppedConnections = await triggerRealDisconnectAndReconnect(
      page,
      context,
      clients,
      true,
    );
    await page
      .getByText("PREVIEW_FINAL_TURN_READY")
      .first()
      .waitFor({ state: "visible", timeout: 10000 });
    const todoCount = await page.locator("[data-task-plan-header-trigger]").count();
    NodeAssert.ok(todoCount >= 1, "Active todo_list disappeared after reconnect");
    await clickChatLink(page, "service.ts");
    await waitForCodeText(page, "PREVIEW_LINE_42_EXACT_TOKEN", 10000);
    return { droppedConnections, recoveredTodoCount: todoCount };
  });

  await recorder.run(
    "stress-loop-previews-work-reconnect",
    page,
    "19-stress-final.png",
    async () => {
      const cycleTimings = [];
      for (let i = 0; i < stressCycles; i += 1) {
        const t0 = performance.now();
        await clickChatLink(page, "sample.png");
        await page
          .locator('img[alt*="sample.png"]')
          .first()
          .waitFor({ state: "visible", timeout: 10000 });
        await clickChatLink(page, "service.ts");
        await waitForCodeText(page, "PREVIEW_LINE_42_EXACT_TOKEN", 10000);
        await clickChatLink(page, "host-regular.txt");
        await waitForCodeText(page, "HOST_REGULAR_CONTENT_VERIFIED_777", 10000);
        const todoTrigger = page.locator("[data-task-plan-header-trigger]").last();
        await todoTrigger.click();
        await todoTrigger.click();
        if (i === Math.floor(stressCycles / 2)) {
          await triggerRealDisconnectAndReconnect(page, context, clients, false);
        }
        cycleTimings.push(Math.round(performance.now() - t0));
      }
      const maxMs = Math.max(...cycleTimings);
      const avgMs = Math.round(cycleTimings.reduce((sum, n) => sum + n, 0) / cycleTimings.length);
      return { cycles: stressCycles, cycleTimingsMs: cycleTimings, avgMs, maxMs };
    },
  );
}
