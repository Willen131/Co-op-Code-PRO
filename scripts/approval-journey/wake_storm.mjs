import * as NodeAssert from "node:assert/strict";
import * as NodeEvents from "node:events";
import * as NodeModule from "node:module";
import * as NodeNet from "node:net";
import * as NodeReadline from "node:readline";
import * as NodeStream from "node:stream";
import * as NodeTimersPromises from "node:timers/promises";

const require = NodeModule.createRequire(new URL("../../apps/web/package.json", import.meta.url));
const { chromium } = require(process.env.PLAYWRIGHT_MODULE_PATH ?? "playwright");
const target = new URL(process.argv[2]);
const storm = process.argv[3] === "storm";
const cycles = Number(process.argv[4]);
const controller = NodeReadline.createInterface({ input: process.stdin });
const replies = controller[Symbol.asyncIterator]();

async function request(op, fields = {}) {
  console.log(JSON.stringify({ op, ...fields }));
  return JSON.parse((await replies.next()).value);
}

// Preserve the original Host, Origin, cookies and request bytes. Only an already-upgraded
// socket loses its downlink. The browser must still consider it open when it probes.
const flows = new Set();
const proxy = NodeNet.createServer((client) => {
  const upstream = NodeNet.connect(Number(target.port), target.hostname);
  const flow = { client, rpc: false, blocked: false, lost: 0 };
  flows.add(flow);
  let tail = "";
  client.on("data", (data) => {
    if (flow.rpc) return;
    const header = tail + data.subarray(0, 128).toString("latin1");
    flow.rpc = header.includes("GET /ws?");
    tail = header.slice(-8);
  });
  client.on("close", () => {
    flows.delete(flow);
    upstream.destroy();
  });
  upstream.on("close", () => client.destroy());
  client.on("error", () => client.destroy());
  upstream.on("error", () => upstream.destroy());
  const downlink = new NodeStream.Transform({
    transform(data, _, done) {
      if (flow.blocked) flow.lost += data.length;
      else this.push(data);
      done();
    },
  });
  client.pipe(upstream).pipe(downlink).pipe(client);
});

const errors = [];
const transitions = new NodeEvents.EventEmitter();
const leases = [];
const ready = (lease) => lease?.shell && (storm || lease.thread) && !lease.closed;
const recent = [];
function trace(lease, name) {
  recent.push([Math.round(performance.now()), leases.indexOf(lease), name]);
  if (recent.length > 48) recent.shift();
}

function observeSocket(socket) {
  const url = new URL(socket.url());
  if (url.pathname !== "/ws") return;
  if (url.searchParams.has("quietLocal")) errors.push("Browser negotiated quietLocal");
  const lease = { probes: 0, replies: 0, shell: false, thread: false, closed: false };
  leases.push(lease);
  trace(lease, "opening");
  const requests = new Map();
  socket.on("close", () => {
    trace(lease, "closed");
    lease.closed = true;
    transitions.emit("change");
  });
  // Frame parts may split a single RPC chunk. Reassemble each direction independently.
  for (const direction of ["framesent", "framereceived"]) {
    let pending = "";
    socket.on(direction, ({ payload }) => {
      const text = String(payload);
      if (text.startsWith("\u001e")) {
        pending += text.slice(1);
        return;
      }
      const message = pending + text;
      pending = "";
      for (const line of message.trim().split("\n")) {
        if (!line) continue;
        const frame = JSON.parse(line);
        if (frame._tag === "Request") {
          requests.set(String(frame.id), frame.tag);
          if (frame.tag === "server.probe") lease.probes++;
        }
        const tag = requests.get(String(frame.requestId));
        if (frame._tag === "Request") trace(lease, frame.tag);
        if (frame._tag === "Chunk" && tag)
          trace(lease, [tag, frame.values[0]?.kind ?? frame.values[0]?.type]);
        if (frame._tag === "Exit" && tag) trace(lease, [tag, frame.exit._tag]);
        if (frame._tag === "Exit") {
          if (tag === "server.probe" && frame.exit._tag === "Success") lease.replies++;
          requests.delete(String(frame.requestId));
        }
        if (frame._tag === "Chunk" && frame.values.some((row) => row?.kind === "synchronized")) {
          if (tag === "orchestration.subscribeShell") lease.shell = true;
          if (tag === "orchestration.subscribeThread") lease.thread = true;
        }
        transitions.emit("change");
      }
    });
  }
}

function waitForWire(test, timeout = 5000) {
  if (test()) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const check = () => {
      if (!test()) return;
      clearTimeout(timer);
      transitions.off("change", check);
      resolve();
    };
    const timer = setTimeout(() => {
      transitions.off("change", check);
      reject(
        new Error(
          "No RPC confirmation: " + JSON.stringify({ leases: leases.slice(-2), recent, errors }),
        ),
      );
    }, timeout);
    transitions.on("change", check);
  });
}

// Playwright's headless shell keeps every tab visible. Inject only the browser signals;
// leave timers, network, auth, state, application modules and browser rendering intact.
async function visibility(page, hidden, cause) {
  return page.evaluate(
    ({ hidden, cause }) => {
      Object.defineProperties(document, {
        visibilityState: { configurable: true, value: hidden ? "hidden" : "visible" },
        hidden: { configurable: true, value: hidden },
      });
      if (cause === "clock") {
        if (hidden) {
          window.wallNow = Date.now;
          Date.now = () => window.wallNow() - 45_000;
        } else {
          Date.now = window.wallNow;
          delete window.wallNow;
        }
      }
      const start = performance.now();
      if (!hidden && cause === "bfcache") {
        window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true }));
      }
      document.dispatchEvent(new Event("visibilitychange", { bubbles: true }));
      return start;
    },
    { hidden, cause },
  );
}

async function shortSwitch(page) {
  const previous = leases.at(-1);
  NodeAssert.ok(ready(previous));
  const replies = previous.replies;
  await visibility(page, true, "short");
  await visibility(page, false, "short");
  await waitForWire(() => previous.replies > replies);
  NodeAssert.equal(leases.at(-1), previous);
}

async function halfOpen(page, round) {
  const cause = !storm && round === 0 ? "dwell" : round % 2 ? "clock" : "bfcache";
  await visibility(page, true, cause);
  if (cause === "dwell") {
    const hiddenAt = performance.now();
    await NodeTimersPromises.setTimeout(3000);
    await request("idle");
    await NodeTimersPromises.setTimeout(Math.max(0, 31_000 - (performance.now() - hiddenAt)));
  }
  const previous = leases.at(-1);
  NodeAssert.ok(ready(previous));
  const open = [...flows].filter((flow) => flow.rpc && !flow.client.destroyed);
  NodeAssert.equal(open.length, 1, "Expected exactly one live RPC connection before a fault");
  const flow = open[0];
  flow.blocked = true;
  const title = "Wake-" + round;
  if (!storm) {
    await request("rename", { title });
    NodeAssert.equal(await page.getByRole("heading", { name: title, exact: true }).count(), 0);
  }
  const before = previous.probes;
  NodeAssert.ok(!previous.closed && !flow.client.destroyed);
  const started = performance.now();
  await visibility(page, false, cause);
  await waitForWire(() => leases.at(-1) !== previous && ready(leases.at(-1)));
  if (!storm) await page.getByRole("heading", { name: title, exact: true }).waitFor();
  const ms = performance.now() - started;
  NodeAssert.ok(ms < 1500, cause + " recovery took " + ms + "ms");
  NodeAssert.ok(
    flow.lost > 0 && previous.probes > before,
    "No probe over the half-open connection",
  );
  // Never tear down the old socket on the app's behalf. A successful handoff
  // must also release its original scope while replies are still blackholed.
  await waitForWire(() => previous.closed);
  return { cause, ms: Math.round(ms * 100) / 100, lostBytes: flow.lost, retired: previous.closed };
}

async function watchBanners(page) {
  await page.evaluate(() => {
    window.wakeWarnings = [];
    const detect = (node) => {
      if (!(node instanceof Element)) return;
      const selector = "[data-composer-banner-stack]";
      const cards = [...node.querySelectorAll(selector)];
      const ancestor = node.closest(selector);
      if (ancestor) cards.push(ancestor);
      for (const card of cards) {
        if (
          /is offline|is reconnecting|cannot connect|Retry now|Reconnect|无法连接|已离线|正在重连|立即重试/i.test(
            card.textContent,
          )
        ) {
          window.wakeWarnings.push(performance.now());
        }
      }
    };
    detect(document.body);
    new MutationObserver((changes) => {
      for (const change of changes) {
        if (change.type === "characterData") detect(change.target.parentElement);
        for (const child of change.addedNodes)
          detect(child instanceof Element ? child : child.parentElement);
      }
    }).observe(document.body, { childList: true, characterData: true, subtree: true });
  });
}

async function sustainedOutage(page, context) {
  // A detector that never recognizes a banner would otherwise pass every recovery.
  const previous = leases.at(-1);
  const retry = page
    .getByRole("button", { name: /^(Retry now|Reconnect|立即重试|重新连接)$/i })
    .first();
  await visibility(page, true, "clock");
  await context.setOffline(true);
  for (const flow of flows) flow.client.destroy();
  await waitForWire(() => previous.closed);
  const visibleAt = await visibility(page, false, "clock");
  await retry.waitFor({ timeout: 30000 });
  const firstWarningMs = (await page.evaluate(() => window.wakeWarnings[0])) - visibleAt;
  NodeAssert.ok(
    firstWarningMs >= 2500,
    "Premature or missing warning after " + firstWarningMs + "ms",
  );
  await context.setOffline(false);
  if (await retry.isVisible()) {
    await retry.click({ timeout: 3000 }).catch((error) => {
      if (!ready(leases.at(-1))) throw error;
    });
  }
  await waitForWire(() => ready(leases.at(-1)), 15000);
  await retry.waitFor({ state: "hidden" });
  return Math.round(firstWarningMs);
}

async function run(browser) {
  const context = await browser.newContext({
    locale: "en-US",
    viewport: { width: 1440, height: 1000 },
  });
  const page = await context.newPage();
  page.setDefaultTimeout(15000);
  page.on("websocket", observeSocket);
  page.on("pageerror", (error) => errors.push(error.message));
  const auth = await context.request.post(target.origin + "/api/auth/browser-session", {
    data: { desktopBootstrapToken: JSON.parse((await replies.next()).value) },
  });
  NodeAssert.equal(auth.status(), 200);
  page.on("response", (res) => {
    if (res.status() === 401) errors.push("401 " + new URL(res.url()).pathname);
  });
  await page.goto(target.origin);
  if (!storm) {
    await page.getByText("Journey requests", { exact: true }).first().click();
    await page.getByRole("heading", { name: "Journey requests", exact: true }).waitFor();
  }
  await waitForWire(() => ready(leases.at(-1)), 15000);
  await watchBanners(page);
  if (storm) await request("startLoad");
  let overlapCycles = 0;
  const samples = [];
  let loading = storm;
  while (samples.length < cycles || loading) {
    await shortSwitch(page);
    samples.push(await halfOpen(page, samples.length));
    if (loading) {
      loading = await request("progress");
      if (loading) overlapCycles++;
    }
    NodeAssert.deepEqual(errors, []);
    NodeAssert.deepEqual(await page.evaluate(() => window.wakeWarnings), []);
  }
  const warnings = await page.evaluate(() => window.wakeWarnings.length);
  NodeAssert.equal(warnings, 0);
  const outageWarningMs = storm ? null : await sustainedOutage(page, context);
  NodeAssert.deepEqual(errors, []);
  const times = samples.map((sample) => sample.ms).sort((a, b) => a - b);
  console.log(
    JSON.stringify({
      op: "result",
      cycles: samples.length,
      overlapCycles,
      retiredSockets: samples.filter((sample) => sample.retired).length,
      warnings,
      p95Ms: times[Math.floor((times.length - 1) * 0.95)],
      maxMs: times.at(-1),
      signals: "simulated visibilitychange, pageshow and wall-clock jump",
      ...(!storm && { samples, outageWarningMs, sustainedOutageRecovered: true }),
    }),
  );
}

proxy.listen(0, "127.0.0.1");
await NodeEvents.once(proxy, "listening");
let browser;
try {
  browser = await chromium.launch({
    executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
    args: [
      "--no-proxy-server",
      "--host-resolver-rules=MAP " + target.host + " 127.0.0.1:" + proxy.address().port,
    ],
  });
  await run(browser);
} finally {
  controller.close();
  await browser?.close();
  for (const flow of flows) flow.client.destroy();
  proxy.close();
}
