// External app-server peer for the private Windows desktop journey. All task
// decisions and tool results come from the server through the Codex protocol.
import * as NodeAssert from "node:assert/strict";
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";
import * as NodeTimersPromises from "node:timers/promises";

const [, , home, ...args] = process.argv;
if (args.includes("--version")) {
  console.log("codex-cli 0.155.0");
  process.exit(0);
}

const path = (name) => NodePath.join(home, "combined-" + name);
const record = (value) => NodeFS.appendFileSync(path("peer.jsonl"), JSON.stringify(value) + "\n");
function gate(name) {
  return new Promise((resolve, reject) => {
    const watcher = NodeFS.watch(home, check);
    const timer = setTimeout(() => {
      watcher.close();
      reject(Error("Missing gate " + name));
    }, 45000);
    function check() {
      if (!NodeFS.existsSync(path(name))) return;
      watcher.close();
      clearTimeout(timer);
      resolve();
    }
    check();
  });
}

// Use an actual subprocess so its stdout, the app-server deltas and the
// subscribed WebView output are checked separately. Hold the command open.
if (args.includes("--emit")) {
  for (const [name, text] of [
    ["subscribed", "Blocking waiting for fi"],
    ["partial", "le lock on build directory token=PRIVATE_SENTINEL\n"],
    ["continue", "Compiling combined\n"],
  ]) {
    await gate(name);
    process.stdout.write(text);
  }
  await gate("finish");
  process.exit(0);
}

let threadId;
let turnId;
let child;
const send = (frame) => console.log(JSON.stringify(frame));
const notify = (method, params) => send({ method, params: { threadId, turnId, ...params } });
const history = () =>
  NodeFS.existsSync(path("history"))
    ? JSON.parse(NodeFS.readFileSync(path("history"), "utf8"))
    : [];
const save = (turns) => NodeFS.writeFileSync(path("history"), JSON.stringify(turns));
const pending = new Map();
let call = 100;
function tool(name, input, expectFailure = false) {
  const id = ++call;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(Error("No reply to " + name)), 30000);
    pending.set(id, (reply) => {
      clearTimeout(timer);
      try {
        const text = reply.result.contentItems[0].text;
        const result = reply.result.success ? JSON.parse(text) : text;
        record({ name, input, result, success: reply.result.success });
        NodeAssert.equal(reply.result.success, !expectFailure, text);
        resolve(result);
      } catch (error) {
        reject(error);
      }
    });
    send({
      id,
      method: "item/tool/call",
      params: {
        threadId,
        turnId,
        callId: "combined-" + id,
        tool: name,
        arguments: input,
      },
    });
  });
}

async function launchWorkers() {
  const inventory = await tool("orchestrator_capabilities", {});
  NodeAssert.ok(!JSON.stringify(inventory).includes("CHECK_PRIVATE_INSTRUCTIONS"));
  const preset = inventory.presets.find((p) => p.id === "sec-audit");
  NodeAssert.equal(preset.readOnly, true);
  NodeAssert.deepEqual(preset.skills, ["review"]);
  NodeAssert.equal(typeof preset.modelAvailable, "boolean");
  const rejection = await tool(
    "delegate_task",
    {
      task: "not permitted",
      presetId: "sec_audit",
      runtimeMode: "full-access",
    },
    true,
  );
  NodeAssert.match(rejection, /Read-only preset/);
  const tasks = [];
  for (const id of ["A", "B"]) {
    const { taskId, childThreadId } = await tool("delegate_task", {
      mode: "async",
      ...(id === "B" ? { presetId: "SecAudit" } : {}),
      isolation: "shared",
      title: "Combined worker " + id,
      task: "COMBINED_WORKER_" + id,
      clientRequestId: "spawn-" + id,
      target: { providerInstanceId: "codex", model: "gpt-6-astra" },
    });
    NodeAssert.ok(taskId && childThreadId);
    tasks.push(taskId);
  }
  const [a, b] = tasks;
  NodeAssert.notEqual(a, b);
  await gate("locked");
  const locked = await tool("task_status", { taskId: a });
  NodeAssert.equal(locked.status, "running");
  NodeAssert.equal(locked.progress.waitingReason, "build_lock");
  NodeAssert.ok(locked.progress.waitingDetail.trim().length > 0);
  NodeAssert.ok(!JSON.stringify(locked).includes("PRIVATE_SENTINEL"));
  NodeAssert.match(locked.next, /Wait for the lock/);
  NodeAssert.match(locked.next, /Do not cancel/);
  NodeFS.writeFileSync(path("continue"), "");
  await gate("compiling");
  const cleared = await tool("task_status", { taskId: a });
  NodeAssert.equal(cleared.progress.activeToolCalls, 1);
  NodeAssert.equal(cleared.progress.waitingReason, undefined);
  NodeAssert.equal(cleared.progress.waitingDetail, undefined);
  NodeFS.writeFileSync(path("finish"), "");
  await gate("terminal");
  const first = { taskId: a, clientRequestId: "cancel-A" };
  const result = await tool("task_cancel", first);
  NodeAssert.equal(result.status, "cancel_requested");
  NodeAssert.deepEqual(await tool("task_cancel", first), result);
  await tool("task_cancel", { ...first, taskId: b }, true);
  const sibling = await tool("task_status", { taskId: b });
  NodeAssert.equal(sibling.status, "running");
  const stopped = await tool("task_cancel", {
    taskId: b,
    clientRequestId: "cancel-B",
    reason: "Combined exercise complete",
  });
  NodeAssert.equal(stopped.status, "cancel_requested");
  for (const taskId of tasks) {
    const state = await tool("task_wait", { taskId, timeoutMs: 10000 });
    NodeAssert.ok(["interrupted", "cancelled"].includes(state.status), JSON.stringify(state));
  }
}

async function command() {
  const item = { id: "build", type: "commandExecution", command: "node combined_codex.mjs --emit" };
  notify("item/started", { item: { ...item, status: "inProgress" } });
  const processHandle = NodeChildProcess.spawn(
    process.execPath,
    [process.argv[1], home, "--emit"],
    {
      windowsHide: true,
      stdio: ["ignore", "pipe", "inherit"],
    },
  );
  const exit = new Promise((resolve, reject) => {
    processHandle.once("error", reject);
    processHandle.once("exit", resolve);
  });
  for await (const data of processHandle.stdout) {
    const delta = data.toString("utf8");
    record({ stdout: delta });
    notify("item/commandExecution/outputDelta", { itemId: item.id, delta });
  }
  const exitCode = await exit;
  NodeAssert.equal(exitCode, 0);
  notify("item/completed", { item: { ...item, status: "completed", exitCode } });
}

async function start(input) {
  const text = JSON.stringify(input);
  child = /COMBINED_WORKER_([AB])/.exec(text)?.[1];
  record({ child: child ?? "parent", turnId, threadId });
  if (child === "A") return command();
  if (child === "B") {
    NodeAssert.match(text, /Read-Only Sandbox Guard/);
    NodeAssert.match(text, /CHECK_PRIVATE_INSTRUCTIONS/);
    NodeAssert.match(text, /Skills: review/);
    notify("item/completed", {
      item: { id: "ready", type: "agentMessage", text: "Sibling ready" },
    });
    return;
  }
  const previous = history();
  const first = previous.length === 0;
  NodeAssert.ok(text.includes(first ? "COMBINED_BEGIN" : "COMBINED_DISCARD"));
  save([...previous, { id: turnId }]);
  if (first) await launchWorkers();
  const prefix = first ? "Combined" : "Discard";
  const itemId = first ? "retained" : "temporary";
  notify("item/agentMessage/delta", { itemId, delta: prefix });
  await NodeTimersPromises.setTimeout(180);
  notify("item/agentMessage/delta", { itemId, delta: " reply" });
  notify("item/completed", { item: { id: itemId, type: "agentMessage", text: prefix + " reply" } });
  const last = { totalTokens: 300, inputTokens: 240, cachedInputTokens: 50, outputTokens: 60 };
  notify("thread/tokenUsage/updated", { tokenUsage: { last, modelContextWindow: 8192 } });
  notify("turn/completed", { turn: { id: turnId, status: "completed" } });
}

for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
  const frame = JSON.parse(line);
  const { id, method, params } = frame;
  const reply = (result) => send({ id, result });
  if (!method && pending.has(id)) {
    pending.get(id)(frame);
    pending.delete(id);
  } else if (method === "thread/start" || method === "thread/resume") {
    threadId = params.threadId ?? crypto.randomUUID();
    reply({ thread: { id: threadId } });
  } else if (method === "turn/start") {
    turnId = crypto.randomUUID();
    reply({ turn: { id: turnId } });
    notify("turn/started", { turn: { id: turnId } });
    void start(params.input).catch((error) => {
      record({ error: String(error.stack).slice(0, 800) });
      process.exitCode = 1;
      notify("turn/completed", { turn: { id: turnId, status: "failed" } });
    });
  } else if (method === "turn/interrupt") {
    record({ interrupt: child, turnId });
    reply({});
    notify("turn/completed", { turn: { id: turnId, status: "interrupted" } });
  } else if (method === "thread/turns/list") {
    reply({ data: history().reverse().slice(0, params.limit), nextCursor: null });
  } else if (method === "thread/revert") {
    const all = history();
    NodeAssert.equal(all.length, 2);
    NodeAssert.equal(params.beforeTurnId, all.at(-1).id);
    record({ reverted: all.pop().id });
    save(all);
    reply({ thread: { id: threadId } });
  } else if (method && id !== undefined) reply({});
}
