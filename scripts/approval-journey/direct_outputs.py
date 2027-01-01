"""Run the local Release Direct Output journey with python -B scripts/approval-journey/direct_outputs.py."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import queue
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
BASE = ROOT / ".tmp/direct-outputs"
SERVER = ROOT / "target/release/coop-server.exe"
DIST = ROOT / "apps/web/dist"


def check_release():
    SERVER.resolve(strict=True)
    (DIST / "index.html").resolve(strict=True)


def isolated_env(root, git):
    env = {k: os.environ[k] for k in ("SystemRoot", "windir", "SystemDrive", "COMSPEC", "PATHEXT")
           if k in os.environ}
    for name, directory in {
        "TEMP": BASE, "TMP": BASE, "TMPDIR": BASE,
        "APPDATA": root / "roaming", "LOCALAPPDATA": root / "local",
        "COOP_CODE_HOME": root / "home", "USERPROFILE": root / "profile", "HOME": root / "profile",
    }.items():
        directory.mkdir(exist_ok=True)
        env[name] = str(directory)
    (root / "profile/AppData/Local").mkdir(parents=True)
    env.update(
        PATH=os.pathsep.join([str(git.parent), str(Path(env["SystemRoot"]) / "System32")]),
        GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, GIT_TERMINAL_PROMPT="0",
    )
    return env


def create_repo(workspace, git, env):
    workspace.mkdir()
    (workspace / "obsolete.txt").write_text("Remove this fixture\n", encoding="utf8")
    (workspace / "original.txt").write_text("Initial line\n", encoding="utf8")
    for args in (["init", "-q"], ["add", "."], ["commit", "-qm", "Local baseline"]):
        subprocess.run(
            [git, "-c", "user.name=Direct", "-c", "user.email=direct@example.invalid",
             "-c", "core.hooksPath=", *args],
            env=env, cwd=workspace, check=True, timeout=10, creationflags=subprocess.CREATE_NO_WINDOW,
        )


# Only send Ctrl+C inside the hidden console created for this server.
STOP = """
import ctypes, os, sys
k = ctypes.windll.kernel32
pid = int(sys.argv[1])
k.FreeConsole()
if not k.AttachConsole(pid) or not k.SetConsoleCtrlHandler(None, True):
    raise ctypes.WinError()
pids = (ctypes.c_ulong * 2)()
if k.GetConsoleProcessList(pids, 2) != 2 or set(pids) != {pid, os.getpid()}:
    raise RuntimeError('Unexpected console ownership')
if not k.GenerateConsoleCtrlEvent(0, 0):
    raise ctypes.WinError()
"""


@contextmanager
def local_server(root, workspace, env, log):
    home = Path(env["COOP_CODE_HOME"])
    (home / "userdata").mkdir()
    (home / "userdata/settings.json").write_text('{"providerInstances":{}}', encoding="utf8")
    exe = shutil.copy2(SERVER, root)
    token, secret, bearer = (secrets.token_hex(32) for _ in range(3))
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        mcp_port = reservation.getsockname()[1]
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = subprocess.SW_HIDE
    server = subprocess.Popen(
        [exe, "serve", "--home-dir", home, "--no-seed", "--bootstrap-fd", "0",
         "--external-mcp-port", str(mcp_port)],
        cwd=root, env={**env, "COOP_EXTERNAL_MCP_TOKEN": bearer,
                       "COOP_EXTERNAL_MCP_ROOTS": str(workspace)},
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log,
        creationflags=subprocess.CREATE_NEW_CONSOLE, startupinfo=startup,
    )
    try:
        config = dict(mode="desktop", coopHome=str(home), host="127.0.0.1", port=0,
                      noBrowser=True, staticAssetsDir=str(DIST), desktopBootstrapToken=token,
                      desktopBootstrapSecret=secret, desktopReadinessSecret=secret)
        server.stdin.write((json.dumps(config) + "\n").encode())
        server.stdin.close()
        frames = queue.Queue()
        threading.Thread(target=lambda: frames.put(server.stdout.readline()), daemon=True).start()
        ready = json.loads(frames.get(timeout=30))
        if ready["type"] != "serverReady" or ready["host"] != "127.0.0.1":
            raise RuntimeError("Expected loopback serverReady")
        yield dict(port=ready["port"], mcpPort=mcp_port, token=token, bearer=bearer,
                   workspace=str(workspace))
        if server.poll() is not None:
            raise RuntimeError(f"Server exited unexpectedly with {server.returncode}")
    finally:
        try:
            if server.poll() is None:
                subprocess.run([sys.executable, "-I", "-B", "-c", STOP, str(server.pid)],
                               cwd=root, env=env, check=True, timeout=8,
                               creationflags=subprocess.CREATE_NO_WINDOW, stderr=subprocess.STDOUT,
                               stdout=sys.stdout)
                server.wait(timeout=15)
        finally:
            if server.poll() is None:
                server.terminate()
                server.wait(timeout=10)
            server.stdout.close()
        print(f"Server PID {server.pid} exited with {server.returncode}", flush=True)
        if server.returncode:
            raise RuntimeError("Server did not shut down cleanly")


def main():
    check_release()
    if BASE.resolve() != BASE:
        raise RuntimeError("Expected a local evidence directory without junctions")
    git, node = shutil.which("git"), shutil.which("node")
    if not git or not node:
        raise RuntimeError("Git and Node must already be installed")
    edge = Path(os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH") or
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe").resolve(strict=True)
    BASE.mkdir(parents=True, exist_ok=True)
    evidence = Path(tempfile.mkdtemp(prefix="direct-", dir=BASE))
    print(f"Evidence directory: {evidence}", flush=True)
    with tempfile.TemporaryDirectory(dir=evidence) as directory:
        root = Path(directory)
        env = isolated_env(root, Path(git))
        workspace = root / "workspace"
        create_repo(workspace, git, env)
        with (evidence / "server.log").open("xb") as log, local_server(root, workspace, env, log) as meta:
            subprocess.run(
                [node, HERE / "direct_outputs.mjs"], input=json.dumps(meta).encode(),
                env={**env, "PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH": str(edge)}, cwd=evidence,
                check=True, timeout=720, creationflags=subprocess.CREATE_NO_WINDOW,
            )


if __name__ == "__main__":
    main()
