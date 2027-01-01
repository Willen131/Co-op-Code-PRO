// External Codex app-server peer. Keep the first turn alive until Chromium has
// reloaded the queue, without blocking stdin or polling for a release signal.
import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const [, , home, ...args] = process.argv;
if (args.includes("--version")) {
  console.log("codex-cli 0.155.0");
  process.exit(0);
}

const wire = NodePath.join(home, "turns.jsonl");
const release = NodePath.join(home, "release");
const record = (entry) => NodeFS.appendFileSync(wire, JSON.stringify(entry) + "\n");
const send = (entry) => console.log(JSON.stringify(entry));
let threadId;
let watcher;

function start(id, params) {
  NodeAssert.equal(params.threadId, threadId);
  const second = NodeFS.existsSync(release);
  const turnId = second ? "answer-turn" : "question-turn";
  const notify = (method, fields) => send({ method, params: { threadId, turnId, ...fields } });
  const message = (key, text) =>
    notify("item/completed", { item: { type: "agentMessage", id: key, text } });
  const finish = () => {
    record({ completed: turnId });
    notify("turn/completed", { turn: { id: turnId, status: "completed" } });
  };

  record({ started: turnId, threadId, input: params.input });
  send({ id, result: { turn: { id: turnId } } });
  notify("turn/started", { turn: { id: turnId } });
  if (second) {
    message("received", "Palette instructions received.");
    finish();
    return;
  }

  watcher = NodeFS.watch(home, { persistent: false }, () => {
    if (!watcher || !NodeFS.existsSync(release)) return;
    watcher.close();
    watcher = undefined;
    message("finished", "Original turn finished.");
    finish();
  });
  const item = {
    type: "agentMessage",
    id: "palette",
    delivery: "async",
    text: "Choose a color\n- Azure\n- Coral\n\nProvide notes",
    questions: [
      { title: "Choose a color", options: ["Azure", "Coral"] },
      { title: "Provide notes", options: null },
    ],
  };
  notify("item/started", { item });
  notify("item/completed", { item });
  message("working", "Still preparing the palette.");
}

for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
  const { id, method, params } = JSON.parse(line);
  if (method === "thread/start" || method === "thread/resume") {
    threadId = params.threadId ?? "palette-thread";
    send({ id, result: { thread: { id: threadId } } });
  } else if (method === "turn/start") {
    start(id, params);
  } else if (!method || method === "turn/steer" || method === "turn/interrupt") {
    throw new Error("Expected the answer in a separate turn");
  } else if (id !== undefined) {
    send({ id, result: {} });
  }
}
