import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";
const home = process.argv[2];
const sessionId = "agy-" + process.pid;
const gate = NodePath.join(home, "batch");
function log(event) {
  NodeFS.appendFileSync(
    NodePath.join(home, "acp.jsonl"),
    JSON.stringify({ sessionId, ...event }) + "\n",
  );
}
function send(frame) {
  log({ sent: frame });
  console.log(JSON.stringify({ jsonrpc: "2.0", ...frame }));
}
for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
  const { id, method, params } = JSON.parse(line);
  log({ method, id });
  const reply = (result) => send({ id, result });
  if (method === "initialize") reply({ protocolVersion: 1, agentCapabilities: {} });
  else if (method === "session/new") reply({ sessionId });
  else if (method === "session/prompt") {
    const worker = /WORKER_(\d+)/.exec(JSON.stringify(params.prompt))?.[1];
    log({ worker });
    const watcher = NodeFS.watch(home, () => release());
    function release() {
      if (!NodeFS.existsSync(gate)) return;
      watcher.close();
      const limited = NodePath.join(home, "limited");
      if (
        worker === "1" &&
        NodeFS.readFileSync(NodePath.join(home, "scenario"), "utf8") === "G" &&
        !NodeFS.existsSync(limited)
      ) {
        NodeFS.writeFileSync(limited, "429");
        send({ id, error: { code: -32000, message: "429 rate_limit retry_after=6" } });
        return;
      }
      send({
        method: "session/update",
        params: {
          sessionId,
          update: {
            sessionUpdate: "agent_message_chunk",
            content: { type: "text", text: "Worker " + worker + " done." },
          },
        },
      });
      reply({ stopReason: "end_turn" });
    }
    release();
  } else if (id !== undefined) reply({});
}
