import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodeSqlite from "node:sqlite";

const requireWeb = NodeModule.createRequire(
  new URL("../../apps/web/package.json", import.meta.url),
);
const { chromium } = requireWeb(process.env.PLAYWRIGHT_MODULE_PATH ?? "playwright");
const [, , origin, thread, prompt] = process.argv;
NodeAssert.match(origin, /^http:\/\/127\.0\.0\.1:[1-9]\d*$/);
const notes = "Use warm tones\nKeep the border white";
const answers = { q0: "Coral", q1: notes };
const questions = "Choose a color\n\nProvide notes";
const body = "Coral\n\n" + notes;
const button = (root, name) => root.getByRole("button", { name });

function checkRuns(db, states) {
  const runs = db
    .prepare(
      "SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id=? ORDER BY ordinal",
    )
    .all(thread)
    .map((row) => JSON.parse(row.payload_json));
  NodeAssert.deepEqual(
    runs.map((run) => run.status),
    states,
  );
  return runs;
}

async function checkQuestion(root) {
  const show = button(root, /^(Show question|显示问题)$/);
  NodeAssert.equal(await show.getAttribute("aria-expanded"), "false");
  const id = await show.getAttribute("aria-controls");
  await show.click();
  const revealed = root.locator('[id="' + id + '"]');
  await revealed.waitFor();
  NodeAssert.equal(await revealed.textContent(), questions);
  await button(root, /^(Hide question|隐藏提问)$/).click();
  await revealed.waitFor({ state: "hidden" });
}

async function exercise(page, db, commands) {
  await page.goto(origin);
  await page.getByText("Journey requests", { exact: true }).first().click();
  await page.getByRole("heading", { name: "Journey requests", exact: true }).waitFor();
  const panel = page.locator("[data-pending-user-input-panel=true]");
  await panel.getByText("Choose a color", { exact: true }).first().waitFor();
  await page.getByText("Still preparing the palette.", { exact: true }).first().waitFor();
  const [first] = checkRuns(db, ["running"]);
  const pending = db
    .prepare(
      "SELECT runtime_request_id FROM orchestration_v2_projection_runtime_requests " +
        "WHERE thread_id=? AND status='pending' AND kind='user_input' " +
        "AND json_extract(payload_json,'$.responseCapability.type')='message'",
    )
    .all(thread);
  NodeAssert.equal(pending.length, 1);
  const requestId = pending[0].runtime_request_id;
  await button(panel, /Coral/).click();
  await panel.getByText("Provide notes", { exact: true }).first().waitFor();
  await panel.locator("textarea[data-pending-user-input-custom]").fill(notes);
  await panel.locator("[data-pending-user-input-advance]").click();
  await panel.waitFor({ state: "detached" });

  const row = page.locator("[data-thread-queue] > ol > li");
  async function verifyQueue() {
    await row
      .getByText(/^(Answer queued until the current turn ends|提问回复（等待当前轮次结束后发送）)$/)
      .waitFor();
    NodeAssert.equal(await row.count(), 1);
    const preview = row.locator("p");
    await preview.filter({ hasText: body }).waitFor();
    NodeAssert.equal(await preview.textContent(), body);
    NodeAssert.equal(await button(row, /^(Edit queued message|编辑排队消息)$/).count(), 0);
    await checkQuestion(row);
    const [active, queued] = checkRuns(db, ["running", "queued"]);
    NodeAssert.equal(active.id, first.id);
    NodeAssert.equal(queued.userMessageId, "async-answer:" + requestId);
    return queued.id;
  }
  const queuedId = await verifyQueue();
  await row.hover();
  await button(row, /^(Remove queued message|移除排队消息)$/).click();
  const dialog = page.getByRole("alertdialog");
  await dialog.getByText(/^(Remove queued answer\?|移除待发送的提问回复？)$/).waitFor();
  await button(dialog, /^(Keep answer|保留回复)$/).click();
  await dialog.waitFor({ state: "hidden" });
  await page.reload();
  NodeAssert.equal(await verifyQueue(), queuedId);
  NodeAssert.equal(await panel.count(), 0);
  NodeAssert.equal(commands.length, 1);
  const [response] = commands;
  NodeAssert.equal(response.type, "runtime-request.respond");
  NodeAssert.equal(response.threadId, thread);
  NodeAssert.equal(response.requestId, requestId);
  NodeAssert.deepEqual(response.answers, answers);

  NodeFS.writeFileSync("release", queuedId, { flag: "wx" });
  await page.getByText("Palette instructions received.", { exact: true }).first().waitFor();
  await button(page, /Stop generation|停止生成/).waitFor({ state: "hidden" });
  async function verifyTimeline() {
    const bubble = page.locator("[data-user-message-bubble]").filter({
      has: page.getByText(/^(Your answer|你的提问回复)$/),
    });
    await bubble.waitFor();
    NodeAssert.equal(await row.count(), 0);
    NodeAssert.equal(await panel.count(), 0);
    const text = await bubble.locator("[data-user-message-body]").innerText();
    NodeAssert.equal(text.replace(/\s+/g, " "), body.replace(/\s+/g, " "));
    await checkQuestion(bubble);
  }
  await verifyTimeline();
  await page.reload();
  await verifyTimeline();
  const [original, promoted] = checkRuns(db, ["completed", "completed"]);
  NodeAssert.deepEqual([original.id, promoted.id], [first.id, queuedId]);
  const editor = page.locator('[contenteditable="true"]:visible').first();
  await editor.click();
  await editor.press("ArrowUp");
  await editor.filter({ hasText: prompt }).waitFor();
  NodeAssert.equal(await editor.textContent(), prompt);
  NodeAssert.equal(commands.length, 1);
}

// Playwright launches Chromium with its private debugging pipe.
const browser = await chromium.launch({
  executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
  args: ["--no-proxy-server", "--disable-background-networking"],
});
try {
  const context = await browser.newContext({
    locale: "en-US",
    viewport: { width: 1440, height: 1000 },
    serviceWorkers: "block",
  });
  await context.route("**/*", (route) =>
    new URL(route.request().url()).origin === origin ? route.continue() : route.abort(),
  );
  const auth = await context.request.post(origin + "/api/auth/browser-session", {
    data: { desktopBootstrapToken: NodeFS.readFileSync(0, "utf8") },
  });
  NodeAssert.equal(auth.status(), 200);
  const page = await context.newPage();
  page.setDefaultTimeout(20000);
  const errors = [];
  const commands = [];
  page.on("pageerror", (error) => errors.push(error.message));
  page.on("websocket", (socket) => {
    socket.on("framesent", ({ payload }) => {
      if (!String(payload).includes("orchestration.dispatchCommand")) return;
      const rpc = JSON.parse(String(payload));
      if (
        rpc.tag === "orchestration.dispatchCommand" &&
        (rpc.payload.type === "runtime-request.respond" ||
          rpc.payload.type.startsWith("queued-run."))
      ) {
        commands.push(rpc.payload);
      }
    });
  });
  const db = new NodeSqlite.DatabaseSync("userdata/statev2.sqlite", { readOnly: true });
  try {
    await exercise(page, db, commands);
    NodeAssert.deepEqual(errors, []);
  } finally {
    db.close();
  }
} finally {
  await browser.close();
}
