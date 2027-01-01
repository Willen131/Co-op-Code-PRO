r"""Exercise an installed Release on a private Win32 desktop. Requires Git, Node and WebView2.

python -B scripts/approval-journey/installed_desktop.py "%TEMP%\coop-nsis-smoke-...\install"
"""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import sqlite3
import stat
import tempfile

import desktop
from direct_outputs import create_repo
from run import _write_node_wrapper


# A local CLI peer writes a file in the actual turn cwd. It sends no file-change
# events or Markdown links. The Output row must come from the real Git snapshot.
PEER = r"""
import fs from "node:fs";
import readline from "node:readline";
if (process.argv.includes("--version")) {
  console.log("codex-cli 0.155.0");
  process.exit(0);
}
const threadId = "smoke-provider", turnId = "smoke-turn";
const send = frame => console.log(JSON.stringify(frame));
const notify = (method, data) => send({method, params: {threadId, turnId, ...data}});
for await (const line of readline.createInterface({input: process.stdin})) {
  const {id, method} = JSON.parse(line);
  if (method === "thread/start") {
    send({id, result: {thread: {id: threadId}}});
  } else if (method === "turn/start") {
    send({id, result: {turn: {id: turnId}}});
    notify("turn/started", {turn: {id: turnId}});
    if (fs.realpathSync(".") !== fs.realpathSync(WORKSPACE)) throw Error("Unexpected cwd");
    fs.writeFileSync("installed.txt", PROOF + "\n", {flag: "wx"});
    notify("item/completed", {item: {id: "m", type: "agentMessage", text: "Smoke write complete"}});
    notify("turn/completed", {turn: {id: turnId, status: "completed"}});
  } else if (id !== undefined) send({id, result: {}});
}
"""


# Loaded only from a scratch copy of the installed assets. All mutations go
# through the installed server via the real bridge, WS or visible controls.
DRIVER = r"""
(async () => {
  const bridge = window.desktopBridge;
  const report = {steps: [], errors: []};
  const visible = element => element?.getClientRects().length && element;
  const button = query => [...document.querySelectorAll(query)].filter(b => visible(b) && !b.disabled);
  const listener = () => button("[role=switch]").find(b => /MCP/.test(b.ariaLabel));
  const status = () => bridge.manageMobileAccess({target: "geminiMcp", action: "status"});
  addEventListener("error", () => report.errors.push("page error"));
  addEventListener("unhandledrejection", () => report.errors.push("unhandled rejection"));
  async function mark(step) {
    report.steps.push(step);
    const settings = await bridge.getClientSettings();
    await bridge.setClientSettings({...settings, desktopJourney: report});
  }
  function find(test, root = document.body) {
    return new Promise(resolve => {
      const observer = new MutationObserver(check);
      function check() {
        const result = test();
        if (result) { observer.disconnect(); resolve(result); }
      }
      observer.observe(root, {subtree: true, childList: true, characterData: true, attributes: true});
      check();
    });
  }
  let socket;
  try {
    await mark("bridge");
    await find(() => button("button").length);
    const [origin] = await bridge.readLocalEnvironmentBootstraps();
    if (origin.httpBaseUrl !== location.origin || location.hostname !== "127.0.0.1") throw Error("Unexpected origin");
    const token = await bridge.getLocalEnvironmentBearerToken();
    const ticket = await fetch("/api/auth/websocket-ticket/rpc", {
      method: "POST", headers: {Authorization: "Bearer " + token},
    });
    if (!ticket.ok) throw Error("RPC ticket " + ticket.status);
    const url = new URL("/ws", origin.wsBaseUrl);
    url.searchParams.set("wsTicket", (await ticket.json()).ticket);
    url.searchParams.set("orchestrationProtocol", "2");
    socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      socket.onopen = resolve;
      socket.onerror = () => reject(Error("WebSocket failed"));
    });
    function rpc(payload, tag = "orchestration.dispatchCommand") {
      const id = crypto.randomUUID();
      return new Promise((resolve, reject) => {
        socket.onmessage = ({data}) => {
          const message = JSON.parse(data);
          if (message.requestId !== id) return;
          if (message.exit?._tag === "Success") resolve();
          else reject(Error("RPC failed " + payload.type));
        };
        socket.send(JSON.stringify({_tag: "Request", id, tag, payload: {...payload, commandId: id}, headers: []}));
      });
    }
    await mark("first-screen");
    const projectId = "installed-project", threadId = "installed-thread";
    const modelSelection = {instanceId: "codex", model: "gpt-6-astra"};
    await rpc({type: "project.create", projectId, title: "Smoke", workspaceRoot: WORKSPACE}, "projects.mutate");
    await rpc({type: "thread.create", projectId, threadId, title: "Installed smoke", providerInstanceId: "codex",
      runtimeMode: "approval-required", interactionMode: "default", modelSelection});
    (await find(() => button("button").find(b => b.textContent.includes("Installed smoke")))).click();
    await find(() => document.querySelector("main h2")?.textContent.includes("Installed smoke"));
    await rpc({type: "message.dispatch", threadId, messageId: crypto.randomUUID(), text: "Create the report",
      createdBy: "user", creationSource: "web", attachments: [], modelSelection,
      dispatchMode: {type: "start_immediately"}, deliveryIntent: "auto"});
    await mark("sent");
    await find(() => document.body.innerText.includes("Smoke write complete"));
    const toggle = await find(() => button("[data-thread-panel-toggle] button")[0]);
    if (!visible(document.querySelector("[data-thread-details-panel]"))) toggle.click();
    await mark("details");
    const file = await find(() => button("[data-thread-details-outputs] button")
      .find(b => b.textContent.includes("installed.txt") && b.textContent.includes("+1")));
    file.click();
    await mark("output");
    const preview = await find(() => document.querySelector(
      "[data-right-panel-surface-content] .file-preview-virtualizer diffs-container",
    )?.shadowRoot);
    await find(() => [...preview.querySelectorAll("[data-line]")]
      .some(node => visible(node) && node.textContent === PROOF), preview);
    await mark("preview");
    location.hash = "/settings/gemini-desktop";
    const control = await find(listener);
    const before = await status();
    if (before.listenerEnabled || before.funnelEnabled || before.localPort !== TEST_PORT) throw Error("Initial state");
    control.click();
    await find(() => listener()?.getAttribute("aria-checked") === "true");
    const current = await status();
    report.checks = current.checks;
    if (!current.listenerEnabled || current.checks.listener !== "ready" ||
        current.checks.workspace !== "ready" || current.funnelEnabled) throw Error("Listener not ready");
    await mark("listener-on");
    listener().click();
    await find(() => listener()?.getAttribute("aria-checked") === "false");
    if ((await status()).listenerEnabled) throw Error("Listener still active");
    report.failedResources = performance.getEntriesByType("resource")
      .filter(entry => entry.responseStatus >= 400).map(entry => entry.responseStatus);
    await mark("listener-off");
  } catch (error) {
    report.error = String(error.message).slice(0, 160);
    await mark("failed");
  } finally {
    socket?.close();
  }
})();
"""


def reject_links(directory, names):
    # Inspect each component before descending into it, including NTFS junctions.
    for name in names:
        if (Path(directory) / name).lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise ValueError("Unexpected reparse point in installed payload")
    return []


def check_install(path):
    root = Path(os.environ["TEMP"]).absolute()
    path = path.absolute()
    if (path.parent.parent != root or path.name != "install" or ".." in path.parts
            or not path.parent.name.startswith("coop-nsis-smoke-")):
        raise ValueError("Expected an isolated TEMP/coop-nsis-smoke-*/install")
    for relative in ["coop-desktop.exe", "coop-server.exe", "resources/web/index.html"]:
        asset = root
        for part in (path / relative).relative_to(root).parts:
            reject_links(asset, [part])
            asset = asset / part
        if not asset.is_file():
            raise ValueError("Expected an installed file")
    return path


def setup(folder, install, port, proof):
    git, node = shutil.which("git"), shutil.which("node")
    if not git or not node:
        raise RuntimeError("Git and Node must be installed")
    home = folder / "home"
    workspace = folder / "project"
    userdata = home / "userdata"
    userdata.mkdir(parents=True)
    env = {name: os.environ[name] for name in ("SystemRoot", "COMSPEC", "PATH", "TEMP", "TMP")}
    env.update(USERPROFILE=str(home), HOME=str(home), APPDATA=str(home), LOCALAPPDATA=str(home),
               GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, GIT_TERMINAL_PROMPT="0")
    create_repo(workspace, git, env)

    def render(source):
        return source.replace("PROOF", json.dumps(proof)).replace("TEST_PORT", str(port)).replace(
            "WORKSPACE", json.dumps(str(workspace)))

    peer = home / "write.mjs"
    peer.write_text(render(PEER), "utf8")
    binary = _write_node_wrapper(home, "codex", peer, node)
    provider = dict(driver="codex", enabled=True, config=dict(binaryPath=str(binary), setupMode="external"))
    (userdata / "settings.json").write_text(json.dumps(dict(providerInstances=dict(codex=provider))), "utf8")
    prefs = dict(listenerEnabled=False, funnelEnabled=False, workspaceMode="folders", folders=[str(workspace)])
    (userdata / "external-mcp-access.json").write_text(json.dumps(prefs), "utf8")

    assets = shutil.copytree(install / "resources/web", folder / "web", ignore=reject_links)
    index = assets / "index.html"
    html = index.read_text("utf8")
    assert html.count("</body>") == 1
    index.write_text(html.replace("</body>", '<script src="/journey.js"></script></body>'), "utf8")
    (assets / "journey.js").write_text(render(DRIVER), "utf8")
    return home, assets, Path(git).parent


def verify(folder, result, port, proof):
    userdata = folder / "home/userdata"
    doc = json.loads((userdata / "client-settings.json").read_text("utf8"))
    report = doc.get("settings", doc).get("desktopJourney", {})
    print(json.dumps({key: result[key] for key in ("exitCode", "elapsedMs", "survivingChildren")}), flush=True)
    print(json.dumps(report), flush=True)
    assert result["exitCode"] == 0 and not result["survivingChildren"]
    assert any(w["visible"] and not w["minimized"] for s in result["samples"] for w in s["windows"])
    children = [p for sample in result["samples"] for p in sample["children"]]
    renderers = [p for p in children if p.get("renderer")]
    assert renderers and all(p["isolated"] for p in renderers)
    listeners = [host for p in children for host, _ in p.get("listeners", [])]
    assert listeners and set(listeners) == {"127.0.0.1"}
    assert not report.get("error") and not report["errors"]
    assert (folder / "project/installed.txt").read_text("utf8") == proof + "\n"
    uri = (userdata / "statev2.sqlite").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        assert db.execute("SELECT status FROM orchestration_v2_projection_runs "
                          "WHERE thread_id='installed-thread'").fetchall() == [("completed",)]
        rows = db.execute("SELECT ordinal_within_scope,status,payload_json "
                          "FROM orchestration_v2_projection_checkpoints WHERE thread_id='installed-thread' "
                          "ORDER BY ordinal_within_scope").fetchall()
        assert [(n, status) for n, status, _ in rows] == [(0, "ready"), (1, "ready")], rows
        files = json.loads(rows[1][2])["files"]
        assert files == [dict(path="installed.txt", kind="added", additions=1, deletions=0)], files
    assert report["steps"] == ["bridge", "first-screen", "sent", "details", "output", "preview",
                               "listener-on", "listener-off"]
    assert not report["failedResources"]
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", port))


def run(install):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    assert port != 3774
    with tempfile.TemporaryDirectory(dir=install.parent, prefix="desktop-") as directory:
        folder = Path(directory)
        proof = "INSTALLED_" + secrets.token_hex(12)
        home, assets, git_dir = setup(folder, install, port, proof)
        name = "CoopInstalled" + secrets.token_hex(8)
        scene = desktop.USER.CreateDesktopW(name, None, None, 0, 0x000F01FF, None)
        if not scene:
            raise desktop.c.WinError(desktop.c.get_last_error())
        try:
            duration = 25_000
            info = desktop.launch(name, home, install / "coop-desktop.exe", install / "coop-server.exe",
                                  assets, duration, external_port=port, git_dir=git_dir)
            result = desktop.observe(scene, info, home, duration)
        finally:
            desktop.USER.CloseDesktop(scene)
        verify(folder, result, port, proof)


if __name__ == "__main__":
    if not __debug__ or desktop.USER is None:
        raise SystemExit("Requires Windows, WebView2 and Python assertions.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("install", type=Path)
    run(check_install(parser.parse_args().install))
    print("Installed WebView2, checkpoint Output, file preview and local MCP smoke passed.")
