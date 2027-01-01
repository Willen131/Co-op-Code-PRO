// Inspect the shipped web app with a clean profile and the desktop bootstrap flow.
import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";

const requireWeb = NodeModule.createRequire(
  new URL("../../apps/web/package.json", import.meta.url),
);
const { chromium } = requireWeb(process.env.PLAYWRIGHT_MODULE_PATH ?? "playwright");
const [, , origin, duration, phase] = process.argv;
const speed = (60000 / Number(duration)).toFixed(1) + " tok/s";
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
  page.setDefaultTimeout(15000);
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(origin);
  await page.getByText("Journey requests", { exact: true }).first().click();
  const bar = page.locator('[data-slot="composer-telemetry-bar"]');
  await bar.getByText(speed, { exact: true }).click();
  await page.getByRole("tab", { name: /^(Tools|工具)$/ }).click();
  const skills = page.locator('[data-slot="telemetry-skills"]');
  for (const name of ["retained", "raw-read"]) {
    const row = skills.getByRole("button").filter({ hasText: name });
    if (name === "raw-read" && phase === "after") {
      await row.waitFor();
      NodeAssert.equal(await row.innerText(), name);
    } else {
      await row.getByText("×1", { exact: true }).waitFor();
    }
    NodeAssert.equal(await row.count(), 1);
  }
  NodeAssert.deepEqual(errors, []);
  console.log("Chromium verified " + speed + " and both skill counts " + phase + " rollback");
} finally {
  await browser.close();
}
