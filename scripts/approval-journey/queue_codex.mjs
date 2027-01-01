// Exercise the real delegation and parent wake paths, without writing to the database.
import * as NodeReadline from "node:readline";

if (process.argv.includes("--version")) {
  console.log("codex-cli 0.155.0");
  process.exit(0);
}

let threadId;
const turnId = "queue-turn-" + process.pid;
const send = (value) => console.log(JSON.stringify(value));
const notify = (method, params, id) =>
  send({ method, id, params: { threadId, turnId, ...params } });
const message = (id, text) =>
  notify("item/completed", { item: { id, type: "agentMessage", text } });
const end = (status) => notify("turn/completed", { turn: { id: turnId, status } });

function delegate(id, task) {
  notify(
    "item/tool/call",
    {
      callId: "call-" + id,
      tool: "delegate_task",
      arguments: {
        clientRequestId: task,
        title: task,
        task,
        mode: "async",
        target: { providerInstanceId: "codex", model: "gpt-6-astra" },
        isolation: "shared",
        runtimeMode: "approval-required",
      },
    },
    id,
  );
}

function start(input) {
  notify("turn/started", { turn: { id: turnId } });
  if (input.includes("queue-child-question")) {
    notify(
      "item/tool/requestUserInput",
      {
        questions: [
          {
            id: "choice",
            header: "Child decision",
            question: "Private child question",
            options: [
              { label: "Yes", description: "Proceed" },
              { label: "No", description: "Stop" },
            ],
          },
        ],
      },
      80,
    );
  } else if (input.includes("queue-child-complete")) {
    message("child", "Queue child finished.");
    end("completed");
  } else if (input.includes("queue-parent-start")) {
    // Distinct IDs produce distinct durable items, moving the parent prompt out of the window.
    for (let i = 0; i < 96; i++) message("history-" + i, "History item " + i);
    delegate(100, "queue-child-complete");
  } else {
    throw new Error("Unexpected turn promotion");
  }
}

for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
  const { id, method, params, result } = JSON.parse(line);
  if (method === "thread/start" || method === "thread/resume") {
    threadId = params.threadId ?? "queue-thread-" + process.pid;
    send({ id, result: { thread: { id: threadId } } });
  } else if (method === "turn/start") {
    send({ id, result: { turn: { id: turnId } } });
    start(JSON.stringify(params.input));
  } else if (method === "turn/interrupt") {
    send({ id, result: {} });
    end("interrupted");
  } else if (!method && (id === 100 || id === 101)) {
    if (!result?.success) throw new Error("Child dispatch failed");
    if (id === 100) delegate(101, "queue-child-question");
    // Do not call task_wait or settle the parent. Both automatic messages must stay queued.
  } else if (method && id !== undefined) {
    send({ id, result: {} });
  }
}
