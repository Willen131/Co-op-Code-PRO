import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const [, , home, ...args] = process.argv;
const scenario = NodeFS.readFileSync(NodePath.join(home, "scenario"), "utf8");
const batch = ["C", "F", "G"].includes(scenario);
const soak = scenario === "delete-soak";
let familyId;
const deletion = ["H", "H-child", "H-direct", "H-batch", "H-keep"].includes(scenario);
const log = (record) =>
  NodeFS.appendFileSync(NodePath.join(home, "wire.jsonl"), JSON.stringify(record) + "\n");
log({ args });
if (args.includes("--version")) {
  console.log("codex-cli 0.155.0");
  process.exit(0);
}
let threadId = "local-thread";
let child;
const tasks = [];
const gate = NodePath.join(home, "batch");
function delegate(i, offset = 100) {
  const target =
    i % 2 === 0
      ? { providerInstanceId: "codex", model: "gpt-6-astra" }
      : { providerInstanceId: "antigravity", model: "gemini-3-pro" };
  tool(offset + i, "delegate_task", {
    mode: "async",
    title: "Journey child " + i,
    task: "WORKER_" + i + (soak ? " " + familyId : ""),
    clientRequestId: "child-" + i + (offset === 400 ? "-retry" : ""),
    target,
    isolation: "shared",
    runtimeMode: "approval-required",
    ...(scenario === "C" ? { approvalDelegation: "parent" } : {}),
  });
}
const turnId = "turn-" + process.pid;
const interrupted = NodePath.join(home, "interrupted");
function tool(id, name, input) {
  send({
    id,
    method: "item/tool/call",
    params: { threadId, turnId, callId: "tool-" + id, tool: name, arguments: input },
  });
}
function plan(id) {
  const steps = [
    { id: "start", title: "Started journey", status: "completed" },
    { id: "work", title: "Collect decisions", status: id === 80 ? "in_progress" : "completed" },
    {
      id: "end",
      title: "Finish journey",
      status: id === 80 ? "pending" : id === 81 ? "in_progress" : "completed",
    },
  ];
  tool(
    id,
    "task_plan",
    id === 80 ? { steps } : { mode: "merge", steps: steps.slice(id === 81 ? 1 : 2) },
  );
}
function send(data) {
  log({ sent: data });
  console.log(JSON.stringify(data));
}
function notify(method, params) {
  send({ method, params: { threadId, turnId, ...params } });
}
function done(status = "completed") {
  notify("turn/completed", { turn: { id: turnId, status } });
}
function message(id, text) {
  notify("item/completed", { item: { id, type: "agentMessage", text } });
}

// Advance only after the real WS consumer has verified the previous batch.
async function commandOutput() {
  const item = { id: "stdout", type: "commandExecution", command: "echo journey" };
  const delta = (text) =>
    notify("item/commandExecution/outputDelta", { itemId: item.id, delta: text });
  const waitFor = (name) =>
    new Promise((resolve, reject) => {
      const file = NodePath.join(home, name);
      const check = () => {
        if (!NodeFS.existsSync(file)) return;
        watcher.close();
        clearTimeout(timer);
        resolve();
      };
      const watcher = NodeFS.watch(home, check);
      const timer = setTimeout(() => {
        watcher.close();
        reject(new Error("No acknowledgement for " + name));
      }, 30000);
      check();
    });
  notify("item/started", { item: { ...item, status: "inProgress" } });
  await waitFor("append");
  for (let n = 0; n < 128; n++) delta("line-" + n + "\n");
  await waitFor("overflow");
  delta("z".repeat(16385));
  await waitFor("finish");
  notify("item/completed", { item: { ...item, status: "completed", exitCode: 0 } });
  done();
}
for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
  const received = JSON.parse(line);
  if (received.method?.startsWith("turn/") || !received.method) log({ pid: process.pid, received });
  const { method, id, params } = received;
  const reply = (result) => send({ id, result });
  if (method === "thread/start" || method === "thread/resume") {
    if (batch || deletion || soak) threadId = params.threadId ?? "batch-" + process.pid;
    reply({ thread: { id: threadId } });
  } else if (method === "turn/start") {
    reply({ turn: { id: turnId } });
    notify("turn/started", { turn: { id: turnId } });
    if (scenario === "command-output") {
      await commandOutput();
    } else if (soak) {
      const text = JSON.stringify(params.input);
      familyId = /FAMILY_\d+/.exec(text)?.[0];
      child = /WORKER_(\d+)/.exec(text)?.[1];
      if (!familyId) throw new Error("Missing family ID");
      NodeFS.writeFileSync(
        NodePath.join(home, familyId + "-" + (child ?? "parent")),
        String(process.pid),
      );
      message("stream", "Waiting for the decision");
      if (child === undefined) {
        delegate(0);
      } else if (child === "0") {
        ask();
      } else {
        send({
          id: 78,
          method: "item/commandExecution/requestApproval",
          params: {
            threadId,
            turnId,
            itemId: "review",
            command: "echo journey",
            reason: "Review",
            cwd: params.cwd,
          },
        });
      }
    } else if (deletion) {
      const text = JSON.stringify(params.input);
      child = /WORKER_(\d+)/.exec(text)?.[1];
      if (child !== undefined) {
        message("child", "Worker " + child + " done.");
        done();
      } else if (text.includes("BEGIN")) {
        delegate(0);
      } else {
        message("wake", "Child completion acknowledged.");
        done();
      }
    } else if (batch) {
      const text = JSON.stringify(params.input);
      child = /WORKER_(\d+)/.exec(text)?.[1];
      if (child !== undefined) {
        const watcher = NodeFS.watch(home, () => release());
        function release() {
          if (!NodeFS.existsSync(gate)) return;
          watcher.close();
          if (child === "0") ask();
          else if (child === "2" || (child === "4" && scenario === "C"))
            send({
              id: child === "4" ? 74 : 78,
              method: "item/commandExecution/requestApproval",
              params: {
                threadId,
                turnId,
                itemId: "review",
                command: child === "4" ? "git status" : "echo journey",
                reason: "Journey child review",
                cwd: params.cwd,
              },
            });
          else {
            message("child", "Worker " + child + " done.");
            done();
          }
        }
        release();
      } else if (scenario === "G" && text.includes("NEXT")) {
        plan(81);
      } else if (text.includes("BEGIN")) {
        plan(80);
      } else {
        message("wake", "Child completion acknowledged.");
        done();
      }
    } else if (scenario === "E" && JSON.stringify(params.input).includes("NEXT")) {
      plan(81);
    } else if (JSON.stringify(params.input).includes("NEXT")) {
      message("next", "The next turn completed.");
      done();
    } else if (scenario === "E") {
      NodeFS.writeFileSync(interrupted, turnId);
      plan(80);
    } else {
      ask();
    }
  } else if (method === "turn/steer") {
    reply({ turnId });
    message("steered", "Steer received.");
    done();
  } else if (method === "turn/interrupt") {
    reply({});
    done("interrupted");
  } else if (soak && (id === 100 || id === 102)) {
    if (!received.result.success) throw new Error("Delegation refused");
    if (id === 100) delegate(2);
    else ask();
  } else if (deletion && (id === 100 || id === 102)) {
    const task = JSON.parse(received.result.contentItems[0].text);
    tool(id + 100, "task_wait", { taskId: task.taskId, timeoutMs: 30000 });
  } else if (deletion && id === 200) {
    delegate(2);
  } else if (deletion && id === 202) {
    ask();
  } else if (deletion && id === 77) {
    message("ready", "Ready to delete.");
    done();
  } else if ((id === 77 || id === 78 || id === 74) && child !== undefined) {
    message("child", "Worker " + child + " done.");
    done();
  } else if (id === 77) {
    message("resume", "Provider continued.");
  } else if (id === 80) {
    if (batch) {
      for (let i = 0; i < 12; i++) delegate(i);
    } else ask();
  } else if (id >= 100 && id < 112) {
    if (received.result.success) tasks.push(JSON.parse(received.result.contentItems[0].text));
    if (id === 111) {
      if (scenario === "G") message("queued", "Dispatch queued.");
      else NodeFS.writeFileSync(gate, "ready");
      tool(200, "task_wait", { taskId: tasks[0]?.taskId, timeoutMs: 30000 });
    }
  } else if ((id >= 200 && id < 212) || id === 402) {
    const next = id - 199;
    if (next < tasks.length)
      tool(id + 1, "task_wait", { taskId: tasks[next].taskId, timeoutMs: 30000 });
    else if (id === 211 && scenario === "G") {
      delegate(1, 400);
    } else if (scenario === "C") {
      tool(230, "coop_tool_call", { name: "coop_child_approval", args: { action: "list" } });
    } else waitForUser();
  } else if (id === 230) {
    const review = JSON.parse(received.result.contentItems[0].text);
    const target = review.pending.find((entry) => entry.threadId === tasks[4].childThreadId);
    tool(231, "coop_tool_call", {
      name: "coop_child_approval",
      args: { action: "approve", threadId: target.threadId, requestId: target.requestId },
    });
  } else if (id === 231) {
    tool(224, "task_wait", { taskId: tasks[4].taskId, timeoutMs: 30000 });
  } else if (id === 224) {
    waitForUser();
  } else if (id === 401) {
    tool(402, "task_wait", {
      taskId: JSON.parse(received.result.contentItems[0].text).taskId,
      timeoutMs: 30000,
    });
  } else if (id === 220) {
    tool(222, "task_wait", { taskId: tasks[2].taskId, timeoutMs: 30000 });
  } else if (id === 222) {
    if (scenario === "G") {
      NodeFS.writeFileSync(interrupted, turnId);
      ask(79);
    } else plan(81);
  } else if (id === 81) {
    if (scenario === "F" || scenario === "C") {
      plan(82);
      continue;
    }
    send({
      id: 88,
      method: "item/tool/requestUserInput",
      params: {
        threadId,
        turnId: NodeFS.readFileSync(interrupted, "utf8"),
        questions: [{ id: "old", header: "Late", question: "Stale prompt", options: [] }],
      },
    });
  } else if (id === 88) {
    const watcher = NodeFS.watch(home, () => {
      if (!NodeFS.existsSync(NodePath.join(home, "resumed"))) return;
      watcher.close();
      plan(82);
    });
    message("resume", "Old request rejected.");
  } else if (id === 82) {
    message("next", "The next turn completed.");
    done();
  } else if (id !== undefined) reply({});
}

function waitForUser() {
  const watcher = NodeFS.watch(home, () => {
    if (!NodeFS.existsSync(NodePath.join(home, "answered"))) return;
    watcher.close();
    tool(220, "task_wait", { taskId: tasks[0].taskId, timeoutMs: 30000 });
  });
  message("batch", "Delegation batch sent.");
}

function ask(requestId = 77) {
  send({
    id: requestId,
    method: "item/tool/requestUserInput",
    params: {
      threadId,
      turnId,
      questions: [
        {
          id: "alpha",
          header: "Selection",
          question: "Pick a color",
          options: [
            { label: "Cobalt", description: "Primary" },
            ...(["B", "B-esc"].includes(scenario)
              ? [
                  { label: "其他（自己输入）", description: "" },
                  { label: "Other (type your own)", description: "" },
                ]
              : []),
            { label: "Orange", description: "Secondary" },
          ],
        },
        {
          id: "beta",
          header: "Detail",
          question: "Enter a note",
          options: [{ label: "Standard", description: "Default" }],
        },
      ],
    },
  });
}
