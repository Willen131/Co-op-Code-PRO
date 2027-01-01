"""Windows crash, adopt, power-resume and graceful tray Quit using Release binaries.

python -B scripts/approval-journey/detached.py target/release/coop-desktop.exe target/release/coop-server.exe apps/web/dist
"""
import argparse
import ctypes as c
from ctypes import wintypes as w
import hashlib
import html
import json
import os
from functools import partial
from pathlib import Path
import secrets
import shutil
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

import psutil

from desktop import ENUMPROC, HERE, KERNEL, ROOT, USER, ProcessInfo, StartupInfo, prepare, window_info


SHELL_WORK = r"""
const readline = require("node:readline");
const { writeFileSync } = require("node:fs");
writeFileSync("worker.pid", String(process.pid));
const state = (change) => process.stdout.write("\x1b]7501;id=journey:state=" + change + "\x07");
const input = readline.createInterface({ input: process.stdin, terminal: false });
input.on("line", (line) => {
  if (line === "wake") console.log("DETACHED_AWAKE");
  if (line === "continue") {
    state("blocked:kind=permission");
    console.log("DETACHED_RESUMED");
  }
  if (line === "finish") {
    state("done");
    console.log("DETACHED_COMPLETE");
    input.close();
  }
});
state("working");
console.log("DETACHED_READY");
"""


def prepare_fixture(folder, args):
    home, app, server, dist = prepare(folder, args)
    node = shutil.which("node")
    assert node
    workspace = home / "project"
    (workspace / "worker.cjs").write_text(SHELL_WORK, encoding="utf8")
    fixture = dict(workspace=str(workspace), terminalCommand=f'"{node}" worker.cjs')
    index = dist / "index.html"
    source = index.read_text("utf8")
    assert source.count('<script src="/journey.js">') == 1
    index.write_text(source.replace(
        '<script src="/journey.js">',
        f'<script src="/journey.js" data-fixture="{html.escape(json.dumps(fixture))}">'
    ), encoding="utf8")
    shutil.copyfile(HERE / "detached.mjs", dist / "journey.js")
    return home, app, server, dist


def launch(name, home, app, server, dist):
    environment = {k: os.environ[k] for k in ("SystemRoot", "windir", "SystemDrive", "COMSPEC",
                   "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "PATHEXT") if k in os.environ}
    for key in ("USERPROFILE", "HOME", "COOP_HOME", "COOP_CODE_HOME", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP"):
        environment[key] = str(home)
    environment["PATH"] = os.pathsep.join([str(home), str(Path(os.environ["SystemRoot"]) / "System32")])
    environment["COOP_SERVER_HOST_ROOT"] = str(home.parent / "cache")
    environment["COOP_EXTERNAL_MCP_PORT"] = "0"
    block = c.create_unicode_buffer("\0".join(
        f"{k}={v}" for k, v in sorted(environment.items(), key=lambda kv: kv[0].upper())) + "\0")
    params = [str(app), "--home-dir", str(home), "--server-bin", str(server),
              "--assets-dir", str(dist), "--port", "0"]
    cmd = c.create_unicode_buffer(subprocess.list2cmdline(params))
    info = ProcessInfo()
    startup = StartupInfo(cb=c.sizeof(StartupInfo), desktop=name)
    if not KERNEL.CreateProcessW(str(app), cmd, None, None, False, 0x400, block, str(home),
                                 c.byref(startup), c.byref(info)):
        raise c.WinError(c.get_last_error())
    KERNEL.CloseHandle(info.thread)
    return info


def wait_until(reason, probe, timeout=45):
    deadline = time.monotonic() + timeout
    while True:
        if value := probe():
            return value
        if time.monotonic() >= deadline:
            raise TimeoutError(reason)
        time.sleep(0.05)


def progress(home, info, step, field="detachedJourney"):
    path = home / "userdata/client-settings.json"
    last = None

    def check():
        nonlocal last
        if KERNEL.WaitForSingleObject(info.process, 0) == 0:
            raise RuntimeError(f"Desktop exited before {step}")
        try:
            current = json.loads(path.read_text("utf8"))
        except (FileNotFoundError, PermissionError):
            return False
        report = current.get("settings", current).get(field)
        if not report or report == last:
            return False
        print(json.dumps(report), flush=True)
        assert report["step"] != "failed", report
        last = report
        return report if report["step"] == step else False

    return wait_until("desktop step " + step, check)


def live(process):
    try:
        return process.is_running() and psutil.Process(process.pid).create_time() == process.create_time()
    except psutil.NoSuchProcess:
        return False


def track(parent, tracked, *, check_flags=True):
    if not live(parent):
        return
    for process in parent.children(recursive=True):
        try:
            if process.create_time() >= parent.create_time():
                tracked.add(process)
                if check_flags:
                    assert not any(arg.startswith("--remote-debugging-port") for arg in process.cmdline())
        except psutil.NoSuchProcess:
            continue


def webviews(tracked, home):
    browsers = []
    renderers = []
    for process in tracked:
        try:
            if process.name().lower() != "msedgewebview2.exe":
                continue
            browsers.append(process)
            args = process.cmdline()
            if "--type=renderer" in args:
                assert any(str(home / "EBWebView").lower() in a.lower() for a in args)
                renderers.append(process)
        except psutil.NoSuchProcess:
            continue
    assert renderers, "No isolated WebView2 renderer"
    return browsers


def quit_tray(scene, parent):
    found = []

    @ENUMPROC
    def collect(handle, _):
        owner = w.DWORD()
        hwnd = w.HWND(handle)
        USER.GetWindowThreadProcessId(hwnd, c.byref(owner))
        if owner.value == parent.pid:
            name = c.create_unicode_buffer(256)
            USER.GetClassNameW(hwnd, name, len(name))
            if name.value == "CoopCodeTrayHostWindow":
                found.append(hwnd)
        return True

    if not USER.EnumDesktopWindows(scene, collect, 0):
        raise c.WinError(c.get_last_error())
    assert len(found) == 1 and live(parent)
    if not USER.PostMessageW(found[0], 0x0111, 1002, 0):  # WM_COMMAND, IDM_TRAY_QUIT
        raise c.WinError(c.get_last_error())


def answer_busy_quit(scene, parent, *, confirm, permit_idle_exit=False):
    USER.GetDlgItem.argtypes = [w.HWND, c.c_int]
    USER.GetDlgItem.restype = w.HWND
    USER.GetWindowTextW.argtypes = [w.HWND, w.LPWSTR, c.c_int]

    def dialog():
        found = []

        @ENUMPROC
        def collect(handle, _):
            owner = w.DWORD()
            hwnd = w.HWND(handle)
            USER.GetWindowThreadProcessId(hwnd, c.byref(owner))
            if owner.value != parent.pid or not USER.IsWindowVisible(hwnd):
                return True
            name, title = c.create_unicode_buffer(40), c.create_unicode_buffer(80)
            USER.GetClassNameW(hwnd, name, len(name))
            USER.GetWindowTextW(hwnd, title, len(title))
            if (name.value == "#32770" and title.value == "Co-op Code"
                    and USER.GetDlgItem(hwnd, 6) and USER.GetDlgItem(hwnd, 7)):
                found.append(hwnd)
            return True

        if not USER.EnumDesktopWindows(scene, collect, 0):
            raise c.WinError(c.get_last_error())
        if permit_idle_exit and not live(parent):
            return "exited"
        assert live(parent) and len(found) <= 1
        return found[0] if found else None

    hwnd = wait_until("busy Quit prompt", dialog)
    if hwnd == "exited":
        return False
    button = 6 if confirm else 7  # IDYES / IDNO
    if not USER.PostMessageW(USER.GetDlgItem(hwnd, button), 0x00F5, 0, 0):  # BM_CLICK
        raise c.WinError(c.get_last_error())
    if not confirm:
        wait_until("cancel Quit", lambda: dialog() is None)
    return True


def wake(scene, parent, home, info, hidden_seconds):
    def window():
        assert live(parent)
        views = window_info(scene, parent.pid)
        return views[0] if views and views[0]["visible"] else None

    hwnd = wait_until("first window", window)["hwnd"]
    for command, minimized in [(6, True), (9, False)]:
        assert window()["hwnd"] == hwnd
        USER.ShowWindowAsync(hwnd, command)
        wait_until("minimize/restore", lambda: (view := window()) and view["minimized"] == minimized)
        if minimized and hidden_seconds >= 2:
            time.sleep(hidden_seconds - 2)
            subjects = {parent, *webviews(parent.children(recursive=True), home)}
            before = {p: p.cpu_times() for p in subjects if live(p)}
            time.sleep(2)
            after = {p: p.cpu_times() for p in before if live(p)}
            cpu = {p.pid: round(now.user + now.system - before[p].user - before[p].system, 5)
                   for p, now in after.items()}
            print(json.dumps(dict(hiddenCpuSecondsByPid=cpu, desktopPid=parent.pid,
                                  sampleSeconds=2, exitedDuringSample=len(before) - len(after))), flush=True)
            assert window()["minimized"] and live(parent)
    assert window()["hwnd"] == hwnd
    started = time.monotonic()
    if not USER.PostMessageW(hwnd, 0x0218, 0x0012, 0):  # WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC
        raise c.WinError(c.get_last_error())
    progress(home, info, "powered")
    return round((time.monotonic() - started) * 1000)


def wire(home):
    rows = (home / "wire.jsonl").read_text("utf8").splitlines()
    return [row for line in rows if "received" in (row := json.loads(line))]


def runtime(home, report):
    state = home / "userdata"
    assert (state / "server-owner.sqlite").is_file()
    record = json.loads((state / "server-runtime.json").read_text("utf8"))
    assert record["host"] == "127.0.0.1" and record["port"] == urlsplit(report["origin"]).port
    assert len(record["hostScopeHmac"]) == 64 and record["processCreationTime"] > 0
    return record


def check_server(process, home, server, record):
    args = process.cmdline()
    assert Path(args[args.index("--home-dir") + 1]).samefile(home)
    binary = Path(process.exe())
    assert binary.resolve().is_relative_to((home.parent / "cache").resolve())
    assert len(str(binary)) < 240
    with server.open("rb") as file:
        digest = hashlib.file_digest(file, "sha256").hexdigest()
    assert len(digest) == 64 and record["binarySha256"] == digest
    # The host abbreviates directory names only. Check the independently
    # computed home and source hashes, then hash the running image in full.
    canonical = str(home.resolve()).removeprefix("\\\\?\\").rstrip("\\/")
    home_digest = hashlib.sha256(canonical.encode("utf8").lower()).hexdigest()
    relative = binary.resolve().relative_to((home.parent / "cache").resolve())
    assert relative.parts == (home_digest[:24], digest[:24], "coop-server.exe"), relative
    created = (record["processCreationTime"] - 116444736000000000) / 10_000_000
    assert abs(created - process.create_time()) < 0.01
    with binary.open("rb") as file:
        assert hashlib.file_digest(file, "sha256").hexdigest() == digest
    listeners = [s.laddr for s in process.net_connections("tcp") if s.status == "LISTEN"]
    assert record["port"] in [addr.port for addr in listeners]
    assert {addr.ip for addr in listeners} == {"127.0.0.1"}
    # Simulate staging an update while the detached server is still running.
    moved = server.with_suffix(".old")
    server.rename(moved)
    moved.rename(server)


def exercise(scene, name, fixture, tracked, handles, *, hidden_seconds):
    home, _, server, _ = fixture
    first = launch(name, *fixture)
    handles.append(first)
    parent = psutil.Process(first.pid)
    tracked.add(parent)
    report = progress(home, first, "running")
    power_ms = wake(scene, parent, home, first, hidden_seconds)
    track(parent, tracked)
    browsers = webviews(tracked, home)
    start, = [row for row in wire(home) if row["received"].get("method") == "turn/start"]
    record = runtime(home, report)
    ids = dict(server=record["pid"], shell=report["shellPid"],
               worker=int((home / "project/worker.pid").read_text()), provider=start["pid"])
    processes = {key: psutil.Process(pid) for key, pid in ids.items()}
    assert len(set(ids.values())) == 4 and set(processes.values()) <= tracked
    daemon = processes["server"]
    assert processes["worker"].ppid() == processes["shell"].pid
    assert processes["shell"].name().lower() == "cmd.exe"
    check_server(daemon, home, server, record)
    quit_tray(scene, parent)
    answer_busy_quit(scene, parent, confirm=False)
    assert all(live(process) for process in processes.values())
    assert live(parent)
    if not KERNEL.TerminateProcess(first.process, 99):
        raise c.WinError(c.get_last_error())
    assert KERNEL.WaitForSingleObject(first.process, 5000) == 0
    code = w.DWORD()
    assert KERNEL.GetExitCodeProcess(first.process, c.byref(code)) and code.value == 99
    # Leave an actual hostless interval, including time for WebView2 profile locks to drop.
    _, remaining = psutil.wait_procs(browsers, timeout=12)
    assert not remaining, remaining
    for process in processes.values():
        assert live(process), f"lost PID {process.pid} on desktop crash"
    started = time.monotonic()
    second = launch(name, *fixture)
    handles.append(second)
    adopted = psutil.Process(second.pid)
    tracked.add(adopted)
    report2 = progress(home, second, "adopted")
    resume_ms = round((time.monotonic() - started) * 1000)
    assert report2["boot"] != report["boot"] and report2["shellPid"] == report["shellPid"]
    assert live(daemon) and runtime(home, report2)["pid"] == daemon.pid
    messages = wire(home)
    assert [row["received"].get("method") for row in messages] == ["turn/start", None, None, "turn/steer"]
    assert all(row["pid"] == ids["provider"] for row in messages)
    assert messages[2]["received"] == {"id": 77, "result": {"answers": {}}}
    track(adopted, tracked)
    webviews({p for p in tracked if live(p)}, home)
    track(daemon, tracked)
    quit_tray(scene, adopted)
    assert KERNEL.WaitForSingleObject(second.process, 60000) == 0, "Quit timed out"
    assert KERNEL.GetExitCodeProcess(second.process, c.byref(code)) and code.value == 0
    _, remaining = psutil.wait_procs(list(tracked), timeout=15)
    assert not remaining, remaining
    print(json.dumps(dict(pids=ids, powerToTerminalReplyMs=power_ms, adoptThroughSteerMs=resume_ms,
                          binarySha256=record["binarySha256"], originalImageUnlocked=True,
                          hiddenSeconds=hidden_seconds, busyQuitDeclined=True,
                          terminalActivity=["running", "approval", "completed"], exitCode=code.value,
                          survivingChildren=[])), flush=True)


def busy_window_close(scene, name, fixture, tracked, handles):
    home = fixture[0]
    settings = home / "userdata/client-settings.json"
    settings.write_text(json.dumps(dict(closeToTray=False)), encoding="utf8")
    info = launch(name, *fixture)
    handles.append(info)
    parent = psutil.Process(info.pid)
    tracked.add(parent)
    report = progress(home, info, "running")
    track(parent, tracked)
    webviews(tracked, home)
    worker = int((home / "project/worker.pid").read_text())
    start, = [row for row in wire(home) if row["received"].get("method") == "turn/start"]
    pids = {runtime(home, report)["pid"], report["shellPid"], worker, start["pid"]}
    tasks = {p for p in tracked if p.pid in pids}
    assert len(tasks) == len(pids) == 4
    assert json.loads(settings.read_text("utf8"))["closeToTray"] is False
    for confirm in (False, True):
        assert all(live(p) for p in tasks | {parent})
        window, = window_info(scene, parent.pid)
        assert window["visible"]
        if not USER.PostMessageW(window["hwnd"], 0x0010, 0, 0):  # WM_CLOSE
            raise c.WinError(c.get_last_error())
        answer_busy_quit(scene, parent, confirm=confirm)
    assert KERNEL.WaitForSingleObject(info.process, 60000) == 0
    code = w.DWORD()
    assert KERNEL.GetExitCodeProcess(info.process, c.byref(code)) and code.value == 0
    _, remaining = psutil.wait_procs(list(tracked), timeout=15)
    assert not remaining, remaining
    print(json.dumps(dict(busyCloseDeclined=True, busyCloseConfirmed=True,
                          exitCode=code.value, survivingChildren=[])), flush=True)


def run(args, setup, scenario):
    if os.name != "nt" or not __debug__:
        raise SystemExit("Windows and enabled Python assertions required")
    USER.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
    scratch = ROOT / ".tmp"
    scratch.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="ad-", dir=scratch) as tmp:
        fixture = setup(Path(tmp), args)
        name = "CoopDetached" + secrets.token_hex(8)
        scene = USER.CreateDesktopW(name, None, None, 0, 0x000F01FF, None)
        if not scene:
            raise c.WinError(c.get_last_error())
        tracked, handles = set(), []
        try:
            scenario(scene, name, fixture, tracked, handles)
        finally:
            for process in list(tracked):
                if live(process):
                    track(process, tracked, check_flags=False)
            for process in tracked:
                if live(process):
                    try:
                        process.kill()
                    except psutil.NoSuchProcess:
                        pass
            for info in handles:
                KERNEL.CloseHandle(info.process)
            USER.CloseDesktop(scene)
            _, remaining = psutil.wait_procs(list(tracked), timeout=10)
            assert not remaining, remaining


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("desktop", "server", "dist"):
        parser.add_argument(arg, type=Path)
    parser.add_argument("--hidden-seconds", type=int, default=0)
    arguments = parser.parse_args()
    if arguments.hidden_seconds != 0 and arguments.hidden_seconds < 2:
        parser.error("--hidden-seconds must be zero or at least two")
    run(arguments, prepare_fixture, partial(exercise, hidden_seconds=arguments.hidden_seconds))
    run(arguments, prepare_fixture, busy_window_close)
