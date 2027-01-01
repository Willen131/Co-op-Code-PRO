// ACP v1 fixture. This agent only accepts complete wire IDs and has no reasoning controls.
import * as NodeAssert from "node:assert/strict";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const home = process.argv[2];
const sessionId = crypto.randomUUID();
const availableModels = JSON.parse(
  NodeFS.readFileSync(new URL("./agy-models.json", import.meta.url), "utf8"),
);
const modes = { availableModes: [{ id: "ask" }, { id: "plan" }] };
const models = { currentModelId: "gemini-4-neon-medium", availableModels };
const send = (frame) => console.log(JSON.stringify({ jsonrpc: "2.0", ...frame }));
const record = (entry) =>
  NodeFS.appendFileSync(
    NodePath.join(home, "tiered.jsonl"),
    JSON.stringify({ sessionId, ...entry }) + "\n",
  );

for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
  const { id, method, params } = JSON.parse(line);
  const reply = (result) => send({ id, result });
  if (method === "initialize") {
    reply({ protocolVersion: 1, agentCapabilities: {} });
  } else if (method === "session/new") {
    record({ method, model: models.currentModelId });
    reply({ sessionId, models, modes });
  } else if (method === "session/set_model") {
    NodeAssert.equal(params.sessionId, sessionId);
    NodeAssert.ok(availableModels.some((model) => model.modelId === params.modelId));
    models.currentModelId = params.modelId;
    record({ method, model: models.currentModelId });
    reply({ models });
  } else if (method === "session/set_mode") {
    NodeAssert.equal(params.sessionId, sessionId);
    record({ method, mode: params.modeId });
    reply({ models, modeId: params.modeId });
  } else if (method === "session/prompt") {
    NodeAssert.equal(params.sessionId, sessionId);
    const task = /AG_TASK_([a-z]+)/.exec(JSON.stringify(params.prompt))?.[1];
    record({ method, task, model: models.currentModelId });
    send({
      method: "session/update",
      params: {
        sessionId,
        update: {
          sessionUpdate: "agent_message_chunk",
          content: { type: "text", text: "Selected " + models.currentModelId },
        },
      },
    });
    reply({ stopReason: "end_turn" });
  } else if (id !== undefined) {
    record({ method, config: params?.configId });
    send({ id, error: { code: -32601, message: "Unsupported ACP method" } });
  }
}
