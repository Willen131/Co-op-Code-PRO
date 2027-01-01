import * as NodeAssert from "node:assert/strict";
import * as NodeEvents from "node:events";
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodeNet from "node:net";
import * as NodeSqlite from "node:sqlite";
import { answerBeforeDeletion, deleteFamily } from "./deletion.mjs";

function loadPlaywright() {
  const override = process.env.PLAYWRIGHT_MODULE_PATH;
  if (override) return NodeModule.createRequire(import.meta.url)(override);
  const pkg = "playwright";
  for (const base of [import.meta.url, new URL("../../apps/web/package.json", import.meta.url)]) {
    try {
      return NodeModule.createRequire(base)(pkg);
    } catch (error) {
      if (error?.code !== "MODULE_NOT_FOUND") throw error;
    }
  }
  throw new Error(
    "Playwright package not found; install workspace dependencies or set PLAYWRIGHT_MODULE_PATH.",
  );
}

const { chromium } = loadPlaywright();

const target = new URL(process.argv[2]);
const scenario = process.argv[3];
const delegationOnly = scenario === "C" || scenario === "F";
const checkPlan = scenario === "E" || scenario === "G";
const deletion = ["H", "H-child", "H-direct", "H-batch", "H-keep"].includes(scenario);
const draft = "private unsubmitted draft";
const clients = new Set();

// Chromium offline mode alone leaves established WebSockets alive. Drop the actual
// TCP connections without rewriting the origin, WebSocket frames or HTTP bytes.
const proxy = NodeNet.createServer((client) => {
  const upstream = NodeNet.connect(Number(target.port), target.hostname);
  clients.add(client);
  client.on("close", () => {
    clients.delete(client);
    upstream.destroy();
  });
  upstream.on("close", () => client.destroy());
  client.on("error", () => client.destroy());
  upstream.on("error", () => upstream.destroy());
  client.pipe(upstream).pipe(client);
});
proxy.listen(0, "127.0.0.1");
await NodeEvents.once(proxy, "listening");
proxy.unref();
const browser = await chromium.launch({
  executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
  args: [
    "--no-proxy-server",
    "--host-resolver-rules=MAP " + target.host + " 127.0.0.1:" + proxy.address().port,
  ],
});
const context = await browser.newContext({
  locale: "en-US",
  viewport: { width: 1440, height: 1000 },
});
const page = await context.newPage();
page.setDefaultTimeout(15000);
const errors = [];
page.on("websocket", (socket) => {
  if (scenario === "G")
    socket.on("framereceived", ({ payload }) => {
      const phases = Array.from(String(payload).matchAll(/"launchPhase":"([^"]+)"/g), (m) => m[1]);
      if (phases.length > 0) NodeFS.appendFileSync("phases.jsonl", JSON.stringify(phases) + "\n");
    });
  socket.on("framesent", ({ payload }) =>
    NodeFS.appendFileSync("sent.jsonl", String(payload) + "\n"),
  );
});
page.on("pageerror", (error) => errors.push(error.message));

const editor = page.locator('[contenteditable="true"]:visible').first();
const cobalt = page.getByRole("button", { name: /Cobalt/ });
const stop = page.getByRole("button", { name: /停止生成|Stop generation/ });
const question = page.locator("[data-pending-user-input-toggle]");
const skip = page.locator("[data-pending-user-input-dismiss]");

async function send(text) {
  await editor.fill(text);
  await editor.press("Enter");
}

async function nextSubscription() {
  const socket = await page.waitForEvent("websocket");
  await socket.waitForEvent("framesent", ({ payload }) =>
    String(payload).includes("orchestration.subscribeThread"),
  );
  return socket;
}

function checkActivePlan(expected) {
  const db = new NodeSqlite.DatabaseSync("userdata/statev2.sqlite", { readOnly: true });
  try {
    const plans = db
      .prepare("SELECT payload_json FROM orchestration_v2_projection_plans WHERE status='active'")
      .all()
      .map((row) => JSON.parse(row.payload_json));
    NodeFS.appendFileSync("plans.jsonl", JSON.stringify(plans) + "\n");
    NodeAssert.equal(plans.length, 1);
    NodeAssert.deepEqual(
      plans[0].steps.map((step) => step.status),
      expected,
    );
  } finally {
    db.close();
  }
}

function snapshotLaunches() {
  const db = new NodeSqlite.DatabaseSync("userdata/statev2.sqlite", { readOnly: true });
  try {
    const rows = db
      .prepare(
        "SELECT status,thread_id,json_extract(payload_json,'$.launchPhase') phase FROM orchestration_v2_projection_runs WHERE thread_id<>'thr_journey'",
      )
      .all();
    NodeFS.appendFileSync("launches.jsonl", JSON.stringify(rows) + "\n");
    return rows;
  } finally {
    db.close();
  }
}

async function capturePhase(phase, path) {
  const label = page.locator('[data-task-plan-body] [data-launch-phase="' + phase + '"]').first();
  await label.waitFor({ timeout: 5000 });
  await label.scrollIntoViewIfNeeded();
  const text = await label.innerText();
  NodeAssert.ok(text.trim());
  NodeFS.appendFileSync("labels.jsonl", JSON.stringify({ phase, text }) + "\n");
  const rows = snapshotLaunches();
  NodeAssert.ok(rows.some((row) => row.phase === phase));
  await page.screenshot({ path });
}

async function reconnect() {
  const refreshed = nextSubscription();
  await page.reload();
  const previous = await refreshed;
  await cobalt.waitFor();
  await context.setOffline(true);
  NodeAssert.ok(clients.size > 0);
  for (const client of clients) client.destroy();
  const retry = page.getByRole("button", { name: /立即重试|Retry now/i });
  await retry.waitFor();
  const connected = nextSubscription();
  await context.setOffline(false);
  const socket = await connected;
  NodeAssert.notEqual(socket, previous);
  await retry.waitFor({ state: "hidden" });
  await cobalt.waitFor();
  NodeAssert.equal(await question.count(), 1);
  await page.screenshot({ path: "reconnected.png" });
  if (checkPlan) checkActivePlan(["completed", "running", "pending"]);
  await stop.click();
  await stop.waitFor({ state: "hidden" });
  await question.waitFor({ state: "detached" });
  if (checkPlan) checkActivePlan(["completed", "pending", "pending"]);
  await send("NEXT");
  if (checkPlan) {
    await page.getByText("Old request rejected.").first().waitFor();
    NodeAssert.equal(await question.count(), 0);
    checkActivePlan(["completed", "completed", "running"]);
    await page.screenshot({ path: "resumed.png" });
    NodeFS.writeFileSync("resumed", "ok");
  }
  return "The next turn completed.";
}

async function dismiss() {
  const panel = page.locator("[data-pending-user-input-panel=true]");
  const custom = panel.locator("button:has([data-custom-answer-icon])");
  NodeAssert.equal(await custom.count(), 1);
  NodeAssert.equal(await panel.getAttribute("data-pending-user-input-shortcut-digits"), "123");
  NodeAssert.equal(await panel.getByText(/其他（自己输入）|Other \(type your own\)/).count(), 0);
  // Keep both inputs in the same browser task so host scheduling can't consume the 200ms window.
  const elapsed = await cobalt.evaluate(async (option, digit) => {
    const own = option
      .closest("[data-pending-user-input-panel]")
      .querySelector("button:has([data-custom-answer-icon])");
    option.click();
    const start = performance.now();
    await Promise.resolve();
    if (option.getAttribute("aria-pressed") !== "true") throw new Error("Preset did not activate");
    if (digit) document.dispatchEvent(new KeyboardEvent("keydown", { key: "3", bubbles: true }));
    else own.click();
    return performance.now() - start;
  }, scenario === "B-esc");
  NodeAssert.ok(elapsed < 200, `Late custom input after ${elapsed}ms`);
  const inline = panel.locator("textarea[data-pending-user-input-custom]");
  NodeAssert.equal(await inline.evaluate((field) => field === document.activeElement), true);
  await inline.press("Enter");
  await page.waitForTimeout(300);
  NodeAssert.equal(await custom.getAttribute("aria-pressed"), "true");
  NodeAssert.equal(await cobalt.getAttribute("aria-pressed"), "false");
  await cobalt.click();
  const standard = page.getByRole("button", { name: /Standard/ });
  await standard.waitFor();
  await custom.click();
  await inline.fill(draft);
  await inline.dispatchEvent("keydown", { key: "Enter", keyCode: 229, isComposing: true });
  NodeAssert.equal(await inline.inputValue(), draft);
  await inline.press("Escape");
  NodeAssert.equal(await inline.inputValue(), draft);
  NodeAssert.equal(await question.count(), 1);
  await page.screenshot({ path: "draft.png" });
  if (scenario === "B-esc") {
    await standard.press("Escape");
  } else {
    await skip.click();
  }
  await page.getByText("Provider continued.").first().waitFor();
  await question.waitFor({ state: "detached" });
  NodeAssert.equal((await editor.innerText()).trim(), "");
  await page.screenshot({ path: "continued.png" });
  await editor.fill("STEER");
  await page.getByRole("button", { name: /引导当前执行|Steer message/ }).click();
  return "Steer received.";
}

async function approveSession() {
  await page.screenshot({ path: "question.png" });
  await cobalt.click();
  await page
    .locator("[data-pending-user-input-panel=true]")
    .getByRole("button", { name: /^提交$|^Submit( answer)?$/ })
    .click();
  await page
    .getByText(/Exit plan mode|Approve the design/)
    .first()
    .waitFor();
  await page.screenshot({ path: "exit.png" });
  await page
    .getByRole("button", { name: /允许一次|Allow once/ })
    .first()
    .click();
  await page.getByText("Plan approved.").first().waitFor();
  await stop.waitFor({ state: "hidden" });
  await send("IMPLEMENT");
  await page.getByRole("button", { name: /更多审批选项|More approval options/ }).click();
  await page.screenshot({ path: "session.png" });
  await page
    .getByText(/本会话|本次会话|this session/)
    .first()
    .click();
  return "Repeated read completed.";
}

try {
  const auth = await context.request.post(target.origin + "/api/auth/browser-session", {
    data: { desktopBootstrapToken: NodeFS.readFileSync(0, "utf8") },
  });
  NodeAssert.equal(auth.status(), 200);
  await page.goto(target.origin);
  await page.getByText("Journey requests", { exact: true }).first().click();
  await page.getByRole("heading", { name: "Journey requests", exact: true }).waitFor();
  const closeWarning = page.getByRole("button", {
    name: /关闭 (Codex|Grok) 提供方警告|Dismiss (Codex|Grok) provider warning/i,
  });
  if (await closeWarning.isVisible()) await closeWarning.click();
  if (scenario !== "A") await send("BEGIN");
  if (scenario === "G") {
    await page.getByText("Dispatch queued.").first().waitFor();
    const trigger = page.locator("[data-task-plan-header-trigger]");
    if ((await trigger.getAttribute("aria-expanded")) !== "true") await trigger.click();
    const details = page.locator("[data-task-plan-body]");
    await details.waitFor();
    await capturePhase("queued_for_slot", "queued.png");
    NodeFS.writeFileSync("batch", "ready");
    await capturePhase("rate_limited_backoff", "pressure.png");
    await trigger.click();
  }
  if (delegationOnly || scenario === "G") {
    await page.getByText("Delegation batch sent.").first().waitFor({ timeout: 27000 });
    await page.screenshot({ path: "delegated.png" });
    if (scenario === "C") {
      await page
        .getByRole("button", { name: /接管|Take over now/ })
        .first()
        .click();
      await page
        .getByRole("button", { name: /允许一次|Allow once/ })
        .first()
        .waitFor();
      await page.screenshot({ path: "takeover.png" });
    }
    await page
      .getByRole("button", { name: /允许一次|Allow once/ })
      .first()
      .click();
    await page.getByRole("button", { name: /打开问题|Open question/ }).click();
    await cobalt.waitFor();
    if (scenario === "G" || scenario === "C") {
      await cobalt.click();
      await page.getByRole("button", { name: /Standard/ }).click();
      await page
        .locator("[data-pending-user-input-panel=true]")
        .getByRole("button", { name: /^提交$|^Submit( answers)?$/ })
        .click();
    } else await skip.click();
    await question.waitFor({ state: "detached" });
    await page.screenshot({ path: "child.png" });
    NodeFS.writeFileSync("answered", "ok");
    await page.getByText("Journey requests", { exact: true }).first().click();
  }
  if (!delegationOnly) await cobalt.waitFor({ timeout: deletion ? 45000 : 15000 });
  const finalText =
    scenario === "A"
      ? await approveSession()
      : delegationOnly
        ? "The next turn completed."
        : deletion
          ? await answerBeforeDeletion(page)
          : scenario === "D" || checkPlan
            ? await reconnect()
            : await dismiss();
  const reply = page.getByText(finalText).first();
  await reply.waitFor();
  await stop.waitFor({ state: "hidden" });
  await page.reload();
  await reply.waitFor();
  if (await closeWarning.isVisible()) await closeWarning.click();
  if (checkPlan || delegationOnly) {
    const complete = page
      .locator("[data-task-plan-header-trigger]")
      .filter({ hasText: /3\s*\/\s*3/ })
      .last();
    if ((await complete.getAttribute("aria-expanded")) !== "true") await complete.click();
    const body = page.locator("[data-task-plan-body]").last();
    const summary = body
      .locator("details:not([open]) > summary")
      .filter({ hasText: /已完成步骤|Completed steps/ });
    if (await summary.isVisible()) await summary.click();
    for (const title of ["Started journey", "Collect decisions", "Finish journey"]) {
      await body
        .locator('[data-task-plan-step-title][data-status="completed"]')
        .filter({ hasText: title })
        .first()
        .waitFor();
    }
  }
  NodeAssert.equal(await question.count(), 0);
  NodeAssert.equal(await skip.count(), 0);
  NodeAssert.equal((await editor.innerText()).trim(), "");
  if (deletion) await deleteFamily(page, editor, scenario);
  NodeAssert.ok(!NodeFS.readFileSync("sent.jsonl", "utf8").includes(draft));
  NodeAssert.deepEqual(errors, []);
  await page.screenshot({ path: "completed.png" });
} catch (error) {
  console.log(await page.locator("body").ariaSnapshot());
  await page.screenshot({ path: "failed.png" });
  throw error;
} finally {
  await browser.close();
  proxy.close();
}
