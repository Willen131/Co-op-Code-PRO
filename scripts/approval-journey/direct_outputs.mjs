import * as NodeAssert from "node:assert/strict";
import * as NodeEvents from "node:events";
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodeNet from "node:net";
import * as NodePath from "node:path";
import { dismissProviderWarning } from "../preview-journey/helpers.mjs";

const { chromium } = NodeModule.createRequire(
  new URL("../../apps/web/package.json", import.meta.url),
)("playwright");
const { port, mcpPort, token, bearer, workspace } = JSON.parse(NodeFS.readFileSync(0, "utf8"));
const origin = `http://127.0.0.1:${port}`;
const turns = 17;
const runs = new Set();
const checkpoints = new Set();
let requestId = 0;

async function call(name, args) {
  const id = ++requestId;
  const response = await fetch(`http://127.0.0.1:${mcpPort}/mcp`, {
    method: "POST",
    redirect: "error",
    signal: AbortSignal.timeout(35000),
    headers: {
      Authorization: `Bearer ${bearer}`,
      Accept: "application/json, text/event-stream",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({
      jsonrpc: "2.0",
      id,
      method: "tools/call",
      params: { name, arguments: args },
    }),
  });
  const body = await response.json();
  if (!response.ok || body.error || body.result?.isError) {
    throw new Error(
      `${name} failed (HTTP ${response.status}): ${JSON.stringify(body).slice(0, 600)}`,
    );
  }
  NodeAssert.equal(body.id, id);
  NodeAssert.ok(body.result.structuredContent, name);
  return body.result.structuredContent;
}

async function approve(page, name, args) {
  const pending = await call(name, { ...args, waitMs: 0 });
  NodeAssert.equal(pending.status, "approval_pending");
  NodeAssert.ok(pending.requestId);
  const allow = page.getByRole("button", { name: /^(Allow once|允许一次)$/ });
  await allow.click();
  await allow.waitFor({ state: "hidden" });
  return call(name, { ...args, requestId: pending.requestId, waitMs: 20000 });
}

function filename(n) {
  return `report-${String(n).padStart(2, "0")}.txt`;
}

function marker(n) {
  return `DIRECT_PROOF_${String(n).padStart(2, "0")}_OK`;
}

function recordCheckpoint(result) {
  NodeAssert.ok(result.checkpointId, "Git checkpoint missing");
  NodeAssert.ok(!checkpoints.has(result.checkpointId), "Checkpoint ID reused");
  checkpoints.add(result.checkpointId);
}

async function exerciseTurn(page, n, start) {
  const { threadId } = start;
  const session = (action, extra = {}) =>
    call("coop_direct_session", { action, threadId, ...extra });
  const run = n === 1 ? start : await session("resume", { prompt: `Prepare report ${n}` });
  NodeAssert.equal(run.threadId, threadId);
  NodeAssert.equal(run.status, "running");
  NodeAssert.equal(run.runtimeMode, "approval-required");
  NodeAssert.ok(run.runId && !runs.has(run.runId));
  runs.add(run.runId);
  recordCheckpoint(run);

  const operations = [{ op: "write", path: filename(n), content: marker(n) + "\n" }];
  if (n === 1) {
    operations.push({ op: "write", path: "original.txt", content: "RENAMED_PROOF\n" });
  } else if (n === 2) {
    operations.push({ op: "move", path: "original.txt", to: "renamed.txt" });
    operations.push({ op: "delete", path: "obsolete.txt" });
  } else if (n === 3) {
    operations.push({ op: "write", path: "renamed.txt", content: "RENAMED_PROOF\nSECOND_LINE\n" });
  }
  const edit = await approve(page, "coop_direct_edit", { threadId, operations });
  NodeAssert.equal(edit.status, "applied");
  NodeAssert.equal(edit.applied, operations.length);
  NodeAssert.equal(
    NodeFS.readFileSync(NodePath.join(workspace, filename(n)), "utf8").trim(),
    marker(n),
  );
  const exec = await approve(page, "coop_direct_exec", {
    threadId,
    mode: "run",
    command: `type ${filename(n)}`,
  });
  NodeAssert.equal(exec.exitCode, 0);
  NodeAssert.equal(exec.stdout.trim(), marker(n));
  const progress = await session("progress", { message: `Checked report ${n}` });
  NodeAssert.equal(progress.runId, run.runId);
  NodeAssert.equal(progress.stopped, false);
  const manual = await session("checkpoint");
  NodeAssert.equal(manual.status, "ready");
  recordCheckpoint(manual);
  const summary = `Report ${n} verified`;
  const done = await session("complete", { summary });
  NodeAssert.equal(done.status, "completed");
  NodeAssert.equal(done.runId, run.runId);
  recordCheckpoint(done);
  await page.getByText(summary, { exact: true }).first().waitFor();
  console.log(`Completed turn ${n} with Git snapshots and two approvals`);
}

async function openDetails(page) {
  const toggle = page.locator("[data-thread-panel-toggle] button");
  await toggle.waitFor();
  if (!(await page.locator("[data-thread-details-panel]").isVisible())) await toggle.click();
  await page.locator("[data-thread-details-outputs]").waitFor();
}

async function checkRows(page, n) {
  const section = page.locator("[data-thread-details-outputs]");
  const rows = section.locator("#thread-details-outputs-heading-content");
  const show = rows.locator("button[aria-expanded]");
  await show.waitFor();
  if ((await show.getAttribute("aria-expanded")) === "false") {
    NodeAssert.equal(
      await rows.locator("button:not([aria-expanded]), span.line-through").count(),
      8,
    );
    await show.click();
  }
  await rows.getByText(filename(n), { exact: true }).waitFor();
  const files = rows.locator("button:not([aria-expanded])");
  NodeAssert.equal(await files.count(), n + 1);
  for (let i = 1; i <= n; i++) {
    const row = files.filter({ hasText: filename(i) });
    NodeAssert.equal(await row.count(), 1, filename(i));
    NodeAssert.equal(await row.getByText("+1", { exact: true }).count(), 1, filename(i));
  }
  NodeAssert.equal(await rows.getByText("original.txt", { exact: true }).count(), 0);
  const renamed = files.filter({ hasText: "renamed.txt" });
  await renamed.getByText("+2", { exact: true }).waitFor();
  await renamed.getByText("-1", { exact: true }).waitFor();
  NodeAssert.equal(await rows.locator("span.line-through").innerText(), "obsolete.txt");
  NodeAssert.equal(await files.filter({ hasText: "obsolete.txt" }).count(), 0);
}

async function preview(page, file, proof, shot) {
  const section = page.locator("[data-thread-details-outputs]");
  await section.getByRole("button").filter({ hasText: file }).click();
  const surface = page.locator("[data-right-panel-surface-content]");
  await surface
    .locator(".file-preview-virtualizer")
    .getByText(proof, { exact: true })
    .first()
    .waitFor();
  await page.screenshot({ path: shot });
}

async function reconnect(page, context, clients) {
  NodeAssert.ok(clients.size > 0, "No active connections through the loopback relay");
  await context.setOffline(true);
  for (const client of clients) client.destroy();
  const retry = page.getByRole("button", { name: /Retry now|立即重试/i }).first();
  await retry.waitFor();
  const subscribed = page.waitForEvent("websocket").then((socket) =>
    socket.waitForEvent("framesent", {
      predicate: ({ payload }) => String(payload).includes("orchestration.subscribeThread"),
    }),
  );
  await context.setOffline(false);
  await subscribed;
  await retry.waitFor({ state: "hidden" });
}

async function journey(page, context, clients) {
  const start = await call("coop_direct_session", {
    action: "start",
    workspacePath: workspace,
    title: "Direct Output journey",
    prompt: "Prepare report 1",
    runtimeMode: "approval-required",
  });
  NodeAssert.ok(start.threadId && start.title);
  const auth = await context.request.post(`${origin}/api/auth/browser-session`, {
    data: { desktopBootstrapToken: token },
    maxRedirects: 0,
  });
  NodeAssert.equal(auth.status(), 200);
  await page.goto(origin, { waitUntil: "domcontentloaded" });
  await page.getByText(start.title, { exact: true }).first().click();
  const heading = page.getByRole("heading", { name: start.title, exact: true });
  await heading.waitFor();
  await dismissProviderWarning(page);
  for (let n = 1; n < turns; n++) await exerciseTurn(page, n, start);
  await openDetails(page);
  await checkRows(page, turns - 1);
  await preview(page, "renamed.txt", "RENAMED_PROOF", "renamed.png");
  await openDetails(page);
  const collapse = page.locator('[aria-controls="thread-details-outputs-heading-content"]');
  await collapse.click();
  const collapsed = page.locator(
    '[data-thread-details-outputs] button[aria-expanded="false"][aria-controls]',
  );
  await collapsed.waitFor();
  await page.reload({ waitUntil: "domcontentloaded" });
  await heading.waitFor();
  await openDetails(page);
  await collapsed.waitFor();
  // Shell hydration can restore the collapsed state before the thread snapshot arrives.
  await collapsed.filter({ hasText: new RegExp(`\\b${turns + 1}\\b`) }).waitFor();
  NodeAssert.match(await collapsed.innerText(), new RegExp(`\\b${turns + 1}\\b`));
  NodeAssert.equal(await page.locator("#thread-details-outputs-heading-content").count(), 0);
  await page.screenshot({ path: "collapsed-after-refresh.png" });
  await collapse.click();
  await checkRows(page, turns - 1);
  await preview(page, filename(1), marker(1), "oldest-after-refresh.png");
  await reconnect(page, context, clients);
  await exerciseTurn(page, turns, start);
  await openDetails(page);
  await checkRows(page, turns);
  await preview(page, filename(turns), marker(turns), "latest-after-reconnect.png");
  NodeAssert.equal(runs.size, turns);
  NodeAssert.equal(checkpoints.size, turns * 3);
}

// Forward bytes unchanged so a socket drop exercises the real subscription recovery.
const clients = new Set();
const relay = NodeNet.createServer((client) => {
  const upstream = NodeNet.connect(port, "127.0.0.1");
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
relay.listen(0, "127.0.0.1");
await NodeEvents.once(relay, "listening");
relay.unref();

const browser = await chromium.launch({
  executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
  headless: true,
  args: [
    "--no-proxy-server",
    `--host-resolver-rules=MAP 127.0.0.1:${port} 127.0.0.1:${relay.address().port}, MAP * ~NOTFOUND`,
  ],
});
try {
  const context = await browser.newContext({
    locale: "en-US",
    viewport: { width: 1620, height: 1050 },
    serviceWorkers: "block",
  });
  await context.route("**/*", (route) =>
    new URL(route.request().url()).origin === origin ? route.continue() : route.abort(),
  );
  const page = await context.newPage();
  page.setDefaultTimeout(15000);
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  try {
    await journey(page, context, clients);
    NodeAssert.deepEqual(errors, []);
    console.log(
      JSON.stringify({ turns, checkpoints: checkpoints.size, calls: requestId, rows: turns + 2 }),
    );
  } catch (error) {
    if (!page.isClosed()) await page.screenshot({ path: "failed.png" });
    throw error;
  }
} finally {
  await browser.close();
  relay.close();
  for (const client of clients) client.destroy();
}
