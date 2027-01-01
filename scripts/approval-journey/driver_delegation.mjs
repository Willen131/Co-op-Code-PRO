// A Codex app-server peer. Only the gateway decides which calls reach the ACP child.
import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const [, , home, ...args] = process.argv;
if (args.includes("--version")) {
  console.log("codex-cli 0.155.0");
  process.exit(0);
}

let threadId;
let turnId;
let callId = 100;
const send = (data) => console.log(JSON.stringify(data));
const notify = (method, params) => send({ method, params: { threadId, turnId, ...params } });
const record = (row) =>
  NodeFS.appendFileSync(NodePath.join(home, "delegation.jsonl"), JSON.stringify(row) + "\n");

function* inlineTiers(call) {
  for (const [key, model, options] of [
    ["thought", "gemini-4-neon", { thought_level: "high" }],
    ["effort", "gemini-4-neon", { effort: "high" }],
    ["lower", "gemini-4-carbon", { thought_level: "xhigh" }],
    ["current", "gemini-4-neon"],
    ["fallback", "claude-opus-5-5"],
    ["suffix", "gemini-4-neon-high"],
    ["claude", "claude-sonnet-5-5", { effort: "low" }],
    ["exact", "gemini-pro-orchestrator-neon"],
  ]) {
    const state = yield call(key, { model, options });
    record({ key, status: state.status, model: state.model });
    NodeAssert.equal(state.status, "completed", key);
    NodeAssert.equal(state.providerInstanceId, "ag-work");
    NodeAssert.equal(state.model, key === "suffix" ? "gemini-4-neon" : model);
  }
}

function* exercise(input) {
  if (!JSON.stringify(input).includes("BEGIN_AG_DELEGATION")) return;
  const catalog = yield { name: "orchestrator_capabilities", input: {} };
  const ag = catalog.providers.find((p) => p.providerInstanceId === "ag-work");
  NodeAssert.ok(ag?.canRunChildTask);
  NodeAssert.ok(!JSON.stringify(catalog).includes("SENSITIVE_FIXTURE"));
  NodeAssert.ok(!JSON.stringify(catalog).includes("hidden-omitted"));
  const call = (key, target, extra = {}, reject = false) => ({
    name: "delegate_task",
    reject,
    input: {
      mode: "wait",
      timeoutMs: 10000,
      isolation: "shared",
      task: "AG_TASK_" + key,
      clientRequestId: key,
      target: target.driverKind ? target : { providerInstanceId: "ag-work", ...target },
      ...extra,
    },
  });
  if (NodeFS.readFileSync(NodePath.join(home, "scenario"), "utf8") === "ag-tiers") {
    record({ catalog: ag.models });
    yield* inlineTiers(call);
    const refreshed = yield { name: "orchestrator_capabilities", input: {} };
    record({ catalog: refreshed.providers.find((p) => p.providerInstanceId === "ag-work").models });
    return;
  }
  NodeAssert.equal(ag.models.length, 13);
  const neon = ag.models.find((m) => m.id === "gemini-4-neon");
  NodeAssert.deepEqual(neon.options, [{ id: "thought_level", values: ["low", "high"] }]);
  record({
    provider: ag.providerInstanceId,
    models: ag.models.map((m) => m.id),
    options: neon.options,
  });
  const options = { thought_level: "high" };
  for (const [idx, target] of [
    { model: "gemini-4-neoo" },
    { model: "gemini-4-neoo", options },
  ].entries()) {
    const err = yield call("typo" + idx, target, {}, true);
    for (const needle of ["gemini-4-neon", "thought_level", "orchestrator_capabilities"])
      NodeAssert.ok(err.includes(needle));
    NodeAssert.ok(!err.includes("hidden-omitted"));
  }
  const bad = yield call(
    "badopt",
    { model: "Gemini 4 Neon", options: { thought_level: "unsupported" } },
    {},
    true,
  );
  NodeAssert.ok(bad.includes("thought_level"));
  const ambiguous = yield call("ambiguous", { model: "ag.xl" }, {}, true);
  for (const token of ["Ambiguous", "ag-xl", "AG_XL"]) NodeAssert.ok(ambiguous.includes(token));
  const conflict = yield call(
    "ro-denied",
    {},
    { presetId: "Local Audit", runtimeMode: "full-access" },
    true,
  );
  NodeAssert.ok(
    conflict.includes("audit-1") &&
      conflict.includes("full-access") &&
      !conflict.includes("SENSITIVE_FIXTURE"),
  );
  for (const [key, target, extra] of [
    ["alias", { model: "gemini4Neon", options }, {}],
    ["label", { model: "Gemini 4 Neon" }, {}],
    ["default", { driverKind: "antigravity" }, {}],
    ["sentinel", { model: "antigravity-default" }, {}],
    ["readonly", {}, { presetId: "Local Audit" }],
  ]) {
    const state = yield call(key, target, extra);
    NodeAssert.equal(state.status, "completed");
    NodeAssert.equal(state.providerInstanceId, "ag-work");
    NodeAssert.equal(state.model, key === "sentinel" ? "antigravity-default" : "gemini-4-neon");
  }
}

let steps;
let pending;
function advance(result) {
  const step = steps.next(result);
  if (step.done) {
    pending = undefined;
    notify("item/completed", { item: { id: "m1", type: "agentMessage", text: "Done." } });
    notify("turn/completed", { turn: { id: turnId, status: "completed" } });
    return;
  }
  pending = step.value;
  const id = ++callId;
  send({
    id,
    method: "item/tool/call",
    params: { threadId, turnId, callId: "ag-" + id, tool: pending.name, arguments: pending.input },
  });
}

for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
  const { id, method, params, result } = JSON.parse(line);
  if (!method && pending && id === callId) {
    record({ tool: pending.name, test: pending.input.clientRequestId, success: result.success });
    NodeAssert.equal(
      result.success,
      !pending.reject,
      pending.input.clientRequestId ?? pending.name,
    );
    const text = result.contentItems[0].text;
    advance(result.success ? JSON.parse(text) : text);
  } else if (method === "thread/start" || method === "thread/resume") {
    threadId = params.threadId ?? crypto.randomUUID();
    send({ id, result: { thread: { id: threadId } } });
  } else if (method === "turn/start") {
    turnId = crypto.randomUUID();
    send({ id, result: { turn: { id: turnId } } });
    notify("turn/started", { turn: { id: turnId } });
    steps = exercise(params.input);
    advance();
  } else if (method && id !== undefined) send({ id, result: {} });
}
