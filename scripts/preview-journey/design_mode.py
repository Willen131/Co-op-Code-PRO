"""Exercise Design Mode through the gateway's real RPC and preview media sockets.

python -B scripts/preview-journey/design_mode.py target/release/coop-server.exe apps/web/dist
Requires the workspace's React/Vite dependencies, Chromium, websockets, psutil and Pillow.
"""

import argparse
from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
import json
import os
from pathlib import Path
import queue
import secrets
import shutil
import subprocess
import tempfile
import threading
import time
from urllib.parse import urlencode, urlsplit

from PIL import Image, ImageChops
import psutil
from websockets.exceptions import InvalidStatus
from websockets.sync.client import connect

from run import ROOT, THREAD_ID, _isolated_env, _stop_server, _ws_seed_project_thread


# Build a real React tree so the test also catches running the picker in a CDP
# isolated world, where the DOM is present but React's Fiber properties aren't.
BUNDLE = """
import {build} from 'vite';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
const entry = resolve('design-fixture.js');
const result = await build({
  configFile: false, envFile: false, publicDir: false, logLevel: 'error',
  cacheDir: resolve(process.env.TEMP, 'vite-cache'),
  define: {'process.env.NODE_ENV': '"development"'},
  plugins: [{
    name: 'fixture', resolveId: id => id === entry ? entry : null,
    load: id => id === entry ? readFileSync(0, 'utf8') : null,
  }],
  build: {write: false, minify: false, lib: {entry, formats: ['iife'], name: 'Fixture'}},
});
const chunks = [result].flat().flatMap(r => r.output).filter(c => c.type === 'chunk');
if (chunks.length !== 1) throw new Error('Expected one self-contained React fixture');
process.stdout.write(chunks[0].code);
"""

PAGE = b"""<!doctype html><meta charset="utf-8"><title>Design mode fixture</title>
<style>
dialog { margin:0; inset:0; width:600px; height:300px; padding:0; border:0; background:white }
button { position:absolute; top:90px; width:150px; height:70px; appearance:none;
         outline:none; border:0; background:white; color:black }
#primary { left:80px } #secondary { left:300px }
</style><dialog></dialog><script src="/fixture.js"></script>"""

REACT = """
import {createElement} from 'react';
import {createRoot} from 'react-dom/client';
import {flushSync} from 'react-dom';
const report = name => fetch('/event/' + name, {method: 'POST'});
function ActionButton({id}) {
  return createElement('button', {
    id, className: 'Button_root__a6B9X', 'data-token': 'attribute-secret',
    'data-password': 'password-secret', onClick: () => report(id),
  }, id);
}
ActionButton.displayName = 'ActionButton';
const dialog = document.querySelector('dialog');
const root = createRoot(dialog);
flushSync(() => root.render(['primary', 'secondary'].map(
  id => createElement(ActionButton, {key: id, id})
)));
dialog.showModal();
const observer = new MutationObserver(changes => {
  for (const change of changes) for (const node of change.addedNodes) {
    if (node instanceof HTMLElement && node.hasAttribute('data-coop-picker-root') && node.shadowRoot)
      report('shadow root is open');
    if (node instanceof HTMLElement && node.matches('[popover="manual"]')) {
      const shown = () => {
        if (node.matches(':popover-open') && !node.shadowRoot && dialog.matches(':modal'))
          report('overlay');
      };
      if (node.matches(':popover-open')) shown();
      else node.addEventListener('toggle', shown, {once: true});
    }
  }
});
observer.observe(document.documentElement, {childList: true, subtree: true});
report('ready');
"""


@contextmanager
def fixture(home):
    node = shutil.which("node")
    if not node:
        raise RuntimeError("Node.js required to bundle the React fixture")
    bundle = subprocess.run(
        [node, "--input-type=module", "-e", BUNDLE],
        input=REACT.encode(), stdout=subprocess.PIPE, check=True, timeout=45,
        cwd=ROOT / "apps/web", env=_isolated_env(home),
    ).stdout
    notices = queue.Queue()

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            path = urlsplit(self.path).path
            if path == "/design":
                data, mime = PAGE, "text/html"
            elif path == "/fixture.js":
                data, mime = bundle, "text/javascript"
            else:
                return self.send_error(404)
            self.send_response(200)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_POST(self):
            if not self.path.startswith("/event/"):
                return self.send_error(404)
            notices.put(self.path.removeprefix("/event/"))
            self.send_response(204)
            self.end_headers()

        def log_message(self, *args):
            pass

    def expect(name):
        try:
            observed = notices.get(timeout=10)
        except queue.Empty as exc:
            raise TimeoutError(f"Browser did not report {name}") from exc
        assert observed == name, (name, observed)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as host:
        worker = threading.Thread(target=host.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"http://127.0.0.1:{host.server_port}/design", expect
        finally:
            host.shutdown()
            worker.join()


@contextmanager
def gateway(exe, dist, home):
    # The preview worker must see Chromium even though the sandbox clears PATH.
    env = _isolated_env(home, include_playwright=True)
    for name in ("ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"):
        if name in os.environ:
            env[name] = os.environ[name]
    if os.name != "nt":
        env["PATH"] = os.defpath
    token, secret = secrets.token_hex(32), secrets.token_hex(32)
    config = dict(mode="desktop", coopHome=str(home), host="127.0.0.1", port=0,
                  noBrowser=True, staticAssetsDir=str(dist), desktopBootstrapToken=token,
                  desktopBootstrapSecret=secret, desktopReadinessSecret=secret)
    with (home / "server.log").open("wb") as log:
        server = subprocess.Popen(
            [str(exe), "serve", "--home-dir", str(home), "--no-seed", "--bootstrap-fd", "0",
             "--external-mcp-port", "0"], env=env, cwd=home, stderr=log,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )
        process = psutil.Process(server.pid)
        born = process.create_time()
        port = None
        try:
            server.stdin.write((json.dumps(config) + "\n").encode())
            server.stdin.close()
            ready = queue.Queue()
            threading.Thread(target=lambda: ready.put(server.stdout.readline()), daemon=True).start()
            info = json.loads(ready.get(timeout=30))
            assert info["type"] == "serverReady" and info["host"] == "127.0.0.1"
            port = int(info["port"])
            yield port, token, process
            assert server.poll() is None, "Gateway crashed"
        finally:
            if server.poll() is None:
                assert process.is_running() and psutil.Process(server.pid).create_time() == born
            _stop_server(server, log, port)


def post(port, endpoint, body, token=None):
    client = HTTPConnection("127.0.0.1", port, timeout=8)
    headers = {"Content-Type": "application/json", "Origin": f"http://127.0.0.1:{port}"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    try:
        client.request("POST", "/api/auth/" + endpoint, json.dumps(body), headers)
        response = client.getresponse()
        assert response.status == 200, (endpoint, response.status)
        return json.loads(response.read())
    finally:
        client.close()


def send(ws, **frame):
    ws.send(json.dumps(frame))


def request(ws, key, method, **payload):
    send(ws, _tag="Request", id=key, tag="preview." + method, payload=payload, headers=[])


def results(ws, *keys, status="Success", timeout=10):
    # Pick and cancel are concurrent calls on one connection and may settle in either order.
    pending = set(keys)
    values = {}
    deadline = time.monotonic() + timeout
    while pending:
        event = json.loads(ws.recv(timeout=deadline - time.monotonic()))
        if event["_tag"] == "Pong":
            continue
        assert event["_tag"] == "Exit" and event["requestId"] in pending, event
        key = event["requestId"]
        pending.remove(key)
        assert event["exit"]["_tag"] == status, (key, event["exit"])
        values[key] = event["exit"].get("value")
    return values


def wait_view(view, *, controller=None, baseline=None):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        raw = view.recv(timeout=deadline - time.monotonic())
        if isinstance(raw, str):
            msg = json.loads(raw)
            if controller and msg["type"] == "control" and msg["controller"] == controller:
                assert msg["canOperate"] is True
                return
            continue
        send(view, type="ack")
        assert raw.startswith(b"\xff\xd8")
        if controller:
            continue
        with Image.open(BytesIO(raw)) as image:
            assert image.size == (800, 480), image.size
            crop = image.crop((74, 84, 236, 166)).convert("RGB")
        if baseline is None:
            return crop
        # The buttons have no hover style. A changed perimeter proves the outline
        # was composited above the modal, not just inserted into the document.
        edge = (0, 0, crop.width, 12)
        diff = ImageChops.difference(crop.crop(edge), baseline.crop(edge)).convert("L")
        if sum(diff.histogram()[12:]) > 100:
            return crop
    raise TimeoutError("No visible overlay or control transition on preview stream")


def click(view, x, shift=False):
    for action in ("move", "down", "up"):
        send(view, type="mouse", action=action, x=x, y=120, modifiers=8 if shift else 0,
             button="none" if action == "move" else "left", buttons=int(action == "down"))


def pick(ws, other, view, target, url, expect):
    frame = wait_view(view)
    send(view, type="takeControl")
    wait_view(view, controller="you")
    request(ws, "multi", "pickElement", **target)
    expect("overlay")
    request(other, "foreign", "cancelPickElement", **target)
    results(other, "foreign", status="Failure")
    request(ws, "duplicate", "pickElement", **target)
    results(ws, "duplicate", status="Failure")
    send(view, type="mouse", action="move", x=140, y=120)
    wait_view(view, baseline=frame)
    click(view, 140, shift=True)
    click(view, 360)
    value = results(ws, "multi")["multi"]
    assert value["submission"] == "attach"
    annotation = value["annotation"]
    assert annotation["pageUrl"] == url
    first, second = annotation["elements"]
    assert first["id"] != second["id"]
    for item, expected in [(first, "#primary"), (second, "#secondary")]:
        element = item["element"]
        assert element["selector"] == expected and element["tagName"].lower() == "button"
        assert element["pageUrl"] == url
        assert element["componentName"] == "ActionButton"
        assert 1 <= len(element["stack"]) <= 16
        assert element["htmlPreview"].startswith("<button")
        assert element["styles"] and item["rect"]["width"] == 150
    encoded = json.dumps(value)
    for secret in ("query-secret", "hash-secret", "attribute-secret", "password-secret"):
        assert secret not in encoded, f"Leaked {secret}"

    request(ws, "pending", "pickElement", **target)
    expect("overlay")
    request(ws, "stop", "cancelPickElement", **target)
    assert results(ws, "pending", "stop") == {"pending": None, "stop": None}
    request(ws, "escape", "pickElement", **target)
    expect("overlay")
    for action in ("down", "up"):
        send(view, type="key", action=action, key="Escape", code="Escape", keyCode=27)
    assert results(ws, "escape")["escape"] is None
    click(view, 360)
    expect("secondary")
    send(view, type="releaseControl")
    wait_view(view, controller="agent")


def exercise(exe, dist, home):
    workspace = home / "repo"
    workspace.mkdir()
    with fixture(home) as (url, expect), gateway(exe, dist, home) as (port, token, server):
        session = post(port, "browser-session", {"desktopBootstrapToken": token})
        assert session["authenticated"] and "preview:operate" in session["scopes"]
        sibling = post(port, "browser-session", {"desktopBootstrapToken": token})
        assert sibling["sessionId"] != session["sessionId"] and "preview:operate" in sibling["scopes"]
        _ws_seed_project_thread(port, session["token"], workspace)
        base = f"ws://127.0.0.1:{port}"
        rpc = post(port, "websocket-ticket/rpc", {}, session["token"])["ticket"]
        media = post(port, "websocket-ticket/media", {}, session["token"])["ticket"]
        second = post(port, "websocket-ticket/rpc", {}, sibling["token"])["ticket"]
        options = dict(proxy=None, origin=f"http://127.0.0.1:{port}", open_timeout=8, close_timeout=3)
        with (
            connect(f"{base}/ws?orchestrationProtocol=2&wsTicket={rpc}", **options) as ws,
            connect(f"{base}/ws?orchestrationProtocol=2&wsTicket={second}", **options) as other,
        ):
            existing = set(server.children())
            request(ws, "open", "open", threadId=THREAD_ID, runtime="server",
                    url=url + "?token=query-secret#hash-secret",
                    viewport=dict(_tag="freeform", width=800, height=480))
            tab = results(ws, "open", timeout=75)["open"]
            assert tab["runtime"] == "server" and tab["threadId"] == THREAD_ID
            expect("ready")
            target = dict(threadId=THREAD_ID, tabId=tab["tabId"])
            browser, = [p for p in server.children() if p not in existing and p.is_running()
                        and "--remote-debugging-pipe" in p.cmdline()]
            profile, = [arg.split("=", 1)[1] for arg in browser.cmdline()
                        if arg.startswith("--user-data-dir=")]
            assert Path(profile).resolve().is_relative_to(home)
            children = [browser, *browser.children(recursive=True)]
            request(ws, "invalid", "pickElement", threadId=THREAD_ID, tabId="missing")
            results(ws, "invalid", status="Failure")
            request(ws, "extra", "pickElement", expression="1 + 1", **target)
            results(ws, "extra", status="Failure")
            stream = f"{base}/api/preview-stream/ws?" + urlencode(dict(target, maxWidth=800, maxHeight=480))
            try:
                with connect(f"{stream}&wsTicket={rpc}", **options):
                    raise AssertionError("RPC ticket accepted as media ticket")
            except InvalidStatus as error:
                assert error.response.status_code == 401
            with connect(f"{stream}&wsTicket={media}", **options) as view:
                pick(ws, other, view, target, url, expect)
            request(ws, "close", "close", **target)
            results(ws, "close")
            request(ws, "list", "list", threadId=THREAD_ID)
            assert results(ws, "list")["list"]["sessions"] == []
            _, alive = psutil.wait_procs(children, timeout=10)
            assert not alive, f"Surviving preview processes: {[p.pid for p in alive]}"
            print("Design Mode: ticket isolation, modal highlight, Shift multi-pick, React, "
                  "redaction, cancel, Escape, restored interaction and browser exit passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("dist", type=Path, nargs="?", default=ROOT / "apps/web/dist")
    parser.add_argument("--home-dir", type=Path, default=ROOT / ".tmp")
    args = parser.parse_args()
    base = args.home_dir.resolve()
    if not __debug__ or not base.is_relative_to((ROOT / ".tmp").resolve()):
        parser.error("Enable assertions and choose an isolated directory under .tmp")
    base.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=base, prefix="design-") as isolated:
        exercise(args.server.resolve(strict=True), args.dist.resolve(strict=True), Path(isolated))
