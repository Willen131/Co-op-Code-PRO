import * as NodeAssert from "node:assert/strict";
import * as NodeEvents from "node:events";
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodeNet from "node:net";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import { runChatChecks } from "./checks-chat.mjs";
import { runFileChecks } from "./checks-files.mjs";
import { runPreviewChecks } from "./checks-previews.mjs";
import { runRecoveryAndStressChecks } from "./checks-recovery.mjs";
import { createRecorder } from "./helpers.mjs";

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

const meta = JSON.parse(process.argv[2]);
const target = new URL(meta.origin);
const token = NodeFS.readFileSync(0, "utf8").trim();
const clients = new Set();
const pageErrors = [];
const assetResponses = [];
const recorder = createRecorder(meta.outDir);

// Drop real TCP sockets without rewriting HTTP or WebSocket bytes.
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

// Default Playwright Chromium launch uses --remote-debugging-pipe (never a TCP port).
const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
  args: [
    "--no-proxy-server",
    `--host-resolver-rules=MAP ${target.host} 127.0.0.1:${proxy.address().port}`,
  ],
});
const context = await browser.newContext({
  locale: "en-US",
  viewport: { width: 1440, height: 960 },
  acceptDownloads: true,
});
const page = await context.newPage();
page.setDefaultTimeout(15000);

page.on("pageerror", (error) => {
  pageErrors.push(error.message);
  recorder.logConsole({ type: "pageerror", message: error.message });
});
page.on("console", (msg) => {
  if (msg.type() === "error" || msg.type() === "warning") {
    recorder.logConsole({ type: msg.type(), text: msg.text() });
  }
});
page.on("response", (res) => {
  const url = res.url();
  if (url.includes("/api/assets/") || res.status() >= 400) {
    const entry = { url, status: res.status(), contentType: res.headers()["content-type"] ?? "" };
    assetResponses.push(entry);
    recorder.logNetwork({
      ...entry,
      url: url.replace(/\/api\/assets\/[^/]+\//u, "/api/assets/redacted/"),
    });
  }
});
page.on("websocket", (socket) => {
  socket.on("framesent", ({ payload }) => recorder.logSent(String(payload)));
});

const startedAt = performance.now();
try {
  const auth = await context.request.post(`${target.origin}/api/auth/browser-session`, {
    data: { desktopBootstrapToken: token },
  });
  NodeAssert.equal(auth.status(), 200, `Auth session failed: HTTP ${auth.status()}`);
  await page.goto(target.origin, { waitUntil: "domcontentloaded" });

  await runChatChecks(page, recorder);
  await runFileChecks(page, recorder);
  await runPreviewChecks(page, recorder, assetResponses);
  await runRecoveryAndStressChecks(page, context, clients, recorder, meta.stressCycles ?? 4);
  await recorder.run("thread-stream-failure-and-retry", page, "21-live-again.png", async () => {
    const banner = page.locator("[data-composer-sync-error]");
    const database = NodePath.join(process.cwd(), "_isolated-home", "userdata", "statev2.sqlite");
    NodeAssert.equal(NodePath.resolve(meta.outDir), process.cwd());
    NodeAssert.ok(NodeFS.existsSync(database));
    const db = new NodeSqlite.DatabaseSync(database);
    let retries = 0;
    let snapshotAttempts = 0;
    const synchronized = Promise.withResolvers();
    let restoring = false;
    const watch = (socket) => {
      const requests = new Set();
      socket.on("framesent", ({ payload }) => {
        if (!String(payload).includes("orchestration.subscribeThread")) return;
        const request = JSON.parse(String(payload));
        if (request.payload?.threadId !== "thr_preview_journey") return;
        requests.add(request.id);
        retries += 1;
        if (request.payload.afterSequence === undefined) snapshotAttempts += 1;
      });
      socket.on("framereceived", ({ payload }) => {
        if (!restoring || !String(payload).includes("synchronized")) return;
        const item = JSON.parse(String(payload));
        if (requests.has(item.requestId) && item.values?.[0]?.kind === "synchronized") {
          synchronized.resolve(item.requestId);
        }
      });
    };
    page.on("websocket", watch);
    try {
      // Only this disposable database is affected. Losing the indexed lookup
      // causes the real subscribeThread read to fail while the shell stays up.
      const index = "idx_orchestration_events_agent_stream_sequence";
      const row = db
        .prepare("SELECT sql FROM sqlite_master WHERE type='index' AND name=?")
        .get(index);
      NodeAssert.ok(row?.sql);
      // Replay alone is broken. The client must repair itself through a full
      // snapshot without waiting for a user click or a change to the database.
      db.exec("DROP INDEX idx_orchestration_events_agent_stream_sequence");
      try {
        for (const socket of clients) socket.destroy();
        await banner.waitFor({ state: "visible", timeout: 15000 });
        await banner.waitFor({ state: "hidden", timeout: 10000 });
        NodeAssert.ok(retries >= 3 && retries <= 10, `Unexpected recovery attempts ${retries}`);
        NodeAssert.equal(snapshotAttempts, 1, "Expected a fresh snapshot after replay failures");
        await page.getByText("PREVIEW_FINAL_TURN_READY").first().waitFor();
        retries = 0;
        snapshotAttempts = 0;

        // Make the detail snapshot unavailable too, while leaving shell reads
        // intact. Restore the exact same table before testing manual recovery.
        db.exec(
          "ALTER TABLE orchestration_v2_projection_context_handoffs RENAME TO journey_handoffs",
        );
        try {
          for (const socket of clients) socket.destroy();
          await banner.waitFor({ state: "visible", timeout: 15000 });
          await page.waitForTimeout(1800);
          NodeAssert.ok(await banner.isVisible(), "Retry banner vanished during backoff");
          NodeAssert.ok(retries >= 2 && retries <= 10, `Unexpected retries ${retries}`);
          NodeAssert.ok(snapshotAttempts > 0, "No full snapshot requested during backoff");
          await page.screenshot({ path: NodePath.join(meta.outDir, "20-thread-stream-error.png") });
        } finally {
          db.exec(
            "ALTER TABLE journey_handoffs RENAME TO orchestration_v2_projection_context_handoffs",
          );
        }
      } finally {
        db.exec(row.sql);
      }
      restoring = true;
      const start = performance.now();
      await banner.getByRole("button").click({ timeout: 2500 });
      await banner.waitFor({ state: "hidden", timeout: 5000 });
      await page.getByText("PREVIEW_FINAL_TURN_READY").first().waitFor();
      const timer = setTimeout(
        () => synchronized.reject(new Error("No synchronized marker for the retried thread")),
        5000,
      );
      const requestId = await synchronized.promise.finally(() => clearTimeout(timer));
      return {
        retries,
        snapshotAttempts,
        synchronizedRequestId: requestId,
        recoveryMs: Math.round(performance.now() - start),
      };
    } finally {
      page.off("websocket", watch);
      db.close();
    }
  });
} finally {
  const totalMs = Math.round(performance.now() - startedAt);
  const failed = recorder.checks.filter((c) => c.status === "fail");
  const report = {
    meta,
    totalMs,
    passed: recorder.checks.length - failed.length,
    failed: failed.length,
    pageErrors,
    checks: recorder.checks,
  };
  NodeFS.writeFileSync(
    NodePath.join(meta.outDir, "report.json"),
    `${JSON.stringify(report, null, 2)}\n`,
    "utf8",
  );
  await context.setOffline(false).catch((error) => {
    recorder.logConsole({ type: "teardown-offline-reset", message: String(error) });
  });
  for (const client of clients) client.destroy();
  await browser.close();
  proxy.close();
  console.log(
    `SUMMARY passed=${report.passed} failed=${report.failed} pageErrors=${pageErrors.length} totalMs=${totalMs}`,
  );
  if (failed.length > 0 || pageErrors.length > 0) {
    process.exitCode = 1;
  }
}
