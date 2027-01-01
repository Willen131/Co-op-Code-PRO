import * as NodeAssert from "node:assert/strict";
import * as NodeEvents from "node:events";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeHttps from "node:https";
import * as NodeModule from "node:module";
import * as NodeNet from "node:net";
import * as NodePath from "node:path";

const { chromium } = NodeModule.createRequire(
  new URL("../../apps/web/package.json", import.meta.url),
)("playwright");
const { port, origin, login, tls, credential, exchange, files, project, worktree, text } =
  JSON.parse(NodeFS.readFileSync(0, "utf8"));
const host = new URL(origin).host;
const upstream = { host: "127.0.0.1", port };
const upstreamAgent = new NodeHttp.Agent({ keepAlive: true });
const fileBodies = [];
const tunnels = new Set();

// Only the transport supplies the two trusted Tailscale headers. The browser
// supplies Origin, cookies, pairing credentials and the WebSocket handshake.
function forwarded(req) {
  return { ...req.headers, "x-forwarded-proto": "https", "tailscale-user-login": login };
}

const proxy = NodeHttps.createServer({ cert: tls.cert, key: tls.key }, (req, res) => {
  if (req.headers.host !== host) return res.destroy();
  const request = NodeHttp.request({
    ...upstream,
    agent: upstreamAgent,
    method: req.method,
    path: req.url,
    headers: forwarded(req),
  });
  request.on("response", (response) => {
    if (req.url === files && response.headers["x-coop-file-revision"]) {
      const chunks = [];
      response.on("data", (chunk) => chunks.push(chunk));
      response.on("end", () => fileBodies.push(Buffer.concat(chunks)));
    }
    res.writeHead(response.statusCode, response.headers);
    response.on("error", () => res.destroy());
    response.pipe(res);
  });
  request.on("error", () => res.destroy());
  res.on("close", () => {
    if (!res.writableFinished) request.destroy();
  });
  req.pipe(request);
});

proxy.on("upgrade", (req, client, head) => {
  if (req.headers.host !== host || req.headers.origin !== origin) return client.destroy();
  const server = NodeNet.connect(upstream);
  // closeAllConnections excludes upgraded WebSockets.
  for (const socket of [client, server]) {
    tunnels.add(socket);
    socket.once("close", () => tunnels.delete(socket));
  }
  client.on("error", () => client.destroy());
  server.on("error", () => server.destroy());
  client.on("close", () => server.destroy());
  server.on("close", () => client.destroy());
  server.write(`GET ${req.url} HTTP/1.1\r\n`);
  for (const [name, value] of Object.entries(forwarded(req))) {
    server.write(`${name}: ${value}\r\n`);
  }
  server.write("\r\n");
  server.write(head);
  client.pipe(server).pipe(client);
});

async function pair(page) {
  // /pair replaces its history entry before reloading. A URL change alone
  // can still refer to the pairing document.
  await Promise.all([
    page.waitForResponse(origin + exchange).then((response) => {
      NodeAssert.equal(response.status(), 200, "Pairing exchange");
    }),
    page.waitForEvent("domcontentloaded", () => page.url() === origin + "/"),
    page.goto(`${origin}/pair#token=${credential}`, { waitUntil: "commit" }),
  ]);
  const [response] = await Promise.all([
    page.waitForResponse(origin + "/api/auth/session"),
    page.goto(origin + "/settings/general", { waitUntil: "domcontentloaded" }),
  ]);
  NodeAssert.equal(response.status(), 200, "Session after pairing");
  const session = await response.json();
  NodeAssert.equal(session.authenticated, true);
  NodeAssert.equal(session.subject, "mobile-access");
  NodeAssert.equal(session.sessionMethod, "browser-session-cookie");
  NodeAssert.equal(session.mobileAccess, true);
  console.log("PASS browser pairing and session exchange");
}

async function signedImages(page) {
  const results = await page.evaluate(async () => {
    const ticketResponse = await fetch("/api/auth/websocket-ticket", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: "{}",
    });
    if (!ticketResponse.ok) throw new Error("Mobile WebSocket ticket failed");
    const { ticket } = await ticketResponse.json();
    const endpoint = new URL("/ws?orchestrationProtocol=2", location.href);
    endpoint.protocol = "wss:";
    endpoint.searchParams.set("wsTicket", ticket);
    const ws = new WebSocket(endpoint);
    const images = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("Timed out minting image URLs")), 15000);
      const urls = new Map();
      ws.onopen = () => {
        for (let i = 0; i < 10; i++) {
          const resource = {
            _tag: i % 2 === 0 ? "media-file" : "workspace-file",
            threadId: "thr_checkout",
            path: "./pixel.png",
          };
          ws.send(
            JSON.stringify({
              _tag: "Request",
              id: String(i),
              tag: "assets.createUrl",
              payload: { resource },
              headers: [],
            }),
          );
        }
      };
      ws.onmessage = (event) => {
        const message = JSON.parse(event.data);
        if (message._tag !== "Exit") return;
        if (message.exit._tag !== "Success") {
          clearTimeout(timer);
          reject(new Error("Mobile image grant failed"));
          return;
        }
        urls.set(message.requestId, message.exit.value.relativeUrl);
        if (urls.size === 10) {
          clearTimeout(timer);
          resolve([...urls.values()]);
        }
      };
    }).finally(() => ws.close());
    return Promise.all(
      images.map(async (url) => {
        const image = new Image();
        image.src = url;
        await image.decode();
        return [image.naturalWidth, image.naturalHeight];
      }),
    );
  });
  NodeAssert.deepEqual(
    results,
    Array.from({ length: 10 }, () => [1, 1]),
  );
  console.log("PASS ten signed images via phone RPC and browser image GET");
}

async function browse(page) {
  const section = page.locator("[data-settings-page-scroll] section").filter({
    has: page.getByRole("heading", { name: /^(Read-only file sharing|只读文件共享)$/ }),
  });
  const button = (name) => section.getByRole("button", { name, exact: true });
  const back = button(/^(Back|返回)$/);
  const download = section.getByRole("link", { name: /^(Download|下载)$/ });
  const preview = section.locator("pre");

  async function navigate(control, action, root, path = "") {
    const [response] = await Promise.all([
      page
        .waitForResponse((res) => {
          if (res.url() !== origin + files || res.request().method() !== "POST") return false;
          const body = res.request().postDataJSON();
          return body.action === action && body.root === root && body.path === path;
        })
        .catch((error) => {
          throw new Error(`Waiting for ${action} ${root ?? ""} ${path} failed: ${error.message}`);
        }),
      control.click(),
    ]);
    NodeAssert.equal(response.status(), 200, `${action} ${path}`);
    return response;
  }

  async function openFile(root, name) {
    const expected = NodeFS.readFileSync(NodePath.join(root, name));
    NodeAssert.ok(expected.length > 0);
    const response = await navigate(button(name), "read", root, name);
    NodeAssert.equal(await response.finished(), null);
    NodeAssert.equal(fileBodies.length, 1);
    NodeAssert.ok(fileBodies.shift().equals(expected), `Wrong file bytes for ${name}`);
    await download.waitFor();
    NodeAssert.equal(await download.getAttribute("download"), name);
    const bytes = await download.evaluate(async (anchor) => {
      const blob = await (await fetch(anchor.href)).blob();
      return (await blob.bytes()).toBase64();
    });
    NodeAssert.ok(Buffer.from(bytes, "base64").equals(expected), `Wrong preview bytes for ${name}`);
    return expected;
  }

  async function checkRoot(root) {
    const listing = await navigate(button(root + "/"), "list", root);
    const { entries } = await listing.json();
    await button(".gitignore").waitFor();
    for (const name of [".git", ".env"]) {
      NodeAssert.ok(!entries.some((entry) => entry.name === name), name);
      NodeAssert.equal(await button(name).count(), 0);
      NodeAssert.equal(await button(name + "/").count(), 0);
    }
    const ignore = await openFile(root, ".gitignore");
    NodeAssert.equal(await preview.textContent(), ignore.toString());
    await navigate(back, "list", root);
  }

  // A phone viewport collapses the desktop settings sidebar.
  const [roots] = await Promise.all([
    page.waitForResponse(
      (res) => res.url() === origin + files && res.request().postDataJSON().action === "roots",
    ),
    page.goto(origin + "/settings/mobile-access", { waitUntil: "domcontentloaded" }),
  ]);
  NodeAssert.equal(roots.status(), 200);
  const { entries } = await roots.json();
  NodeAssert.deepEqual(entries.map((entry) => entry.name).sort(), [project, worktree].sort());
  await checkRoot(project);
  const large = await openFile(project, text);
  NodeAssert.ok(large.length > 1024 * 1024);
  await section
    .getByText(
      /^(The text preview limit is 1 MB\. Download the file to view it\.|文本预览上限为 1 MB。请下载文件后查看。)$/,
    )
    .waitFor();
  NodeAssert.equal(await preview.count(), 0);
  const [saved] = await Promise.all([page.waitForEvent("download"), download.click()]);
  NodeAssert.equal(saved.suggestedFilename(), text);
  NodeAssert.ok(
    NodeFS.readFileSync(await saved.path()).equals(large),
    "Download differs from checkout",
  );
  await navigate(back, "list", project);
  await navigate(back, "roots");
  console.log("PASS project .gitignore, private file filtering and oversized text download");

  await checkRoot(worktree);
  const boundary = await openFile(worktree, text);
  NodeAssert.equal(boundary.length, 1024 * 1024);
  NodeAssert.ok((await preview.textContent()) === boundary.toString(), "Truncated 1 MiB preview");
  await navigate(back, "list", worktree);
  await openFile(worktree, "pixel.png");
  const image = section.getByRole("img", { name: "pixel.png" });
  await image.waitFor();
  const dimensions = await image.evaluate(async (element) => {
    await element.decode();
    return [element.naturalWidth, element.naturalHeight];
  });
  NodeAssert.deepEqual(dimensions, [1, 1]);
  await navigate(back, "list", worktree);
  await button("pixel.png").waitFor();
  console.log("PASS managed worktree .gitignore, full 1 MiB preview and decoded PNG");

  // The Android host installs its bridge before the document starts.
  await page.addInitScript(() => {
    window.coopMobileFiles = {
      previewFile(payload) {
        document.body.dataset.preview = JSON.stringify(payload);
        return true;
      },
    };
  });
  await page.reload({ waitUntil: "domcontentloaded" });
  await navigate(button(worktree + "/"), "list", worktree);
  const actions = [];
  page.on("request", (request) => {
    if (request.url() === origin + files && request.method() === "POST") {
      actions.push(request.postDataJSON().action);
    }
  });
  await navigate(button("large.pdf"), "stat", worktree, "large.pdf");
  const handoff = section.locator("[data-mobile-native-handoff] a");
  await handoff.click();
  const previewRequest = JSON.parse(await page.locator("body").getAttribute("data-preview"));
  NodeAssert.equal(previewRequest.path, "large.pdf");
  NodeAssert.equal(previewRequest.size, 16 * 1024 * 1024 + 1);
  NodeAssert.ok(previewRequest.chunked && previewRequest.revision);
  NodeAssert.deepEqual(actions, ["stat"]);
  NodeAssert.equal(await section.locator("[data-mobile-action-bar] a").count(), 3);
  console.log("PASS stat-only native handoff and permanent file actions");
}

proxy.listen(0, "127.0.0.1");
await NodeEvents.once(proxy, "listening");
let browser;
try {
  browser = await chromium.launch({
    executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
    args: [
      "--no-proxy-server",
      "--disable-background-networking",
      "--disable-quic",
      `--ignore-certificate-errors-spki-list=${tls.pin}`,
      `--host-resolver-rules=MAP ${host} 127.0.0.1:${proxy.address().port}, MAP * ~NOTFOUND`,
    ],
  });
  const context = await browser.newContext({
    locale: "en-US",
    viewport: { width: 390, height: 844 },
    isMobile: true,
    hasTouch: true,
    serviceWorkers: "block",
  });
  await context.route("**/*", (route) =>
    new URL(route.request().url()).origin === origin ? route.continue() : route.abort(),
  );
  const page = await context.newPage();
  page.setDefaultTimeout(20000);
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await pair(page);
  await signedImages(page);
  await browse(page);
  NodeAssert.deepEqual(errors, []);
} catch (error) {
  console.error(String(error).replaceAll(credential, "[redacted]"));
  process.exitCode = 1;
} finally {
  await browser?.close();
  for (const socket of tunnels) socket.destroy();
  upstreamAgent.destroy();
  proxy.close();
  proxy.closeAllConnections();
}
