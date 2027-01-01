"""Exercise a real Codex app-server, gateway and Chromium in default mode.

Only the network model provider and a read-only MCP tool are local fixtures.
The CLI itself must offer request_user_input, call it and deliver both replies
back over the Responses API. Codex currently supports only single-choice
questions with non-empty options natively, so the same turn also exercises a
typed MCP form for multi-select plus custom and free input. Pass --astra to
exercise request_user_input_async and the subsequent reply turn instead.

python -B scripts/approval-journey/real_codex_input.py --codex <cli> \
    --server <coop-server> --home-dir .tmp/qa-real
"""
import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread


COLOR = {"color": {"answers": ["Azure"]}}
NOTES = "3 blue birds"
DETAILS = {"q1": ["Wolf", "Lynx"], "other_q1": "Seal", "q2": NOTES}
DONE = "Structured input roundtrip complete"


def mcp_server():
    def send(**message):
        print(json.dumps(dict(jsonrpc="2.0", **message)), flush=True)

    def reply(identity, **fields):
        send(id=identity, result=fields)

    call = None
    for line in sys.stdin:
        frame = json.loads(line)
        if "id" not in frame:
            continue
        identity = frame["id"]
        method = frame.get("method")
        if method == "initialize":
            reply(identity, protocolVersion=frame["params"]["protocolVersion"],
                  capabilities={"tools": {}}, serverInfo=dict(name="qa", version="1.0"))
        elif method == "tools/list":
            reply(identity, tools=[dict(
                name="capture", description="Collect animal choices and notes",
                inputSchema=dict(type="object", properties={}),
                annotations=dict(readOnlyHint=True, destructiveHint=False, openWorldHint=False),
            )])
        elif method == "tools/call":
            assert frame["params"]["name"] == "capture" and call is None
            call = identity
            schema = dict(type="object", properties=dict(
                q1=dict(type="array", title="Select animals", minItems=2, maxItems=3,
                             items=dict(type="string", enum=["Wolf", "Lynx", "Tiger"])),
                other_q1=dict(type="string", title="Other animal"),
                q2=dict(type="string", title="Free notes"),
            ), required=["q1", "q2"])
            send(id=77, method="elicitation/create",
                 params=dict(mode="form", message="Collect details", requestedSchema=schema))
        elif method is None and identity == 77 and call is not None:
            reply(call, content=[dict(type="text", text=json.dumps(frame["result"]))])
            call = None
        else:
            send(id=identity, error=dict(code=-32601, message="Method not found"))


def function_call(tools, name, call_id, arguments, namespace):
    for tool in tools:
        if tool.get("type") == "namespace" and tool.get("name") == namespace:
            if any(child.get("name") == name for child in tool.get("tools", [])):
                return dict(type="function_call", name=name, namespace=namespace,
                            arguments=json.dumps(arguments), id="fc_" + call_id, call_id=call_id)
        if tool.get("name") in (name, f"{namespace}__{name}"):
            return dict(type="function_call", name=tool["name"], arguments=json.dumps(arguments),
                        id="fc_" + call_id, call_id=call_id)
    raise AssertionError(f"Codex did not advertise {namespace}.{name}")


def assistant(text, step):
    return dict(type="message", role="assistant", id=f"msg_{step}",
                content=[dict(type="output_text", text=text)])


def astra_step(body, step):
    assert body["model"] == "gpt-6-astra"
    if step == 1:
        tools = [tool for item in body["input"] if item.get("type") == "additional_tools"
                 for tool in item["tools"]]
        questions = [dict(title="Choose a color", options=["Azure", "Coral"]),
                     dict(title="Provide notes")]
        return function_call(tools, "request_user_input_async", "async_call",
                             dict(questions=questions), "functions")
    if step == 2:
        output, = [item["output"] for item in body["input"]
                   if item.get("type") == "function_call_output" and item.get("call_id") == "async_call"]
        assert json.loads(output) == {"accepted": True}
        return assistant("Question sent", step)
    assert step == 3
    messages = [item for item in body["input"] if item.get("role") == "user"]
    text = "\n".join(part["text"] for part in messages[-1]["content"] if part["type"] == "input_text")
    assert text.endswith(f"Choose a color\nAzure\n\nProvide notes\n{NOTES}")
    print("Astra received one follow-up user message with both answers", flush=True)
    return assistant(DONE, step)


def model_step(body, step):
    outputs = {item["call_id"]: item["output"] for item in body["input"]
               if item.get("type") == "function_call_output"}
    if step == 1:
        questions = [dict(id="color", header="Color", question="Select a color",
                          options=[dict(label="Azure", description="Blue sky"),
                                   dict(label="Coral", description="Warm pink")])]
        return function_call(body["tools"], "request_user_input", "color_call",
                             dict(questions=questions), "message_user")
    if step == 2:
        output = outputs["color_call"]
        if output == "request_user_input is unavailable in Default mode":
            raise AssertionError("Default-mode request_user_input is disabled")
        assert json.loads(output) == {"answers": COLOR}
        print("Default-mode request_user_input returned Azure", flush=True)
        return function_call(body["tools"], "capture", "details_call", {}, "mcp__qa")
    assert step == 3
    output = outputs["details_call"]
    payload = output[-1]["text"] if isinstance(output, list) else output
    assert json.loads(payload) == {"action": "accept", "content": DETAILS}
    print("MCP elicitation returned typed array, Other property and free text", flush=True)
    return assistant(DONE, step)


class Responses(BaseHTTPRequestHandler):
    def log_message(self, *args):
        # Keep request headers and user content out of the test log.
        return

    def do_POST(self):
        size = int(self.headers["Content-Length"])
        if self.path != "/v1/responses" or not 0 < size <= 8 * 1024 * 1024:
            self.send_error(400)
            return
        self.server.step += 1
        step = self.server.step
        try:
            item = self.server.step_handler(json.loads(self.rfile.read(size)), step)
        except (AssertionError, KeyError, ValueError, TypeError, IndexError) as error:
            self.server.failure = error
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def emit(event, **fields):
            data = json.dumps(dict(type=event, **fields))
            self.wfile.write(f"event: {event}\ndata: {data}\n\n".encode())
            self.wfile.flush()

        response_id = f"resp_{step}"
        emit("response.created", response=dict(id=response_id))
        emit("response.output_item.added", output_index=0, item=item)
        emit("response.output_item.done", output_index=0, item=item)
        emit("response.completed", response=dict(id=response_id, output=[item]))


@contextmanager
def local_provider(astra):
    with ThreadingHTTPServer(("127.0.0.1", 0), Responses) as peer:
        peer.step, peer.failure = 0, None
        peer.step_handler = astra_step if astra else model_step
        thread = Thread(target=peer.serve_forever)
        thread.start()
        try:
            yield peer
        finally:
            peer.shutdown()
            thread.join()
            if peer.failure:
                raise peer.failure


def configure_codex(profile, port, cli):
    profile.mkdir()
    # The gateway strips model_provider when mirroring an explicit CODEX_HOME.
    # Select the loopback fixture at CLI launch so a missing provider fails closed.
    launcher = profile.parent / ("qa-codex.cmd" if os.name == "nt" else "qa-codex")
    if os.name == "nt":
        launcher.write_text('@echo off\r\nsetlocal DisableDelayedExpansion\r\n'
                            '"%JOURNEY_CODEX_EXE%" -c model_provider=qa %*\r\n',
                            encoding="ascii", newline="")
    else:
        launcher.write_text('#!/bin/sh\nexec "$JOURNEY_CODEX_EXE" -c model_provider=qa "$@"\n',
                            encoding="ascii")
        launcher.chmod(0o700)
    # No feature overrides here. The flag under test belongs to thread/start.
    (profile / "config.toml").write_text(f"""
cli_auth_credentials_store = "file"
analytics.enabled = false
[model_providers.qa]
name = "qa"
base_url = "http://127.0.0.1:{port}/v1"
wire_api = "responses"
requires_openai_auth = false
[mcp_servers.qa]
command = {json.dumps(sys.executable)}
args = ["-I", "-S", "-B", {json.dumps(str(Path(__file__).resolve()))}, "--mcp"]
required = true
startup_timeout_sec = 5
""", encoding="utf8")
    return dict(providerInstances=dict(codex=dict(
        driver="codex", enabled=True,
        config=dict(binaryPath=str(launcher), setupMode="external"),
        environment=[dict(name="CODEX_HOME", value=str(profile)),
                     dict(name="JOURNEY_CODEX_EXE", value=str(cli))],
    )))


BROWSER = r"""
import assert from "node:assert/strict";
import fs from "node:fs";
import { createRequire } from "node:module";
const [, web, origin, notes, done, mode] = process.argv;
const { chromium } = createRequire(web)("playwright");
const browser = await chromium.launch({
  executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
  args: ["--no-proxy-server"],
});
try {
  const context = await browser.newContext({ locale: "en-US", viewport: { width: 1440, height: 1000 } });
  const auth = await context.request.post(origin + "/api/auth/browser-session", {
    data: { desktopBootstrapToken: fs.readFileSync(0, "utf8") },
  });
  assert.equal(auth.status(), 200);
  const page = await context.newPage();
  const errors = [];
  page.on("pageerror", (err) => errors.push(err.message));
  page.setDefaultTimeout(18000);
  await page.goto(origin);
  await page.getByText("Journey requests", { exact: true }).first().click();
  const card = page.locator("[data-pending-user-input-panel=true]");
  const option = (name) => card.getByRole("button", { name });
  const advance = card.locator("[data-pending-user-input-advance]");
  const inline = card.locator("[data-pending-user-input-custom]");
  if (mode === "astra") {
    await page.getByText("Question sent", { exact: true }).first().waitFor();
    await page.reload();
    await option(/Azure/).click();
    await card.getByText("Provide notes", { exact: true }).first().waitFor();
    await inline.pressSequentially(notes);
    await advance.click();
  } else {
    await option(/Azure/).click();
    await advance.click();
    await option(/Wolf/).click();
    await inline.fill("Seal");
    assert.equal(await option(/Wolf/).getAttribute("aria-pressed"), "true");
    assert.equal(await advance.isDisabled(), true);
    await inline.press("Escape");
    await inline.press("Alt+2");
    assert.equal(await option(/Lynx/).getAttribute("aria-pressed"), "true");
    assert.equal(await inline.inputValue(), "Seal");
    await inline.press("Enter");
    await card.getByText("Free notes", { exact: true }).first().waitFor();
    assert.equal(await inline.evaluate((el) => el === el.ownerDocument.activeElement), true);
    await inline.pressSequentially(notes);
    assert.equal(await inline.inputValue(), notes);
    await inline.dispatchEvent("keydown", { key: "Enter", keyCode: 229, isComposing: true });
    await card.locator("[data-pending-user-input-previous]").click();
    assert.equal(await option(/Wolf/).getAttribute("aria-pressed"), "true");
    assert.equal(await option(/Lynx/).getAttribute("aria-pressed"), "true");
    assert.equal(await inline.inputValue(), "Seal");
    await advance.click();
    await card.getByText("Free notes", { exact: true }).first().waitFor();
    assert.equal(await inline.inputValue(), notes);
    await inline.press("Enter");
  }
  await card.waitFor({ state: "detached" });
  await page.getByText(done, { exact: true }).first().waitFor();
  assert.deepEqual(errors, []);
  console.log("Chromium completed inline question panels in default mode", mode);
} finally {
  await browser.close();
}
"""


def journey(args, base):
    from queue_resume import Gateway, dispatch
    from run import ROOT, browser_env, running_server, request

    home, project = base / "home", base / "project"
    home.mkdir()
    project.mkdir()
    model = "gpt-6-astra" if args.astra else "gpt-5.4"
    with local_provider(args.astra) as provider:
        settings = configure_codex(base / "codex", provider.server_port, args.codex.resolve(strict=True))
        with running_server(args.server.resolve(strict=True), args.dist.resolve(strict=True),
                            "real-codex", home, settings=settings) as (address, token, _, env, node):
            gateway = Gateway(address, token)
            with gateway.socket() as ws:
                request(ws, "projects.mutate", type="project.create", commandId="create-project",
                        projectId="proj_journey", title="Journey", workspaceRoot=str(project))
                dispatch(ws, "thread.create", "create-thread", projectId="proj_journey",
                         title="Journey requests", providerInstanceId="codex",
                         runtimeMode="approval-required", interactionMode="default",
                         modelSelection=dict(instanceId="codex", model=model))
                dispatch(ws, "message.dispatch", "ask", messageId="ask", text="Ask for details",
                         createdBy="user", creationSource="web", attachments=[],
                         dispatchMode=dict(type="start_immediately"))
            browser_env(env)
            web = str(ROOT / "apps/web/package.json")
            result = subprocess.run(
                [node, "--input-type=module", "-e", BROWSER, web, "http://" + address, NOTES, DONE,
                 "astra" if args.astra else "native"],
                cwd=home, env=env, input=token.encode(), timeout=90,
            )
            projection = gateway.snapshot()["projection"]
            thread = projection["thread"]
            assert thread["interactionMode"] == "default"
            assert thread["runtimeMode"] == "approval-required"
            assert result.returncode == 0, (provider.step, [r["status"] for r in projection["runs"]])
            assert provider.step == 3
            runs = projection["runs"]
            assert len(runs) == (2 if args.astra else 1)
            assert all(run["status"] == "completed" for run in runs)
            requests = projection["runtimeRequests"]
            assert len(requests) == (1 if args.astra else 2)
            assert all(r["status"] == "resolved" and r["kind"] == "user_input" for r in requests)
            if args.astra:
                assert sorted(requests[0]["answers"].values()) == sorted(["Azure", NOTES])
                assert not any("Choose a color" in m["text"] for m in projection["messages"]
                               if m["role"] == "assistant")
            else:
                assert requests[0]["answers"] == {"color": "Azure"}
                assert requests[1]["answers"] == {"q1": ["Wolf", "Lynx", "Seal"], "q2": NOTES}
            assert "panicked at" not in (home / "server.log").read_text("utf8", errors="replace")
    print("Codex CLI, coop-server and Chromium verified with local Responses fixture", model)


def main():
    from run import ROOT

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--dist", type=Path, default=ROOT / "apps/web/dist")
    parser.add_argument("--codex", type=Path, required=True)
    parser.add_argument("--astra", action="store_true")
    parser.add_argument("--home-dir", type=Path, required=True)
    args = parser.parse_args()
    parent = args.home_dir.resolve()
    if not __debug__ or ROOT / ".tmp" not in parent.parents:
        parser.error("Use enabled assertions and an isolated --home-dir inside .tmp")
    parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=parent, prefix="qa-") as tmp:
        journey(args, Path(tmp))


if __name__ == "__main__":
    if sys.argv[1:] == ["--mcp"]:
        mcp_server()
    else:
        main()
