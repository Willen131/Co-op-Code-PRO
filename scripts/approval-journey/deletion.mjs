import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodeSqlite from "node:sqlite";

export async function answerBeforeDeletion(page) {
  const cobalt = page.getByRole("button", { name: /Cobalt/ });
  const standard = page.getByRole("button", { name: /Standard/ });
  await cobalt.click();
  await standard.click();
  await page
    .locator("[data-pending-user-input-panel=true]")
    .getByRole("button", { name: /^(Previous( question)?|上一题)$/ })
    .click();
  await cobalt.waitFor();
  NodeAssert.equal(await cobalt.getAttribute("aria-pressed"), "true");
  await page.getByRole("button", { name: /Orange/ }).click();
  await standard.waitFor();
  NodeAssert.equal(await standard.getAttribute("aria-pressed"), "true");
  await page
    .locator("[data-pending-user-input-panel=true]")
    .getByRole("button", { name: /^提交$|^Submit( answers)?$/ })
    .click();
  return "Ready to delete.";
}

// Capture the server's real task IDs before deletion removes the task links.
function completedChildren() {
  const db = new NodeSqlite.DatabaseSync("userdata/statev2.sqlite", { readOnly: true });
  try {
    const rows = db
      .prepare(
        `SELECT t.thread_id AS id, t.title, s.origin, s.status
         FROM orchestration_v2_projection_subagents s
         JOIN orchestration_v2_projection_threads t ON t.thread_id = s.child_thread_id
         WHERE s.thread_id = 'thr_journey' ORDER BY t.title`,
      )
      .all();
    NodeAssert.deepEqual(
      rows.map((row) => [row.title, row.origin, row.status]),
      [
        ["Journey child 0", "app_owned", "completed"],
        ["Journey child 2", "app_owned", "completed"],
      ],
    );
    NodeAssert.equal(
      db.prepare("SELECT count(*) AS n FROM orchestration_v2_deleted_thread_ids").get().n,
      0,
    );
    return rows;
  } finally {
    db.close();
  }
}

async function waitForDrafts(page, expected) {
  await page.waitForFunction((entries) => {
    const stored = JSON.parse(localStorage.getItem("coop:composer-drafts:v1"));
    const drafts = stored?.state?.draftsByThreadKey;
    return (
      drafts &&
      entries.every(([key, value]) =>
        value === null ? !Object.hasOwn(drafts, key) : drafts[key]?.prompt === value,
      )
    );
  }, Object.entries(expected));
}

async function checkCache(page, present, absent = []) {
  await page.waitForFunction(
    async ({ present, absent }) => {
      const request = (query) =>
        new Promise((resolve, reject) => {
          query.onsuccess = () => resolve(query.result);
          query.onerror = () => reject(query.error);
        });
      const db = await request(indexedDB.open("coop:connection-runtime"));
      try {
        const keys = await request(db.transaction("thread").objectStore("thread").getAllKeys());
        return (
          present.every((key) => keys.includes(key)) && absent.every((key) => !keys.includes(key))
        );
      } finally {
        db.close();
      }
    },
    { present, absent },
    { polling: 120, timeout: 12000 },
  );
}

export async function deleteFamily(page, editor, scenario) {
  const keep = scenario === "H-keep";
  const direct = scenario === "H-direct";
  const batch = scenario === "H-batch";
  const extra = batch ? [{ id: "thr_extra", title: "Journey extra" }] : [];
  const parent = { id: "thr_journey", title: "Journey requests" };
  const control = { id: "thr_control", title: "Journey control" };
  const children = completedChildren();
  const url = new URL(page.url());
  const [, environment, current] = url.pathname.split("/");
  NodeAssert.equal(current, parent.id);
  const key = (thread) => decodeURIComponent(environment) + ":" + thread.id;
  const row = (thread) => page.locator('[data-sidebar-row="' + key(thread) + '"]');
  const heading = (thread) => page.getByRole("heading", { name: thread.title, exact: true });
  const onRoute = (thread) => (location) =>
    decodeURIComponent(location.pathname) ===
    "/" + decodeURIComponent(environment) + "/" + thread.id;
  if (direct) {
    await page.evaluate(() => {
      const setting = "coop:client-settings:v1";
      const saved = JSON.parse(localStorage.getItem(setting) ?? "{}");
      localStorage.setItem(setting, JSON.stringify({ ...saved, confirmThreadDelete: false }));
    });
  }
  const drafts = {};
  for (const thread of [parent, control, ...extra, ...children]) {
    if (thread !== parent) {
      await page.goto(url.origin + "/" + environment + "/" + encodeURIComponent(thread.id));
    }
    await heading(thread).waitFor();
    drafts[key(thread)] = "Unsent draft for " + thread.title;
    await editor.fill(drafts[key(thread)]);
    await waitForDrafts(page, drafts);
    await checkCache(page, [key(thread)]);
  }

  const active = scenario === "H" ? parent : children[1];
  if (active === parent) await row(parent).click();
  await page.waitForURL(onRoute(active));
  await heading(active).waitFor();
  const dialog = page.getByRole("alertdialog");
  const choice = dialog.getByRole("checkbox", {
    name: /Also delete delegated conversations|同时删除委派的子会话/,
  });
  async function openDeletion() {
    if (batch) {
      for (const thread of [...extra, parent])
        await row(thread).click({ modifiers: ["ControlOrMeta"] });
    }
    await row(parent).click({ button: "right" });
    const name = batch ? /^(Delete|删除).*2/ : /^(Delete|删除)$/;
    await page.getByRole("menuitem", { name }).click();
    if (direct) return;
    await choice.waitFor();
    NodeAssert.ok(await choice.isChecked(), "Delegated conversations must default to checked");
    NodeAssert.deepEqual(
      (await dialog.getByRole("listitem").allTextContents()).sort(),
      children.map((child) => child.title),
    );
  }

  if (direct) {
    await openDeletion();
    NodeAssert.equal(await dialog.count(), 0);
  } else {
    if (!batch) {
      await openDeletion();
      await choice.uncheck();
      await dialog.getByRole("button", { name: /^(Cancel|取消)$/ }).click();
      await dialog.waitFor({ state: "detached" });
      NodeAssert.ok(onRoute(active)(new URL(page.url())));
      NodeAssert.deepEqual(completedChildren(), children);
      await waitForDrafts(page, drafts);
    }
    await openDeletion();
    if (keep) await choice.uncheck();
    NodeAssert.equal(await choice.isChecked(), !keep);
    await page.screenshot({ path: "deletion-confirm.png" });
    await dialog.getByRole("button", { name: /^(Confirm|确认)$/ }).click();
    await dialog.waitFor({ state: "detached" });
  }
  await row(parent).waitFor({ state: "detached" });
  const removed = keep ? [parent] : [parent, ...extra, ...children];
  for (const thread of removed) drafts[key(thread)] = null;
  const survivor = keep ? active : control;
  async function checkSurvivor() {
    await page.waitForURL(onRoute(survivor));
    await heading(survivor).waitFor();
    await waitForDrafts(page, drafts);
    await editor.filter({ hasText: drafts[key(survivor)] }).waitFor();
    const present = keep ? [control, ...children] : [control];
    await checkCache(page, present.map(key), removed.map(key));
    for (const thread of removed) NodeAssert.equal(await row(thread).count(), 0);
    NodeFS.appendFileSync(
      "deletion.jsonl",
      JSON.stringify({ path: new URL(page.url()).pathname, removed: removed.map((t) => t.id) }) +
        "\n",
    );
  }
  await checkSurvivor();
  await page.reload();
  await checkSurvivor();
  if (keep) await page.getByText("Worker 2 done.", { exact: true }).first().waitFor();
}
