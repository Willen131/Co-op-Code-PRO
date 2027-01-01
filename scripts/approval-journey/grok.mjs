import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const home = process.argv[2];
const sessionId = "journey-grok";
const log = (record) =>
  NodeFS.appendFileSync(NodePath.join(home, "grok.jsonl"), JSON.stringify(record) + "\n");
const send = (frame) => {
  log({ sent: frame });
  console.log(JSON.stringify({ jsonrpc: "2.0", ...frame }));
};
function update(update) {
  send({ method: "session/update", params: { sessionId, update } });
}
// The ACP provider owns the lifetime of a session grant. Only the explicitly
// selected session option can authorize the same read without another request.
const approvals = new Set();
function read(id) {
  const call = { toolCallId: id, kind: "read", title: "Read journey note" };
  if (!approvals.has(call.title)) {
    send({
      id: 83,
      method: "session/request_permission",
      params: {
        sessionId,
        toolCall: call,
        options: [
          { kind: "allow_once", optionId: "once", name: "Allow once" },
          { kind: "allow_session", optionId: "session", name: "Allow this session" },
          { kind: "reject_once", optionId: "no", name: "Decline" },
        ],
      },
    });
    return;
  }
  update({ sessionUpdate: "tool_call", ...call, status: "completed" });
}
let promptId;
for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
  const { id, method, result, error, params } = JSON.parse(line);
  log({
    received: { id, method, result, error, mode: params?.modeId, session: params?.sessionId },
  });
  if (method === "initialize")
    send({ id, result: { protocolVersion: 1, agentCapabilities: { loadSession: true } } });
  else if (method === "session/new" || method === "session/load")
    send({
      id,
      result: {
        sessionId,
        modes: {
          currentModeId: "default",
          availableModes: [
            { id: "plan", name: "Plan" },
            { id: "default", name: "Approval required" },
          ],
        },
      },
    });
  else if (method === "session/prompt") {
    promptId = id;
    if (JSON.stringify(params.prompt).includes("IMPLEMENT")) {
      read("first");
      continue;
    }
    update({
      sessionUpdate: "plan",
      entries: [{ content: "Choose design", status: "in_progress", priority: "high" }],
    });
    send({
      id: 81,
      method: "x.ai/ask_user_question",
      params: {
        sessionId,
        questions: [
          { question: "Design color?", options: [{ label: "Cobalt" }, { label: "Orange" }] },
        ],
      },
    });
  } else if (id === 81) {
    send({
      id: 82,
      method: "x.ai/exit_plan_mode",
      params: { sessionId, planContent: "Approve the design" },
    });
  } else if (id === 82 && result?.outcome === "approved") {
    update({
      sessionUpdate: "plan",
      entries: [{ content: "Choose design", status: "completed", priority: "high" }],
    });
    update({
      sessionUpdate: "agent_message_chunk",
      content: { type: "text", text: "Plan approved." },
    });
    send({ id: promptId, result: { stopReason: "end_turn" } });
  } else if (id === 83 && result?.outcome?.optionId === "session") {
    approvals.add("Read journey note");
    read("first");
    read("second");
    update({
      sessionUpdate: "agent_message_chunk",
      content: { type: "text", text: "Repeated read completed." },
    });
    send({ id: promptId, result: { stopReason: "end_turn" } });
  } else if (method && id !== undefined) send({ id, result: {} });
}
