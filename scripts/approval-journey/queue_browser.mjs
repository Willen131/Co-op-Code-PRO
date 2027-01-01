// Real Chromium + shipped web app. Observe the queue from the first DOM commit on every navigation.
import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";

const requireWeb = NodeModule.createRequire(
  new URL("../../apps/web/package.json", import.meta.url),
);
const { chromium } = requireWeb(process.env.PLAYWRIGHT_MODULE_PATH ?? "playwright");
const [, , origin, title, prompt, edited] = process.argv;
const browser = await chromium.launch({
  executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
  args: ["--no-proxy-server"],
});
try {
  const context = await browser.newContext({
    locale: "en-US",
    viewport: { width: 1440, height: 1000 },
  });
  const auth = await context.request.post(origin + "/api/auth/browser-session", {
    data: { desktopBootstrapToken: NodeFS.readFileSync(0, "utf8") },
  });
  NodeAssert.equal(auth.status(), 200);
  const page = await context.newPage();
  page.setDefaultTimeout(20000);
  const errors = [];
  const edits = [];
  page.on("pageerror", (error) => errors.push(error.message));
  page.on("websocket", (socket) => {
    socket.on("framesent", ({ payload }) => {
      if (!String(payload).includes("queued-run.edit")) return;
      const rpc = JSON.parse(String(payload));
      if (rpc.tag === "orchestration.dispatchCommand") edits.push(rpc.payload);
    });
  });
  await page.addInitScript(
    ([before, after]) => {
      const state = { observed: 0, error: null };
      window.queueAudit = state;
      new MutationObserver(() => {
        const rows = document.querySelectorAll("[data-thread-queue] > ol > li");
        if (!rows.length || state.error !== null) return;
        state.observed++;
        const body = rows[0].querySelector("p")?.textContent;
        if (rows.length !== 1 || (body !== before && body !== after)) {
          state.error = { count: rows.length, body };
        }
      }).observe(document, { childList: true, subtree: true, characterData: true });
    },
    [prompt, edited],
  );

  const queue = page.locator("[data-thread-queue]");
  const row = queue.locator("ol > li");
  const editor = page.locator('[contenteditable="true"]:visible').first();
  const edit = queue.getByRole("button", { name: /^(Edit queued message|编辑排队消息)$/ });
  async function verify(text) {
    await queue.getByText(text, { exact: true }).waitFor();
    NodeAssert.equal(await row.count(), 1);
    NodeAssert.equal(await row.getAttribute("aria-setsize"), "1");
    await edit.waitFor();
    NodeAssert.equal(await edit.isEnabled(), true);
    await row.getByRole("button", { name: /^(Preview|预览) queue\.png$/ }).waitFor();
    const audit = await page.evaluate(() => window.queueAudit);
    NodeAssert.ok(audit.observed > 0);
    NodeAssert.equal(audit.error, null);
  }

  await page.goto(origin);
  await page.getByText(title, { exact: true }).first().click();
  await page.getByRole("heading", { name: title, exact: true }).waitFor();
  await verify(prompt);
  await page.reload();
  await verify(prompt);
  await row.hover();
  await edit.click();
  await queue.getByText(/^(Editing in the composer|正在输入框中编辑)$/).waitFor();
  await page.waitForFunction(
    (text) =>
      Array.from(document.querySelectorAll('[contenteditable="true"]')).some(
        (field) => field.textContent === text,
      ),
    prompt,
  );
  NodeAssert.equal(await editor.textContent(), prompt);
  await editor.fill(edited);
  await page.getByRole("button", { name: /^(Update queued message|更新排队消息)$/ }).click();
  await verify(edited);
  NodeAssert.equal(edits.length, 1);
  NodeAssert.equal(edits[0].text, edited);
  NodeAssert.equal(edits[0].threadId, "thr_journey");
  await page.reload();
  await verify(edited);
  NodeAssert.deepEqual(errors, []);
  console.log(
    "Chromium: 2 reloads, one editable user row with its image, no transient system rows",
  );
} finally {
  await browser.close();
}
