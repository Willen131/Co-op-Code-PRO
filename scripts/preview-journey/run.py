"""Isolated real-UI acceptance runner for preview, file browser, work groups, and reconnect.

Usage:
  python -B scripts/preview-journey/run.py target/debug/coop-server.exe apps/web/dist
"""

import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import queue
import secrets
import shutil
import socket
import sqlite3
import subprocess
import sys
import threading
import time

from websockets.sync.client import connect

from fixtures import create_fixtures
from seed_db import THREAD_ID, seed_sqlite

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
DEFAULT_OUT = ROOT / ".tmp/verify-wave/preview"


def _playwright_browsers_path() -> str | None:
    configured = os.environ.get("PLAYWRIGHT_BROWSERS_PATH")
    if configured:
        return configured
    if os.name == "nt":
        return str(ROOT / ".tmp/ms-playwright")
    if sys.platform == "darwin":
        home = os.environ.get("HOME")
        return str(Path(home) / "Library/Caches/ms-playwright") if home else None
    cache_home = os.environ.get("XDG_CACHE_HOME")
    if cache_home:
        return str(Path(cache_home) / "ms-playwright")
    home = os.environ.get("HOME")
    return str(Path(home) / ".cache/ms-playwright") if home else None


def _isolated_env(home: Path, *, include_playwright: bool = False) -> dict[str, str]:
    env = {k: os.environ[k] for k in ("SystemRoot", "windir", "SystemDrive", "COMSPEC") if k in os.environ}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "COOP_CODE_HOME", "TEMP", "TMP", "PATH"):
        env[key] = str(home)
    if include_playwright:
        if os.name == "nt":
            profile = home / "browser-user"
            # Edge needs a resolvable default data directory even with a custom profile.
            (profile / "AppData" / "Local").mkdir(parents=True, exist_ok=True)
            env.update(USERPROFILE=str(profile), HOME=str(profile))
        executable = os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH")
        if executable:
            env["PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH"] = str(Path(executable).resolve(strict=True))
        elif browsers := _playwright_browsers_path():
            env["PLAYWRIGHT_BROWSERS_PATH"] = browsers
    return env


def _start_server(exe: Path, dist: Path, home: Path, token: str, secret: str, log_path: Path):
    log = log_path.open("ab")
    popen_extra = {"creationflags": subprocess.CREATE_NO_WINDOW} if os.name == "nt" else {}
    server = subprocess.Popen(
        [str(exe), "serve", "--home-dir", str(home), "--no-seed", "--bootstrap-fd", "0", "--external-mcp-port", "0"],
        env=_isolated_env(home),
        cwd=home,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=log,
        **popen_extra,
    )
    config = dict(
        mode="desktop", coopHome=str(home), host="127.0.0.1", port=0, noBrowser=True,
        staticAssetsDir=str(dist), desktopBootstrapToken=token,
        desktopBootstrapSecret=secret, desktopReadinessSecret=secret,
    )
    try:
        assert server.stdin and server.stdout
        server.stdin.write((json.dumps(config) + "\n").encode())
        server.stdin.close()
        ready_q: queue.Queue[bytes] = queue.Queue()
        threading.Thread(target=lambda: ready_q.put(server.stdout.readline()), daemon=True).start()
        raw = ready_q.get(timeout=25)
        if not raw:
            raise RuntimeError(f"coop-server exited early ({server.poll()}); inspect {log_path}")
        ready = json.loads(raw)
        if ready.get("type") != "serverReady" or ready.get("host") != "127.0.0.1":
            raise RuntimeError("Expected loopback serverReady")
        return server, log, int(ready["port"])
    except BaseException:
        _stop_server(server, log, None)
        raise


def _stop_server(server: subprocess.Popen, log, port: int | None) -> None:
    try:
        if server.poll() is None:
            server.terminate()
            try:
                server.wait(timeout=10)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait(timeout=5)
    finally:
        log.close()
        if server.stdout:
            server.stdout.close()
    if port is not None:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", port))
        print(f"Released PID {server.pid}, port {port}", flush=True)


def _ws_seed_project_thread(port: int, token: str, workspace: Path) -> None:
    url = f"ws://127.0.0.1:{port}/ws?orchestrationProtocol=2"
    with connect(url, additional_headers={"Authorization": f"Bearer {token}"}, proxy=None, open_timeout=8, close_timeout=3) as ws:
        def rpc(tag: str, **payload):
            ws.send(json.dumps(dict(_tag="Request", id=payload["commandId"], tag=tag, payload=payload, headers=[])))
            reply = json.loads(ws.recv(timeout=12))
            if reply.get("exit", {}).get("_tag") != "Success":
                raise RuntimeError(f"RPC {tag} failed: {reply}")
        rpc("projects.mutate", type="project.create", commandId="cmd-preview-proj",
            projectId="proj_preview", title="Preview Journey", workspaceRoot=str(workspace))
        rpc("orchestration.dispatchCommand", type="thread.create", commandId="cmd-preview-thr",
            threadId=THREAD_ID, projectId="proj_preview", title="Preview Journey Thread",
            providerInstanceId="codex", runtimeMode="full-access", interactionMode="default",
            modelSelection={"instanceId": "codex", "model": "gpt-6-astra"})


def main() -> int:
    if not __debug__:
        sys.exit("Journey verification requires Python assertions enabled.")
    parser = argparse.ArgumentParser(description=__doc__)
    default_server = ROOT / "target/debug" / ("coop-server.exe" if os.name == "nt" else "coop-server")
    parser.add_argument("server", nargs="?", type=Path, default=default_server)
    parser.add_argument("dist", nargs="?", type=Path, default=ROOT / "apps/web/dist")
    parser.add_argument("--out-dir", type=Path, default=None)
    parser.add_argument("--stress-cycles", type=int, default=4)
    parser.add_argument("--history-probe", action="store_true", help="Concurrent paging and reconnect metrics (requires psutil)")
    args = parser.parse_args()
    if args.stress_cycles < 1:
        parser.error("Stress cycles must be positive")

    exe = args.server.resolve(strict=True)
    dist = args.dist.resolve(strict=True)
    base_dir = (args.out_dir or (DEFAULT_OUT / time.strftime("run-%Y%m%d-%H%M%S"))).resolve()
    run_dir = base_dir
    if run_dir.exists():
        run_dir = base_dir.with_name(f"{base_dir.name}-{time.strftime('%H%M%S')}-{os.getpid()}")
    if not run_dir.is_relative_to(ROOT.resolve()):
        raise ValueError(f"Output dir must live inside repo: {run_dir}")
    run_dir.mkdir(parents=True, exist_ok=False)
    home = run_dir / "_isolated-home"
    workspace = run_dir / "_isolated-workspace"
    host_outside = run_dir / "_isolated-host"
    bin_dir = run_dir / "_isolated-bin"
    for folder in (home, workspace, host_outside, bin_dir):
        folder.mkdir(parents=True)
    # Copy server binary into run_dir so target/debug/coop-server.exe is never locked.
    exe_copy = bin_dir / exe.name
    shutil.copy2(exe, exe_copy)
    (home / "userdata").mkdir(parents=True, exist_ok=True)
    (home / "userdata/settings.json").write_text(json.dumps({"providerInstances": {}}), encoding="utf8")

    token, secret = secrets.token_hex(32), secrets.token_hex(32)
    server_log = run_dir / "server.log"
    node = shutil.which("node")
    if not node:
        raise RuntimeError("node executable not found on PATH")

    fixture_paths = create_fixtures(workspace, host_outside)
    t0 = time.monotonic()
    exit_code = 1
    try:
        s1, l1, p1 = _start_server(exe_copy, dist, home, token, secret, server_log)
        try:
            _ws_seed_project_thread(p1, token, workspace)
        finally:
            _stop_server(s1, l1, p1)

        seed_summary = seed_sqlite(home / "userdata/statev2.sqlite", fixture_paths)
        s2, l2, p2 = _start_server(exe_copy, dist, home, token, secret, server_log)
        try:
            env = _isolated_env(home, include_playwright=True)
            meta = json.dumps({
                "origin": f"http://127.0.0.1:{p2}",
                "outDir": str(run_dir),
                "workspace": str(workspace),
                "fixturePaths": fixture_paths,
                "seed": seed_summary,
                "stressCycles": args.stress_cycles,
                "serverPid": s2.pid,
                "bootMs": round((time.monotonic() - t0) * 1000),
            })
            proc = subprocess.run(
                [node, str(HERE / "browser.mjs"), meta],
                env=env, cwd=run_dir, input=token.encode(), timeout=240,
            )
            exit_code = proc.returncode
            if args.history_probe:
                from history_probe import exercise
                exercise(p2, token, s2.pid, home / "userdata/statev2.sqlite", run_dir / "history.json")
            if s2.poll() is not None:
                raise RuntimeError(f"Server stopped during the journey ({s2.returncode})")
        finally:
            _stop_server(s2, l2, p2)

        db_file = home / "userdata/statev2.sqlite"
        if db_file.exists():
            with closing(sqlite3.connect(db_file.as_uri() + "?mode=ro", uri=True)) as conn:
                assert conn.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
    finally:
        for folder in (home, workspace, host_outside, bin_dir):
            if folder.exists():
                shutil.rmtree(folder)
    print(f"Evidence directory: {run_dir} (exit={exit_code})", flush=True)
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
