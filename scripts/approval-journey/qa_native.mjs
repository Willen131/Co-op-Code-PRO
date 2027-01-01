// External CLI peers. Record only the synthetic answers, never initialization or MCP headers.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const home = process.argv[2];
const driver = process.env.JOURNEY_DRIVER;
const options = [
  { id: "x", label: "First" },
  { id: "y", label: "Second" },
  { id: "z", label: "Third" },
];
const send = (frame) => console.log(JSON.stringify(frame));
const record = (answer) =>
  NodeFS.appendFileSync(NodePath.join(home, driver + ".jsonl"), JSON.stringify(answer) + "\n");

function cursor() {
  const session_id = "qa-cursor";
  const text = NodeFS.readFileSync(0, "utf8");
  const resume = process.argv.includes("--resume");
  record({ resume, answer: text.includes("Pick now\ny, x, custom") });
  send({ type: "system", subtype: "init", session_id });
  if (!resume) {
    const questions = [{ id: "q", prompt: "Pick now", allowMultiple: true, options }];
    const call = {
      type: "tool_call",
      subtype: "started",
      session_id,
      call_id: "ask",
      tool_call: { askQuestionToolCall: { args: { questions } } },
    };
    send(call);
    send(call);
    send({ ...call, subtype: "completed" });
  }
  send({ type: "result", subtype: "success", is_error: false, result: "done", session_id });
}

async function pi() {
  const requests = [
    {
      method: "select",
      title: "Pick now",
      options: [
        { label: "First", value: "x" },
        { label: "Second", value: "y" },
      ],
    },
    { method: "input", title: "Input" },
    { method: "editor", title: "Edit", prefill: "Draft" },
    { method: "editor", title: "Cancel" },
  ];
  let stage = 0;
  const ask = () => send({ type: "extension_ui_request", id: "ext-" + stage, ...requests[stage] });
  for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
    const frame = JSON.parse(line);
    const { type, id } = frame;
    if (type === "get_state") {
      const data = { sessionFile: NodePath.join(home, "pi-session.jsonl"), isStreaming: false };
      send({ id, type: "response", success: true, command: type, data });
    } else if (type === "prompt") {
      send({ id, type: "response", success: true, command: type, data: {} });
      ask();
    } else if (type === "extension_ui_response") {
      record(frame);
      stage += 1;
      if (stage < requests.length) {
        ask();
        continue;
      }
      send({
        type: "message_update",
        assistantMessageEvent: { type: "text_delta", delta: "pi done" },
      });
      send({ type: "message_end", message: { role: "assistant", stopReason: "stop" } });
      send({ type: "agent_settled", aborted: false, error: null });
      return;
    }
  }
}

async function muse() {
  let sessionId;
  let turnId;
  const notify = (method, payload = {}) =>
    send({ method, params: { sessionId, turnId, ...payload } });
  for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
    const { id, method, params } = JSON.parse(line);
    const result = (body) => send({ id, result: body });
    if (method === "initialize") {
      result({ schema: { version: 1, fingerprint: "fixture" }, grantedCapabilities: [] });
    } else if (method === "session/start") {
      sessionId = params.sessionId;
      result({ session: { sessionId } });
    } else if (method === "turn/start") {
      turnId = params.commandId;
      result({ turnId });
      notify("turn/started");
      const bounds = {
        selection: { mode: "multiple", minSelections: 2, maxSelections: 2 },
        options: options.map(({ id, label }) => ({ label, value: id })),
      };
      notify("userInput/requested", {
        userInputId: "m-1",
        questions: [
          { id: "many", question: "Many", ...bounds },
          { questionId: "free", question: "Custom", ...bounds },
        ],
      });
    } else if (method === "userInput/answer" || method === "userInput/cancel") {
      record({ method, answers: params.answers });
      result({});
      notify("userInput/settled", { userInputId: "m-1" });
      notify("item/updated", {
        item: {
          itemId: "m1",
          turnId,
          kind: "agentMessage",
          revision: 1,
          status: "completed",
          text: "done",
        },
      });
      notify("turn/completed", { terminal: "completed" });
      return;
    }
  }
}

if (driver === "cursor") cursor();
else if (driver === "pi") await pi();
else if (driver === "muse") await muse();
else throw new Error("Unknown question peer");
