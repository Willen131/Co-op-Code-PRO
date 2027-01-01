"""Exercise negotiated remote gzip against a real loopback server with proxy headers."""
import argparse
from contextlib import contextmanager
import gzip
import http.client
import json
import os
from pathlib import Path
import queue
import secrets
import subprocess
import tempfile
import threading

from websockets.sync.client import connect

from run import ROOT, seed


@contextmanager
def local_server(server, home):
    """Run the shipping transport and PTY stack without provider substitutes."""
    home = home.resolve(strict=True)
    if not home.is_relative_to(ROOT) or home == ROOT:
        raise ValueError("Use an isolated workspace directory")
    dist = ROOT / "apps/web/dist"
    if not (dist / "index.html").is_file():
        raise FileNotFoundError(dist / "index.html")
    env = {k: os.environ[k] for k in ("SystemRoot", "windir", "SystemDrive", "COMSPEC")
           if k in os.environ}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "COOP_CODE_HOME",
                "TEMP", "TMP", "PATH"):
        env[key] = str(home)
    if os.name == "nt":
        env.update(HOMEDRIVE=home.drive, HOMEPATH=str(home)[len(home.drive):],
                   PSModuleAnalysisCachePath=str(home / "PSModuleAnalysisCache"))
    token, secret = secrets.token_hex(32), secrets.token_hex(32)
    config = dict(mode="desktop", coopHome=str(home), host="127.0.0.1", port=0,
                  noBrowser=True, staticAssetsDir=str(dist), desktopBootstrapToken=token,
                  desktopBootstrapSecret=secret, desktopReadinessSecret=secret)
    with (home / "server.log").open("wb") as log, subprocess.Popen(
        [str(server), "serve", "--home-dir", str(home), "--no-seed", "--bootstrap-fd", "0"],
        cwd=home, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log,
        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
    ) as child:
        try:
            child.stdin.write((json.dumps(config) + "\n").encode())
            child.stdin.close()
            frames = queue.Queue(maxsize=1)
            threading.Thread(target=lambda: frames.put(child.stdout.readline()), daemon=True).start()
            ready = json.loads(frames.get(timeout=20))
            assert ready["type"] == "serverReady" and ready["host"] == "127.0.0.1", ready
            print(f"Loopback server pid={child.pid} port={ready['port']}", flush=True)
            yield f"127.0.0.1:{ready['port']}", token
            assert child.poll() is None
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=10)
    assert b"panicked at" not in (home / "server.log").read_bytes()


def shell(address, headers, encoding):
    conn = http.client.HTTPConnection(address, timeout=10)
    try:
        conn.request("GET", "/api/orchestration/shell", headers=headers)
        response = conn.getresponse()
        assert response.status == 200, response.status
        data = response.read()
        assert response.getheader("Content-Encoding") == encoding
        return json.loads(gzip.decompress(data) if encoding else data)
    finally:
        conn.close()


def config(address, headers, negotiate):
    url = f"ws://{address}/ws?orchestrationProtocol=2&frameParts=1"
    if negotiate:
        url += "&gzipParts=1"
    compressed = 0
    with connect(url, additional_headers=headers, proxy=None, compression=None) as ws:
        ws.send(json.dumps(dict(_tag="Request", tag="subscribeServerConfig",
                                id="1", payload={}, headers=[])))
        parts = []
        while True:
            part = ws.recv(timeout=10)
            if isinstance(part, bytes):
                compressed += 1
                part = gzip.decompress(part).decode()
            assert len(part.encode()) <= 48 * 1024
            if not part.startswith("\x1e"):
                parts.append(part)
                break
            parts.append(part[1:])
        frame = json.loads("".join(parts))
        assert frame["_tag"] == "Chunk" and frame["requestId"] == "1"
        assert frame["values"][0]["type"] == "snapshot"
        assert frame["values"][0]["config"]["providers"]
        return compressed


def exercise(server, home):
    workspace = home / "project"
    workspace.mkdir()
    with local_server(server, home) as (address, token):
        seed(f"ws://{address}/ws?orchestrationProtocol=2", token, workspace, "H-batch")
        local = {"Authorization": f"Bearer {token}", "Accept-Encoding": "gzip"}
        remote = {**local, "X-Forwarded-Proto": "http"}
        first = shell(address, local, None)
        assert first["threads"] and first["eventLogId"]
        for headers, encoding in [(remote, "gzip"), ({**remote, "Accept-Encoding": "gzip;q=0"}, None)]:
            other = shell(address, headers, encoding)
            assert other["eventLogId"] == first["eventLogId"]
            assert other["threads"] == first["threads"]
        assert config(address, local, True) == 0
        assert config(address, remote, False) == 0
        count = config(address, remote, True)
        assert count > 0
        print(f"HTTP and WS compression passed, {count} compressed WS parts, direct and legacy plain")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--home-dir", type=Path, default=ROOT / ".tmp")
    args = parser.parse_args()
    if not __debug__:
        parser.error("Assertions required")
    if not args.home_dir.resolve().is_relative_to(ROOT):
        parser.error("Use an isolated workspace directory")
    args.home_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.home_dir, prefix="gzip-") as folder:
        exercise(args.server.resolve(strict=True), Path(folder))
