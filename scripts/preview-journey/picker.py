"""Independent real-Playwright Chromium verification for core/crates/coop-preview-protocol/src/pick.js.

Usage:
  python -B scripts/preview-journey/picker.py
"""

from __future__ import annotations

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import psutil

from run import _isolated_env

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
DEFAULT_PICK_JS = ROOT / "core/crates/coop-preview-protocol/src/pick.js"
WEB_PACKAGE_JSON = ROOT / "apps/web/package.json"

IFRAME_HTML = """<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Embedded Frame</title>
  <style>
    body { margin: 0; padding: 12px; font-family: sans-serif; }
    #frame-btn {
      display: inline-flex; align-items: center; gap: 6px;
      padding: 8px 14px; background: #1d4ed8; color: #ffffff;
      border: 1px solid #1e40af; border-radius: 6px; font-size: 14px;
    }
  </style>
</head>
<body>
  <button id="frame-btn" data-component="FrameAction" data-source="src/FrameAction.tsx:19:7">
    Frame Action
  </button>
  <script>
    window.__frameClicks = 0;
    document.getElementById("frame-btn").addEventListener("click", () => {
      window.__frameClicks += 1;
    });
  </script>
</body>
</html>
"""

MAIN_HTML = """<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Picker Journey Fixture</title>
  <style>
    body { margin: 20px; font-family: system-ui, sans-serif; }
    .row { display: flex; gap: 12px; margin-bottom: 16px; align-items: center; }
    #primary-btn {
      display: inline-flex; padding: 10px 16px; background: rgb(37, 99, 235);
      color: rgb(255, 255, 255); border-radius: 8px; border: 2px solid rgb(30, 64, 175);
      font-size: 15px; font-weight: 600; cursor: pointer;
    }
    .card { padding: 10px 14px; border: 1px solid #cbd5e1; border-radius: 6px; }
    iframe { width: 280px; height: 90px; border: 2px solid #94a3b8; padding: 4px; }
  </style>
</head>
<body>
  <main id="app-root">
    <section class="row" id="toolbar">
      <button id="primary-btn" data-testid="save-action">Save Changes</button>
      <a id="nav-link" href="#should-not-navigate" class="card">Do Not Navigate</a>
      <input id="secret-input" type="password" value="s3cr3t-pass" placeholder="Enter PIN" />
    </section>
    <section class="row" id="framework-targets">
      <button id="react-btn" class="card">React Submit</button>
      <button id="vue-btn" class="card">Vue Button</button>
      <button id="svelte-btn" class="card">Svelte Button</button>
      <div id="attr-card" class="card" data-component="WinCard" data-source="C:\\repo\\src\\WinCard.tsx:18:4">
        Attr Card
      </div>
    </section>
    <section class="row" id="tree-nav">
      <div id="nav-parent" class="card">
        <span id="nav-child-a">Child A</span>
        <span id="nav-child-b">Child B</span>
      </div>
      <img id="huge-data-img" width="48" height="24" alt="Tiny" />
    </section>
    <section class="row">
      <coop-shadow-card id="shadow-host"></coop-shadow-card>
      <iframe id="child-frame" src="/frame.html"></iframe>
      <iframe id="opaque-frame" sandbox="" srcdoc="<button>Opaque</button>"></iframe>
    </section>
    <section class="row" id="dup-row">
      <button id="dup-id" class="card">Dup First</button>
      <button id="dup-id" class="card">Dup Second</button>
    </section>
  </main>
  <script>
    window.__pageClicks = 0;
    document.getElementById("primary-btn").addEventListener("click", () => { window.__pageClicks += 1; });
    document.getElementById("nav-link").addEventListener("click", () => { window.__pageClicks += 1; });
    document.getElementById("huge-data-img").setAttribute("src", "data:image/png;base64," + "A".repeat(400));

    // React 18/19 simulated fiber chain
    function SubmitButton() {}
    function CheckoutForm() {}
    CheckoutForm.displayName = "CheckoutForm";
    const reactBtn = document.getElementById("react-btn");
    const appFiber = {
      type: function AppShell() {},
      _debugSource: { fileName: "/repo/src/AppShell.tsx", lineNumber: 4, columnNumber: 2 },
      return: null,
    };
    const formFiber = {
      type: { render: CheckoutForm },
      _debugStack: new Error("stack"),
      return: appFiber,
    };
    formFiber._debugStack.stack =
      "Error\\n" +
      "    at reactInternal (http://127.0.0.1/node_modules/react-dom/cjs/react-dom.development.js:99:1)\\n" +
      "    at CheckoutForm (http://127.0.0.1/src/CheckoutForm.tsx:27:9)";
    const submitFiber = {
      type: SubmitButton,
      _debugSource: { fileName: "/repo/src/SubmitButton.tsx", lineNumber: 12, columnNumber: 5 },
      return: formFiber,
    };
    reactBtn.__reactFiber$test123 = {
      type: "button",
      _debugSource: { fileName: "/repo/src/SubmitButton.tsx", lineNumber: 14, columnNumber: 11 },
      return: submitFiber,
    };

    // Vue 3 simulated component chain
    document.getElementById("vue-btn").__vueParentComponent = {
      type: { __name: "PriceBadge", __file: "src/components/PriceBadge.vue" },
      parent: { type: { name: "PricingPanel", __file: "src/views/PricingPanel.vue" }, parent: null },
    };

    // Svelte simulated metadata
    document.getElementById("svelte-btn").__svelte_meta = {
      loc: { file: "src/lib/Counter.svelte", line: 23, char: 6 },
    };

    // Open Shadow DOM custom element
    class CoopShadowCard extends HTMLElement {
      constructor() {
        super();
        const root = this.attachShadow({ mode: "open" });
        root.innerHTML =
          '<style>button{padding:8px 12px;background:#0f766e;color:#fff;border:none;border-radius:6px;}</style>' +
          '<button id="shadow-btn">Inside Shadow</button>';
      }
    }
    customElements.define("coop-shadow-card", CoopShadowCard);
  </script>
</body>
</html>
"""

NODE_HARNESS = r"""
import * as assert from "node:assert/strict";
import * as fs from "node:fs";
import * as moduleApi from "node:module";

const cfg = JSON.parse(process.env.COOP_PICKER_CFG || "{}");
const picker = fs.readFileSync(cfg.pickJsPath, "utf8").replace(/^export default /, "");
const inspect = fs.readFileSync(cfg.inspectJsPath, "utf8").replace(/^export default /, "");
const pickScript = "(() => { const inspect = " + inspect + "; const pick = " + picker +
  "; return pick(inspect); })()";
const { chromium } = moduleApi.createRequire(cfg.webPackageJson)("playwright");

function assertFrame(frame, label) {
  assert.equal(typeof frame, "object", `${label}: frame must be object`);
  assert.notEqual(frame, null, `${label}: frame must not be null`);
  const keys = Object.keys(frame).sort();
  assert.deepEqual(
    keys,
    ["columnNumber", "fileName", "functionName", "lineNumber"],
    `${label}: PickedElementStackFrame exact keys mismatch`,
  );
  assert.ok(frame.functionName === null || typeof frame.functionName === "string", `${label}: functionName`);
  assert.ok(frame.fileName === null || typeof frame.fileName === "string", `${label}: fileName`);
  assert.ok(
    frame.lineNumber === null || (typeof frame.lineNumber === "number" && Number.isInteger(frame.lineNumber)),
    `${label}: lineNumber`,
  );
  assert.ok(
    frame.columnNumber === null || (typeof frame.columnNumber === "number" && Number.isInteger(frame.columnNumber)),
    `${label}: columnNumber`,
  );
}

function assertElementShape(el, label) {
  for (const k of [
    "selector", "tagName", "text", "rect", "url", "title",
    "htmlPreview", "styles", "componentName", "source", "stack",
  ]) {
    assert.ok(k in el, `${label}: missing key ${k}`);
  }
  assert.equal(typeof el.selector, "string");
  assert.ok(el.selector.length > 0 && el.selector.length <= 4096);
  assert.equal(typeof el.tagName, "string");
  assert.equal(typeof el.text, "string");
  assert.ok(el.text.length <= 1024);
  assert.equal(typeof el.htmlPreview, "string");
  assert.ok(el.htmlPreview.length <= 4000);
  assert.equal(typeof el.styles, "string");
  assert.ok(el.styles.length <= 4000);
  assert.ok(el.componentName === null || typeof el.componentName === "string");
  assert.ok(Array.isArray(el.stack), `${label}: stack must be array`);
  if (el.source !== null) assertFrame(el.source, `${label}.source`);
  el.stack.forEach((f, idx) => assertFrame(f, `${label}.stack[${idx}]`));
  for (const rk of ["x", "y", "width", "height", "top", "right", "bottom", "left"]) {
    assert.ok(typeof el.rect[rk] === "number" && Number.isFinite(el.rect[rk]), `${label}.rect.${rk}`);
  }
}

function assertResultShape(res, expectedCount, label) {
  assert.ok(res && typeof res === "object", `${label}: expected result object`);
  assert.ok(Array.isArray(res.elements), `${label}: elements must be array`);
  assert.equal(res.elements.length, expectedCount, `${label}: elements length`);
  assert.equal(typeof res.url, "string");
  assert.equal(typeof res.title, "string");
  res.elements.forEach((el, i) => assertElementShape(el, `${label}.elements[${i}]`));
  const first = res.elements[0];
  for (const k of ["selector", "tagName", "text", "htmlPreview", "styles", "componentName"]) {
    assert.equal(res[k], first[k], `${label}: legacy top-level ${k} mismatch`);
  }
  assert.deepEqual(res.rect, first.rect, `${label}: legacy top-level rect mismatch`);
  assert.deepEqual(res.source, first.source, `${label}: legacy top-level source mismatch`);
  assert.deepEqual(res.stack, first.stack, `${label}: legacy top-level stack mismatch`);
}

async function assertCleanDom(page, label) {
  const state = await page.evaluate(() => ({
    roots: document.querySelectorAll("[data-coop-picker-root]").length,
    hasCancel: "cancelCoopPicker" in globalThis,
  }));
  assert.equal(state.roots, 0, `${label}: picker overlay leaked in DOM`);
  assert.equal(state.hasCancel, false, `${label}: cancelCoopPicker leaked on globalThis`);
}

async function clickCenter(page, locator, opts = {}) {
  const box = await locator.boundingBox();
  assert.ok(box && box.width > 0 && box.height > 0, "target element has no bounding box");
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  if (opts.shift) await page.keyboard.down("Shift");
  await page.mouse.click(x, y);
  if (opts.shift) await page.keyboard.up("Shift");
  return box;
}

const results = [];
// Playwright Chromium uses --remote-debugging-pipe by default (never TCP debugging port).
const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
  args: ["--no-proxy-server"],
});
try {
  const context = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  const page = await context.newPage();
  const pageErrors = [];
  page.on("pageerror", (e) => pageErrors.push(e.message));
  await page.goto(cfg.url, { waitUntil: "load" });
  // Only the test driver can inspect the closed root, over Playwright's private pipe.
  const inspector = await context.newCDPSession(page);
  async function overlay(selector) {
    const { root } = await inspector.send("DOM.getDocument", { depth: -1, pierce: true });
    const find = node => {
      if (node.attributes?.includes("data-coop-picker-root")) return node;
      for (const child of node.children ?? []) {
        const match = find(child);
        if (match) return match;
      }
    };
    const host = find(root);
    assert.equal(host?.shadowRoots?.[0]?.shadowRootType, "closed");
    assert.ok(await page.evaluate(() => {
      const el = document.querySelector("[data-coop-picker-root]");
      return !el.shadowRoot && el.matches('[popover="manual"]:popover-open');
    }));
    const { nodeId } = await inspector.send("DOM.querySelector", {
      nodeId: host.shadowRoots[0].nodeId, selector,
    });
    assert.ok(nodeId, selector);
    return nodeId;
  }
  async function clickOverlay(action) {
    const nodeId = await overlay('[data-coop-picker-action="' + action + '"]');
    const { model } = await inspector.send("DOM.getBoxModel", {nodeId});
    const [x, y, , , x2, y2] = model.border;
    await page.mouse.click((x + x2) / 2, (y + y2) / 2);
  }
"""

NODE_HARNESS += r"""
  // 1. Single-click pick + schema + style + click interception + zero residue
  {
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await clickCenter(page, page.locator("#primary-btn"));
    const res = await pickP;
    assertResultShape(res, 1, "single-click");
    assert.equal(res.elements[0].selector, "#primary-btn");
    assert.equal(res.elements[0].tagName, "button");
    assert.equal(res.elements[0].text, "Save Changes");
    assert.ok(res.elements[0].htmlPreview.includes("Save Changes"));
    // CSS Flexbox blockifies inline-flex children to computed display: flex
    assert.ok(res.elements[0].styles.includes("display: flex;"), `got styles: ${res.elements[0].styles}`);
    assert.ok(res.elements[0].styles.includes("background-color: rgb(37, 99, 235);"));
    assert.equal(await page.evaluate(() => window.__pageClicks), 0, "page click handler must not fire");
    await assertCleanDom(page, "single-click");
    results.push("single-click-schema-and-intercept");
  }

  // 2. React 18/19 fiber (_debugSource + _debugStack + react-dom filter), Vue, Svelte, Win32 data-source
  {
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await clickCenter(page, page.locator("#react-btn"));
    const res = await pickP;
    assertResultShape(res, 1, "react-fiber");
    const el = res.elements[0];
    assert.equal(el.componentName, "SubmitButton");
    assert.deepEqual(el.source, {
      functionName: "SubmitButton",
      fileName: "/repo/src/SubmitButton.tsx",
      lineNumber: 14,
      columnNumber: 11,
    });
    assert.ok(el.stack.some((f) => f.functionName === "CheckoutForm" && f.lineNumber === 27));
    assert.ok(el.stack.some((f) => f.functionName === "AppShell" && f.lineNumber === 4));
    assert.ok(!el.stack.some((f) => (f.fileName || "").includes("node_modules/react-dom")));
    results.push("react-fiber-source-and-stack");
  }
  {
    for (const [sel, expComp, expFile, expLine, expCol] of [
      ["#vue-btn", "PriceBadge", "src/components/PriceBadge.vue", null, null],
      ["#svelte-btn", null, "src/lib/Counter.svelte", 23, 6],
      ["#attr-card", "WinCard", "C:\\repo\\src\\WinCard.tsx", 18, 4],
    ]) {
      const pickP = page.evaluate(pickScript);
      await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
      await clickCenter(page, page.locator(sel));
      const res = await pickP;
      assertResultShape(res, 1, `fw-${sel}`);
      const el = res.elements[0];
      assert.equal(el.componentName, expComp, `${sel} componentName`);
      assert.ok(el.source, `${sel} missing source`);
      assert.equal(el.source.fileName, expFile, `${sel} fileName`);
      assert.equal(el.source.lineNumber, expLine, `${sel} lineNumber`);
      assert.equal(el.source.columnNumber, expCol, `${sel} columnNumber`);
    }
    results.push("vue-svelte-windows-attr-sources");
  }

  // 3. Multi-select Shift+Click toggle + Backspace undo + Enter confirm + HUD Done button
  {
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await clickCenter(page, page.locator("#primary-btn"), { shift: true });
    await clickCenter(page, page.locator("#vue-btn"), { shift: true });
    await clickCenter(page, page.locator("#attr-card"), { shift: true });
    // Toggle #vue-btn off
    await clickCenter(page, page.locator("#vue-btn"), { shift: true });
    // Undo #attr-card with Backspace, then re-add #svelte-btn
    await page.keyboard.press("Backspace");
    await clickCenter(page, page.locator("#svelte-btn"), { shift: true });
    await overlay('[data-coop-picker-count="2"]');
    await page.keyboard.press("Enter");
    const res = await pickP;
    assertResultShape(res, 2, "multi-select-enter");
    assert.deepEqual(res.elements.map((e) => e.selector), ["#primary-btn", "#svelte-btn"]);
    assert.equal(res.selector, "#primary-btn", "legacy top-level selector should match first element");
    await assertCleanDom(page, "multi-select-enter");
    results.push("multi-select-toggle-undo-enter");
  }

  // 4. Multi-select confirmed via HUD Done button
  {
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await clickCenter(page, page.locator("#nav-child-a"), { shift: true });
    await clickCenter(page, page.locator("#nav-child-b"), { shift: true });
    await clickOverlay("done");
    const res = await pickP;
    assertResultShape(res, 2, "multi-select-hud-done");
    assert.deepEqual(res.elements.map((e) => e.selector), ["#nav-child-a", "#nav-child-b"]);
    await assertCleanDom(page, "multi-select-hud-done");
    results.push("multi-select-hud-done-button");
  }

  // 5. Keyboard DOM tree navigation (ArrowUp -> ArrowDown -> ArrowRight -> Enter)
  {
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    const childBox = await page.locator("#nav-child-a").boundingBox();
    await page.mouse.move(childBox.x + childBox.width / 2, childBox.y + childBox.height / 2);
    await page.keyboard.press("ArrowUp");
    await page.keyboard.press("ArrowDown");
    await page.keyboard.press("ArrowRight");
    await page.keyboard.press("Enter");
    const res = await pickP;
    assertResultShape(res, 1, "keyboard-nav");
    assert.equal(res.elements[0].selector, "#nav-child-b");
    await assertCleanDom(page, "keyboard-nav");
    results.push("keyboard-tree-navigation");
  }
"""

NODE_HARNESS += r"""
  // 6. Shadow DOM piercing & Same-Origin Iframe piercing
  {
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    const shadowBtn = page.locator("#shadow-host >> #shadow-btn");
    await clickCenter(page, shadowBtn);
    const res = await pickP;
    assertResultShape(res, 1, "shadow-dom");
    assert.equal(res.elements[0].selector, "#shadow-host >>> #shadow-btn");
    assert.equal(res.elements[0].componentName, "coop-shadow-card");
    assert.equal(res.elements[0].text, "Inside Shadow");
    await assertCleanDom(page, "shadow-dom");
    results.push("shadow-dom-piercing");
  }
  {
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    const frameBtn = page.frameLocator("#child-frame").locator("#frame-btn");
    const frameBox = await frameBtn.boundingBox();
    assert.ok(frameBox && frameBox.width > 0);
    await page.mouse.move(frameBox.x + frameBox.width / 2, frameBox.y + frameBox.height / 2);
    await page.mouse.click(frameBox.x + frameBox.width / 2, frameBox.y + frameBox.height / 2);
    const res = await pickP;
    assertResultShape(res, 1, "same-origin-iframe");
    assert.equal(res.elements[0].selector, "#child-frame >>> #frame-btn");
    assert.equal(res.elements[0].componentName, "FrameAction");
    assert.deepEqual(res.elements[0].source, {
      functionName: "FrameAction",
      fileName: "src/FrameAction.tsx",
      lineNumber: 19,
      columnNumber: 7,
    });
    assert.ok(Math.abs(res.elements[0].rect.x - frameBox.x) <= 3, "iframe rect.x should be top-viewport coords");
    assert.ok(Math.abs(res.elements[0].rect.y - frameBox.y) <= 3, "iframe rect.y should be top-viewport coords");
    const frameClicks = await page.frameLocator("#child-frame").locator("body").evaluate(() => window.__frameClicks);
    assert.equal(frameClicks, 0, "iframe click handler must not fire");
    await assertCleanDom(page, "same-origin-iframe");
    results.push("same-origin-iframe-piercing");
  }

  // 7. Cancel semantics: Escape, globalThis.cancelCoopPicker?.(), singleton re-entry
  {
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await page.keyboard.press("Escape");
    assert.equal(await pickP, null, "Escape must resolve null");
    await assertCleanDom(page, "cancel-escape");

    const pickP2 = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await page.evaluate(() => { globalThis.cancelCoopPicker?.(); });
    assert.equal(await pickP2, null, "cancelCoopPicker() must resolve null");
    await assertCleanDom(page, "cancel-global");

    const firstP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    const secondP = page.evaluate(pickScript);
    assert.equal(await firstP, null, "Re-invoking picker must cancel previous session with null");
    await clickCenter(page, page.locator("#primary-btn"));
    const secondRes = await secondP;
    assertResultShape(secondRes, 1, "reentry-second");
    await assertCleanDom(page, "reentry-second");
    results.push("cancel-and-singleton-reentry");
  }

  // 8. Security & Hygiene: untrusted click ignored, password redacted, data URI truncated, link no-nav
  {
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await page.evaluate(() => {
      document.getElementById("primary-btn").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    });
    const stillActive = await page.evaluate(() => typeof globalThis.cancelCoopPicker === "function");
    assert.equal(stillActive, true, "Untrusted synthetic click must be ignored");
    await clickCenter(page, page.locator("#secret-input"));
    const secretRes = await pickP;
    assertResultShape(secretRes, 1, "password-redact");
    assert.ok(!secretRes.elements[0].text.includes("s3cr3t-pass"), "password value leaked in text");
    assert.ok(!secretRes.elements[0].htmlPreview.includes("s3cr3t-pass"), "password value leaked in htmlPreview");

    const pickImg = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await clickCenter(page, page.locator("#huge-data-img"));
    const imgRes = await pickImg;
    assertResultShape(imgRes, 1, "data-uri-truncate");
    assert.ok(imgRes.elements[0].htmlPreview.includes("[truncated]"), "huge data URI should truncate");

    const hashBefore = await page.evaluate(() => location.hash);
    const pickLink = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await clickCenter(page, page.locator("#nav-link"));
    await pickLink;
    assert.equal(await page.evaluate(() => location.hash), hashBefore, "clicking link while picking must not navigate");
    results.push("security-untrusted-password-truncation-nonav");
  }
"""

NODE_HARNESS += r"""
  // 9. Isolated CDP worlds still support DOM metadata even without framework expandos.
  {
    const cdp = await context.newCDPSession(page);
    const tree = await cdp.send("Page.getFrameTree");
    const frameId = tree.frameTree.frame.id;
    const world = await cdp.send("Page.createIsolatedWorld", {
      frameId,
      worldName: "coop-preview-tools",
    });
    const ctxId = world.executionContextId;

    const evalP = cdp.send("Runtime.evaluate", {
      contextId: ctxId,
      expression: pickScript,
      awaitPromise: true,
      returnByValue: true,
      timeout: 30000,
    });
    await page.waitForSelector("[data-coop-picker-root]", { state: "attached", timeout: 5000 });
    await clickCenter(page, page.locator("#attr-card"));
    const cdpRes = await evalP;
    assert.equal(cdpRes.exceptionDetails, undefined, "CDP isolated world threw exception");
    const val = cdpRes.result.value;
    assertResultShape(val, 1, "cdp-isolated-world-pick");
    assert.equal(val.elements[0].componentName, "WinCard");
    assert.equal(val.elements[0].source.fileName, "C:\\repo\\src\\WinCard.tsx");
    assert.equal(val.elements[0].source.lineNumber, 18);
    assert.equal(val.elements[0].source.columnNumber, 4);

    // Cancel from isolated world via exact visible.rs expression
    const evalCancelP = cdp.send("Runtime.evaluate", {
      contextId: ctxId,
      expression: pickScript,
      awaitPromise: true,
      returnByValue: true,
      timeout: 30000,
    });
    await page.waitForSelector("[data-coop-picker-root]", { state: "attached", timeout: 5000 });
    await cdp.send("Runtime.evaluate", {
      contextId: ctxId,
      expression: "globalThis.cancelCoopPicker?.(); null",
      awaitPromise: true,
      returnByValue: true,
      timeout: 3000,
    });
    const cancelRes = await evalCancelP;
    assert.equal(cancelRes.exceptionDetails, undefined);
    assert.equal(cancelRes.result.value, null, "CDP isolated cancel must resolve null");
    await assertCleanDom(page, "cdp-isolated-cancel");
    await cdp.detach();
    results.push("cdp-isolated-world-pick-and-cancel");
  }

  // 10. Edge cases: duplicate ID disambiguation, opaque sandbox iframe fallback, HUD Clear/Cancel, hover tooltip
  {
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    const reactBox = await page.locator("#react-btn").boundingBox();
    await page.mouse.move(reactBox.x + reactBox.width / 2, reactBox.y + reactBox.height / 2);
    const tip = await inspector.send("DOM.describeNode", {nodeId: await overlay(".tip"), depth: 1});
    const tipText = tip.node.children.map(n => n.nodeValue).join("");
    assert.ok(tipText.includes("<SubmitButton>"), `hover tooltip should show component name, got: ${tipText}`);
    const dupSecond = page.locator("#dup-row button").nth(1);
    await clickCenter(page, dupSecond);
    const dupRes = await pickP;
    assertResultShape(dupRes, 1, "duplicate-id");
    assert.notEqual(dupRes.elements[0].selector, "#dup-id", "duplicate id must not emit ambiguous #dup-id");
    assert.equal(
      await page.evaluate((sel) => document.querySelector(sel)?.textContent?.trim(), dupRes.elements[0].selector),
      "Dup Second",
    );

    const pickOpaque = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    const opaque = page.locator("#opaque-frame");
    const frameBox = await opaque.boundingBox();
    assert.ok(frameBox, "sandboxed iframe must have a bounding box");
    const x = Math.floor(frameBox.x + frameBox.width / 2);
    const y = Math.floor(frameBox.y + frameBox.height / 2);
    // The compositor may still route input to the out-of-process iframe after
    // layout shows the shield. Capture the hit point to commit the new surface.
    await page.screenshot({ clip: { x, y, width: 1, height: 1 } });
    assert.ok(await page.evaluate(([x, y]) =>
      document.elementFromPoint(x, y)?.hasAttribute("data-coop-picker-root"), [x, y]),
      "picker shield must cover the sandboxed iframe");
    await clickCenter(page, opaque);
    await page.locator("[data-coop-picker-root]").waitFor({ state: "detached", timeout: 5000 });
    const opaqueRes = await pickOpaque;
    assertResultShape(opaqueRes, 1, "opaque-sandbox-iframe");
    assert.equal(opaqueRes.elements[0].tagName, "iframe");
    assert.equal(opaqueRes.elements[0].selector, "#opaque-frame");

    const pickHudCancel = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await clickCenter(page, page.locator("#primary-btn"), { shift: true });
    await clickOverlay("cancel");
    assert.equal(await pickHudCancel, null, "HUD cancel button must resolve null");
    await assertCleanDom(page, "hud-cancel");
    results.push("edge-dup-id-opaque-iframe-tooltip-hud-cancel");
  }

  assert.deepEqual(pageErrors, [], `Unexpected page errors: ${pageErrors.join("; ")}`);
  // A picker must remain above a modal without intercepting the wheel or closing
  // the underlying dialog when Escape dismisses the picker.
  {
    await page.evaluate(() => {
      const dialog = document.createElement("dialog");
      dialog.style.cssText = "margin:20px;width:440px;height:220px;overflow:auto";
      dialog.innerHTML = '<div style="height:720px;padding-top:72px"><button class="Button__a2Bg7 act-primary" ' +
        'style="height:64px;width:240px">Confirm</button><button>Dismiss</button></div>';
      document.body.append(dialog);
      const button = dialog.querySelector("button");
      window.__getterCalls = 0;
      Object.defineProperty(button, "__reactFiber$private", {
        get() { window.__getterCalls++; throw new Error("Do not invoke page metadata getters"); },
      });
      dialog.showModal();
    });
    const modal = page.locator("dialog");
    const btn = modal.locator("button").first();
    const pickP = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    const box = await btn.boundingBox();
    await page.mouse.move(box.x + 15, box.y + 30);
    await page.mouse.wheel(0, 25);
    await page.waitForFunction(() => document.querySelector("dialog").scrollTop >= 20);
    await inspector.send("Emulation.setPageScaleFactor", {pageScaleFactor: 1.25});
    await page.waitForFunction(() => visualViewport.scale > 1.2);
    const highlight = await inspector.send("DOM.getBoxModel", {nodeId: await overlay(".hover")});
    const rect = await btn.evaluate(el => el.getBoundingClientRect().toJSON());
    assert.ok(Math.abs(highlight.model.border[0] - rect.x) < 2);
    assert.ok(Math.abs(highlight.model.border[1] - rect.y) < 2);
    await inspector.send("Emulation.setPageScaleFactor", {pageScaleFactor: 1});
    await clickCenter(page, btn);
    const result = await pickP;
    assertResultShape(result, 1, "modal");
    assert.equal(result.selector, ".act-primary");
    assert.equal(await page.evaluate(() => window.__getterCalls), 0);
    const cancel = page.evaluate(pickScript);
    await page.waitForFunction(() => typeof globalThis.cancelCoopPicker === "function");
    await page.keyboard.press("Escape");
    assert.equal(await cancel, null);
    assert.equal(await modal.evaluate(el => el.matches(":modal")), true);
    await assertCleanDom(page, "modal");
    results.push("modal-top-layer-zoom-wheel-stable-selector-passive-metadata");
  }
  assert.deepEqual(pageErrors, [], "Unexpected modal page error");
  console.log(JSON.stringify({ ok: true, passed: results.length, cases: results }));
} finally {
  await browser.close();
}
"""


class _FixtureHandler(BaseHTTPRequestHandler):
    def do_GET(self) -> None:  # noqa: N802
        body = IFRAME_HTML if self.path.startswith("/frame.html") else MAIN_HTML
        raw = body.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def log_message(self, format: str, *args: object) -> None:
        return


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pick-js", type=Path, default=DEFAULT_PICK_JS)
    parser.add_argument("--home-dir", type=Path, default=ROOT / ".tmp")
    args = parser.parse_args()
    base = args.home_dir.resolve()
    if not base.is_relative_to((ROOT / ".tmp").resolve()):
        parser.error("--home-dir must be under .tmp")
    base.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=base, prefix="picker-") as home:
        return exercise(args.pick_js.resolve(strict=True), Path(home))

def exercise(pick_js: Path, home: Path) -> int:
    web_pkg = WEB_PACKAGE_JSON.resolve(strict=True)
    node = shutil.which("node")
    if not node:
        raise RuntimeError("node executable not found on PATH")

    server = ThreadingHTTPServer(("127.0.0.1", 0), _FixtureHandler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()

    env = _isolated_env(home, include_playwright=True)
    cfg = json.dumps({
        "url": f"http://127.0.0.1:{port}/",
        "pickJsPath": str(pick_js),
        "inspectJsPath": str(pick_js.with_name("inspect.js")),
        "webPackageJson": str(web_pkg),
    })
    env["COOP_PICKER_CFG"] = cfg
    proc = subprocess.Popen(
        [node, "--input-type=module", "-"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        cwd=ROOT,
    )
    created = psutil.Process(proc.pid).create_time()
    try:
        out, err = proc.communicate(NODE_HARNESS.encode("utf-8"), timeout=90)
    except subprocess.TimeoutExpired:
        if proc.poll() is None and psutil.Process(proc.pid).create_time() == created:
            proc.kill()
        out, err = proc.communicate(timeout=10)
        sys.stderr.write(err.decode("utf-8", errors="replace"))
        raise RuntimeError(f"Playwright picker verification timed out (tracked PID {proc.pid})")
    finally:
        server.shutdown()
        server.server_close()
        thread.join()

    if out:
        sys.stdout.write(out.decode("utf-8", errors="replace"))
    if err:
        sys.stderr.write(err.decode("utf-8", errors="replace"))
    return proc.returncode


if __name__ == "__main__":
    sys.exit(main())
