// Independent stdio peer. Persist the native history across app-server processes.
import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";
import * as NodeTimersPromises from "node:timers/promises";

if (process.argv.includes("--version")) {
  console.log("codex-cli 0.155.0");
  process.exit(0);
}

const home = process.argv[2];
const journal = NodePath.join(home, "peer.jsonl");
const history = NodePath.join(home, "history.json");
const threadId = "telemetry-journey";
const send = (frame) => console.log(JSON.stringify(frame));
const record = (row) =>
  NodeFS.appendFileSync(journal, JSON.stringify({ at: Date.now(), ...row }) + "\n");
const turns = () =>
  NodeFS.existsSync(history) ? JSON.parse(NodeFS.readFileSync(history, "utf8")) : [];

async function start(id, input) {
  const previous = turns();
  const turnId = "turn-" + process.pid + "-" + previous.length;
  const notify = (method, params) => send({ method, params: { threadId, turnId, ...params } });
  const text = JSON.stringify(input);
  const label = text.includes("Continue from the previous interrupted turn.")
    ? "resumed"
    : ["measure", "skill", "quota"].find((name) => text.includes("probe-" + name));
  NodeAssert.ok(label, "Unexpected turn");
  NodeAssert.equal(label === "resumed", previous.at(-1)?.limited === true);
  record({ label, turnId });
  previous.push({ id: turnId, limited: label === "quota" });
  NodeFS.writeFileSync(history, JSON.stringify(previous));
  send({ id, result: { turn: { id: turnId } } });
  notify("turn/started", { turn: { id: turnId } });

  if (label === "quota") {
    const resetAt = new Date(Date.now() + 4000).toISOString();
    record({ resetAt });
    const error = {
      message: "Usage limit reached",
      codexErrorInfo: { usageLimitExceeded: { resetAt } },
    };
    notify("turn/completed", { turn: { id: turnId, status: "failed", error } });
    return;
  }

  const complete = (key, message) =>
    notify("item/completed", { item: { id: key, type: "agentMessage", text: message } });
  if (label === "measure") {
    for (const key of ["first", "second"]) {
      if (key === "second") {
        // A gap between messages can be model time. Mark the tool interval explicitly.
        const item = {
          id: "pause",
          type: "mcpToolCall",
          server: "qa",
          tool: "delay",
          arguments: {},
        };
        notify("item/started", { item });
        await NodeTimersPromises.setTimeout(1600);
        notify("item/completed", { item: { ...item, status: "completed" } });
      }
      const delta = (part) => notify("item/agentMessage/delta", { itemId: key, delta: part });
      delta(key);
      await NodeTimersPromises.setTimeout(300);
      delta(" segment");
      complete(key, key + " segment");
    }
    const last = { totalTokens: 300, inputTokens: 240, cachedInputTokens: 50, outputTokens: 60 };
    notify("thread/tokenUsage/updated", { tokenUsage: { last, modelContextWindow: 8192 } });
  } else if (label === "skill") {
    const path = NodePath.join(home, "..", "project", ".agents", "skills", "raw-read", "SKILL.md");
    const raw = JSON.stringify({ padding: "x".repeat(20000), file_path: path });
    NodeAssert.ok(raw.indexOf("SKILL.md") > 16 * 1024);
    const item = { id: "read", type: "dynamicToolCall", tool: "read_file", arguments: raw };
    notify("item/started", { item });
    const result = NodeFS.readFileSync(path, "utf8");
    notify("item/completed", { item: { ...item, result, status: "completed" } });
    record({ offset: raw.indexOf("SKILL.md") });
    complete("read-done", "Skill read completed");
  } else {
    complete("resumed", "Quota continuation finished");
  }
  notify("turn/completed", { turn: { id: turnId, status: "completed" } });
}

for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
  const { id, method, params } = JSON.parse(line);
  if (method === "thread/start" || method === "thread/resume") {
    if (method === "thread/resume") NodeAssert.equal(params.threadId, threadId);
    send({ id, result: { thread: { id: threadId } } });
  } else if (method === "turn/start") {
    await start(id, params.input);
  } else if (method === "thread/turns/list") {
    const data = turns().reverse().slice(0, params.limit);
    send({ id, result: { data, nextCursor: null } });
  } else if (method === "thread/revert") {
    const all = turns();
    NodeAssert.equal(params.beforeTurnId, all.at(-1).id);
    record({ reverted: all.pop().id });
    NodeFS.writeFileSync(history, JSON.stringify(all));
    send({ id, result: { thread: { id: threadId } } });
  } else if (method && id !== undefined) {
    send({ id, result: {} });
  }
}
