"""Windows release smoke and WebSocket reconnect test. Requires psutil and websockets.

python -B scripts/approval-journey/server_soak.py target/release/coop-server.exe
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import ctypes
import json
import os
from pathlib import Path
import queue
import secrets
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

import psutil
from websockets.sync.client import connect

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
DEFAULT_DIST = ROOT / "apps/web/dist"


def signal_server(pid):
    kernel = ctypes.windll.kernel32
    kernel.FreeConsole()
    if not kernel.AttachConsole(pid):
        raise ctypes.WinError()
    # CTRL_C_EVENT is broadcast to a console. Never signal a shared console.
    targets = (ctypes.c_uint * 8)()
    count = kernel.GetConsoleProcessList(targets, len(targets))
    if count != 2 or set(targets[:2]) != {pid, os.getpid()}:
        raise RuntimeError("unexpected console members")
    if not kernel.SetConsoleCtrlHandler(None, True) or not kernel.GenerateConsoleCtrlEvent(0, 0):
        raise ctypes.WinError()
    # sleep-ok: let the console dispatch CTRL_C before this process detaches.
    time.sleep(0.3)


def verify_database(home):
    db = (home / "userdata/statev2.sqlite").as_uri()
    with closing(sqlite3.connect(db + "?mode=ro", uri=True)) as conn:
        assert conn.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        for table in ("projection_runs", "projection_runtime_requests", "projection_nodes",
                      "projection_turn_items", "effect_outbox"):
            count = conn.execute(
                f"SELECT count(*) FROM orchestration_v2_{table} "
                "WHERE status IN ('queued','starting','pending','running','waiting')"
            ).fetchone()[0]
            assert count == 0, (table, count)


def verify_idle(process):
    # Keep the original 2s check and extend the same window past the old
    # 30s SQLite maintenance deadline. Never reset the baseline or retry.
    before = process.cpu_times()
    io_start = process.io_counters()
    for seconds, delay in ((2, 2), (45, 43)):
        # sleep-ok: measure an uninterrupted idle interval without requests.
        time.sleep(delay)
        io_end = process.io_counters()
        after = process.cpu_times()
        cpu = (after.user - before.user) + (after.system - before.system)
        read = io_end.read_bytes - io_start.read_bytes
        written = io_end.write_bytes - io_start.write_bytes
        print(f"idle CPU seconds over {seconds}s", cpu, flush=True)
        print(f"idle I/O bytes over {seconds}s", "read", read, "written", written, flush=True)
        assert (cpu, read, written) == (0, 0, 0), (seconds, cpu, read, written)


def exercise(origin, token, process, rounds):
    headers = {"Authorization": "Bearer " + token}
    http = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def health():
        req = urllib.request.Request("http://" + origin + "/api/auth/session", headers=headers)
        with http.open(req, timeout=5) as response:
            assert response.status == 200 and json.load(response)["authenticated"]

    def cycle(i):
        with connect("ws://" + origin + "/ws?orchestrationProtocol=2",
                     additional_headers=headers, proxy=None, open_timeout=5, close_timeout=3) as ws:
            ws.send(json.dumps(dict(_tag="Request", id=i, tag="subscribeServerLifecycle",
                                    payload={}, headers=[])))
            welcome = json.loads(ws.recv(timeout=6))
            assert welcome["_tag"] == "Chunk" and welcome["requestId"] == i
            assert welcome["values"][0]["type"] == "welcome"
            if i % 3 == 0:
                ws.socket.shutdown(socket.SHUT_RDWR)
                # Let the reader consume any bytes already in the receive queue
                # before __exit__ marks EOF. No WebSocket close frame is sent.
                ws.recv_events_thread.join(timeout=5)
                assert not ws.recv_events_thread.is_alive()
                assert ws.close_code == 1006, ws.close_code

    ports = set()
    children = set()

    def snapshot(i):
        listeners = [s.laddr for s in process.net_connections("tcp") if s.status == "LISTEN"]
        assert len(listeners) == 2 and all(addr.ip == "127.0.0.1" for addr in listeners), listeners
        ports.update(addr.port for addr in listeners)
        current = process.children(recursive=True)
        children.update(current)
        memory = process.memory_info()
        print(i, "handles", process.num_handles(), "rss", memory.rss, "private", memory.private,
              "children", [p.name() for p in current], "listen", len(listeners), flush=True)

    health()
    with ThreadPoolExecutor(4) as workers:
        for i in range(0, rounds, 20):
            end = min(i + 20, rounds)
            list(workers.map(cycle, range(i, end)))
            health()
            # sleep-ok: sample resources after a burst of disconnects has settled.
            time.sleep(0.35)
            snapshot(end)
    verify_idle(process)
    snapshot("settled")
    return ports, children


def run(exe, home, dist, rounds=300):
    env = {k: os.environ[k] for k in ("SystemRoot", "windir", "SystemDrive", "COMSPEC")
           if k in os.environ}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "COOP_CODE_HOME",
                "TEMP", "TMP", "TMPDIR", "PATH"):
        env[key] = str(home)
    token, secret = secrets.token_hex(32), secrets.token_hex(32)
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = subprocess.SW_HIDE
    started = time.monotonic()
    with subprocess.Popen(
        [str(exe), "serve", "--home-dir", str(home), "--no-seed", "--bootstrap-fd", "0",
         "--external-mcp-port", "0"], env=env, cwd=home, creationflags=subprocess.CREATE_NEW_CONSOLE,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, startupinfo=startup,
    ) as server:
        try:
            config = dict(mode="desktop", coopHome=str(home), host="127.0.0.1", port=0,
                          noBrowser=True, staticAssetsDir=str(dist),
                          desktopBootstrapToken=token, desktopBootstrapSecret=secret,
                          desktopReadinessSecret=secret)
            server.stdin.write((json.dumps(config) + "\n").encode())
            server.stdin.close()
            ready_queue = queue.Queue()
            threading.Thread(target=lambda: ready_queue.put(server.stdout.readline()), daemon=True).start()
            ready = json.loads(ready_queue.get(timeout=20))
            assert ready["type"] == "serverReady" and ready["host"] == "127.0.0.1"
            print("ready ms", round((time.monotonic() - started) * 1000))
            ports, children = exercise(f"127.0.0.1:{ready['port']}", token, psutil.Process(server.pid), rounds)
            subprocess.run([sys.executable, "-B", __file__, "signal", str(server.pid)],
                           check=True, timeout=8, creationflags=subprocess.CREATE_NO_WINDOW)
            code = server.wait(timeout=12)
            assert code == 0, code
        finally:
            if server.poll() is None:
                server.terminate()
                server.wait(timeout=10)
    _, alive = psutil.wait_procs(children, timeout=8)
    assert not alive, alive
    assert len(ports) == 2
    for port in ports:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", port))
    verify_database(home)
    assert not list(home.rglob("*.dmp")), "crash dump in isolated profile"
    print("clean exit 0, no children, ports released, integrity_check ok, no outstanding work")


if __name__ == "__main__":
    if os.name != "nt":
        raise SystemExit("server_soak.py requires Windows console signaling and Win32 process metrics")
    if len(sys.argv) >= 2 and sys.argv[1] == "signal":
        signal_server(int(sys.argv[2]))
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("server", type=Path)
        parser.add_argument("dist", nargs="?", type=Path, default=DEFAULT_DIST)
        parser.add_argument("--rounds", type=int, default=300)
        args = parser.parse_args()
        if not __debug__:
            parser.error("Assertions required")
        if args.rounds < 120:
            parser.error("At least 120 connection cycles required")
        (ROOT / ".tmp").mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=ROOT / ".tmp", prefix="coop-soak-") as tmp:
            run(args.server.resolve(strict=True), Path(tmp), args.dist.resolve(strict=True), args.rounds)
