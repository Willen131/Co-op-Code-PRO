// The PTY owns both the fixture and its ephemeral port. No browser automation socket.
import * as NodeHttp from "node:http";
import * as NodeReadline from "node:readline";
import * as NodeCrypto from "node:crypto";

const key = NodeCrypto.randomUUID();
const route = "/panels";
const page = `<!doctype html><meta charset="utf-8"><title>Panels</title>
<style>#primary {position:absolute;left:60px;top:70px;width:200px;height:100px}</style>
<button id="primary" data-component="ActionButton" data-source="src/Panel.tsx:12:5"
        data-token="attribute-secret">Pick this button</button>
<script>
const observer = new MutationObserver(() => {
  const root = document.querySelector("[data-coop-picker-root]");
  if (!root) return;
  observer.disconnect();
  fetch("/mounted/${key}", {method:"POST"});
});
observer.observe(document.documentElement, {subtree:true, childList:true});
</script>`;
const input = NodeReadline.createInterface({ input: process.stdin, terminal: false });
const state = (value) => process.stdout.write("\x1b]7501;id=panels:state=" + value + "\x07");
const server = NodeHttp.createServer((request, response) => {
  if (request.method === "GET" && request.url.split("?")[0] === route) {
    response.writeHead(200, {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "no-store",
    });
    response.end(page);
  } else if (request.method === "POST" && request.url === "/mounted/" + key) {
    console.log("PANELS_PICKER_MOUNTED");
    response.writeHead(204).end();
  } else {
    response.writeHead(404).end();
  }
});
server.listen(0, "127.0.0.1", () => {
  state("working");
  console.log("PANELS_SERVER=" + server.address().port + "," + process.pid + ".");
});
input.on("line", (line) => {
  if (line === "block") {
    state("blocked:kind=permission");
    console.log("PANELS_APPROVAL");
  }
  if (line === "finish") {
    state("done");
    console.log("PANELS_COMPLETE");
    input.close();
  }
});
input.on("close", () => {
  server.close();
  server.closeAllConnections();
});
