import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

export function createRecorder(outDir) {
  const checks = [];
  const consoleLog = NodePath.join(outDir, "console.jsonl");
  const networkLog = NodePath.join(outDir, "network.jsonl");
  const sentLog = NodePath.join(outDir, "sent.jsonl");
  for (const file of [consoleLog, networkLog, sentLog]) {
    NodeFS.writeFileSync(file, "", "utf8");
  }
  const logConsole = (entry) => {
    NodeFS.appendFileSync(consoleLog, `${JSON.stringify(entry)}\n`, "utf8");
  };
  return {
    checks,
    logConsole,
    logNetwork(entry) {
      NodeFS.appendFileSync(networkLog, `${JSON.stringify(entry)}\n`, "utf8");
    },
    logSent(payload) {
      NodeFS.appendFileSync(sentLog, `${payload}\n`, "utf8");
    },
    async run(name, page, shotName, fn) {
      const started = performance.now();
      try {
        const detail = (await fn()) ?? {};
        const durationMs = Math.round(performance.now() - started);
        let screenshot = null;
        if (shotName) {
          screenshot = NodePath.join(outDir, shotName);
          await page.screenshot({ path: screenshot });
        }
        checks.push({ name, status: "pass", durationMs, detail, screenshot });
        console.log(`[PASS] ${name} (${durationMs}ms)`, JSON.stringify(detail));
      } catch (error) {
        const durationMs = Math.round(performance.now() - started);
        const failShot = NodePath.join(outDir, `fail-${shotName || `${name}.png`}`);
        if (!page.isClosed()) {
          await page.screenshot({ path: failShot }).catch((shotError) => {
            logConsole({ type: "screenshot-error", check: name, message: String(shotError) });
          });
        }
        const panelErr = page.isClosed() ? "" : await readRightPanelError(page);
        const baseMsg = error instanceof Error ? error.message : String(error);
        const message = panelErr ? `${baseMsg} | rightPanelError: ${panelErr}` : baseMsg;
        checks.push({ name, status: "fail", durationMs, error: message, screenshot: failShot });
        console.error(`[FAIL] ${name} (${durationMs}ms): ${message}`);
      }
    },
  };
}

export async function dismissProviderWarning(page) {
  const closeWarning = page.getByRole("button", {
    name: /关闭 .* 提供方警告|Dismiss .* provider warning/i,
  });
  if ((await closeWarning.count()) > 0 && (await closeWarning.first().isVisible())) {
    await closeWarning.first().click();
  }
}

async function readRightPanelError(page) {
  return page.evaluate(() => {
    const alerts = [
      ...document.querySelectorAll(
        '[role="alert"], .text-destructive, .text-destructive-foreground',
      ),
    ];
    const texts = alerts
      .filter((el) => !el.closest(".chat-banner-lane"))
      .map((el) => (el.textContent ?? "").trim())
      .filter(Boolean);
    return texts.join(" | ").slice(0, 300);
  });
}

async function readShadowText(page, selector) {
  return page.evaluate((sel) => {
    const chunks = [];
    const visit = (root) => {
      for (const el of root.querySelectorAll(sel)) {
        chunks.push(el.textContent ?? "");
        if (el.shadowRoot) chunks.push(el.shadowRoot.textContent ?? "");
      }
      for (const el of root.querySelectorAll("*")) {
        if (el.shadowRoot) visit(el.shadowRoot);
      }
    };
    visit(document);
    return chunks.join("\n");
  }, selector);
}

export async function waitForCodeText(page, needle, timeoutMs = 12000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const text = await readShadowText(
      page,
      ".file-preview-virtualizer, diffs-container, pre, code",
    );
    if (text.includes(needle)) return text;
    await page.waitForTimeout(120);
  }
  throw new Error(`Timed out waiting for code text "${needle}"`);
}

export async function clickTreeRow(page, itemPath, { rightClick = false } = {}) {
  // Breadcrumb navigation replaces the tree asynchronously. Let Playwright
  // re-resolve the shadow row and check hit testing after each layout change.
  const row = page.locator(`[data-item-path=${JSON.stringify(itemPath)}]:visible`);
  await row.click({ button: rightClick ? "right" : "left", timeout: 8000 });
}

export async function clickChatLink(page, namePart) {
  const link = page.locator("a.chat-markdown-file-link").filter({ hasText: namePart });
  NodeAssert.equal(await link.count(), 1, `Expected one file link for ${namePart}`);
  await link.scrollIntoViewIfNeeded();
  await link.waitFor({ state: "visible", timeout: 12000 });
  await link.click();
  return link;
}
